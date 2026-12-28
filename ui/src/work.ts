import { call, nothing, words } from './core.ts';
import { tell } from './dialog.ts';
import { button, el, pause } from './dom.ts';
import { type Connection, type Progress, progress, type Report, report } from './model.ts';
import { rows } from './review.ts';
import { z } from './shape.ts';

export type Place = {
  readonly workspace: number;
  readonly schema: string;
  readonly connection: Connection;
  readonly hasRoutines: boolean;
};

/** Numbers that change faster than once a second cannot be read. */
const calm = 1000;

function size(bytes: number): string {
  const units = ['B', 'kB', 'MB', 'GB', 'TB'];
  const step = Math.min(Math.floor(Math.log10(Math.max(bytes, 1)) / 3), units.length - 1);
  return `${(bytes / 1000 ** step).toFixed(step === 0 ? 0 : 1)} ${units[step]}`;
}

function many(count: number | undefined, one: string): string | undefined {
  return count ? `${count.toLocaleString('en')} ${one}${count === 1 ? '' : 's'}` : undefined;
}

function sum(done: Report): string {
  return [
    many(done.tables, 'table'),
    many(done.views, 'view'),
    many(done.statements, 'statement'),
    rows(done.rows),
    done.bytes === undefined ? undefined : size(done.bytes),
  ]
    .filter(Boolean)
    .join(', ');
}

/** Shows how far the work is until it ends, and stops it when somebody wants that. `undefined` when it did not finish. */
export async function follow(title: string, job: number, by: 'rows' | 'bytes'): Promise<unknown> {
  const bar = el('progress', { with: { 'aria-label': title } });
  const line = el('p', { with: { role: 'status' } });
  let isStopped = false;
  const stop = (): void => {
    isStopped = true;
    line.textContent = 'Stopping';
  };
  const dialog = el(
    'dialog',
    {
      with: { 'aria-labelledby': 'work-title' },
      on: {
        cancel: (event) => {
          event.preventDefault();
          stop();
        },
      },
    },
    el(
      'form',
      {},
      el('h2', { with: { id: 'work-title' } }, title),
      el('div', { class: 'dialog-body' }, bar, line),
      el('div', { class: 'actions' }, button('Stop', stop, { icon: 'stop' })),
    ),
  );
  document.body.append(dialog);
  dialog.showModal();
  // Otherwise the key that began the work, held a little too long, would end it.
  dialog.tabIndex = -1;
  dialog.focus();
  let state: Progress;
  let wait = 20;
  let shown = Number.NEGATIVE_INFINITY;
  try {
    for (;;) {
      state = await call('job', { job }, progress);
      if (state.done !== null || state.problem !== null) {
        break;
      }
      if (isStopped) {
        await call('stop-job', { job }, nothing).catch(() => undefined);
      } else if (performance.now() - shown >= calm) {
        shown = performance.now();
        line.textContent = [state.rows > 0 ? rows(state.rows) : undefined, size(state.bytes)]
          .filter(Boolean)
          .join(', ');
        if (state.total > 0) {
          bar.max = state.total;
          bar.value = Math.min(state[by], state.total);
        }
      }
      await pause(wait);
      wait = Math.min(wait * 2, 250);
    }
  } finally {
    dialog.close();
    dialog.remove();
  }
  if (state.done === null) {
    await tell(`${title}: not finished`, el('p', { class: 'warning' }, state.problem ?? ''));
    return undefined;
  }
  return state.done;
}

async function watch(title: string, job: number, by: 'rows' | 'bytes'): Promise<boolean> {
  const answer = await follow(title, job, by);
  if (answer === undefined) {
    return false;
  }
  const done = report.parse(answer);
  const { left_out: missing = [] } = done;
  await tell(
    title,
    el('p', {}, sum(done)),
    missing.length === 0
      ? undefined
      : el(
          'div',
          { class: 'warning' },
          el('p', {}, 'Not in the file'),
          el('ul', {}, ...missing.map((one) => el('li', {}, one))),
        ),
  );
  return true;
}

export async function begin(
  title: string,
  name: 'export' | 'export-result' | 'import' | 'save-dump',
  input: object,
): Promise<boolean> {
  try {
    const job = await call(name, input, z.number());
    return await watch(title, job, name === 'import' || name === 'save-dump' ? 'bytes' : 'rows');
  } catch (error) {
    await tell(`${title}: not finished`, el('p', { class: 'warning' }, words(error)));
    return false;
  }
}
