import { titleOf } from './connections.ts';
import { call, nothing } from './core.ts';
import { ask, tell } from './dialog.ts';
import { button, el, fill, pause } from './dom.ts';
import { check, choose, field, segments } from './fields.ts';
import {
  type ChosenFile,
  type Connection,
  chosenFile,
  type Look,
  look,
  type Progress,
  progress,
  type TableEntry,
  table,
} from './model.ts';
import { rows } from './review.ts';
import { z } from './shape.ts';

export type Place = {
  readonly workspace: number;
  readonly schema: string;
  readonly connection: Connection;
  readonly hasRoutines: boolean;
};

const formats = [
  ['csv', 'CSV'],
  ['tsv', 'TSV'],
  ['json', 'JSON'],
  ['insert', 'SQL'],
] as const;
type FileFormat = (typeof formats)[number][0];

const separators = [
  [',', 'Comma'],
  [';', 'Semicolon'],
  ['\t', 'Tab'],
  ['|', 'Bar'],
] as const;

const contents = [
  ['everything', 'Structure and rows'],
  ['structure', 'Structure'],
  ['data', 'Rows'],
] as const;

const empties = [
  ['empty', 'Empty, without quotes'],
  ['word', 'NULL, without quotes'],
  ['backslash', '\\N'],
  ['never', 'Never'],
] as const;

/** Numbers that change faster than once a second cannot be read. */
const calm = 1000;

function words(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

function size(bytes: number): string {
  const units = ['B', 'kB', 'MB', 'GB', 'TB'];
  const step = Math.min(Math.floor(Math.log10(Math.max(bytes, 1)) / 3), units.length - 1);
  return `${(bytes / 1000 ** step).toFixed(step === 0 ? 0 : 1)} ${units[step]}`;
}

function many(count: number | undefined, one: string): string | undefined {
  return count ? `${count.toLocaleString('en')} ${one}${count === 1 ? '' : 's'}` : undefined;
}

function sum(done: NonNullable<Progress['done']>): string {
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

/** Shows how far the work is until it ends, and stops it when somebody wants that. Says whether it was finished. */
async function watch(title: string, job: number, by: 'rows' | 'bytes'): Promise<boolean> {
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
    return false;
  }
  const { left_out: missing = [] } = state.done;
  await tell(
    title,
    el('p', {}, sum(state.done)),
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

async function begin(
  title: string,
  name: 'export' | 'export-result' | 'import',
  input: object,
): Promise<boolean> {
  try {
    const job = await call(name, input, z.number());
    return await watch(title, job, name === 'import' ? 'bytes' : 'rows');
  } catch (error) {
    await tell(`${title}: not finished`, el('p', { class: 'warning' }, words(error)));
    return false;
  }
}

/** A name that every system takes. */
function fileName(name: string, ending: string): string {
  return `${name.replaceAll(/[^\p{L}\p{N}_. -]/gu, '_').slice(0, 100)}.${ending}`;
}

/** What a sheet or a statement gives, all of it, into a file. */
export async function exportRows(
  name: string,
  source: { readonly sheet: number } | { readonly query: number; readonly statement: string },
): Promise<void> {
  const wanted: { format: FileFormat; isPacked: boolean } = { format: 'csv', isPacked: false };
  const answer = await ask({
    title: `Export ${name}`,
    body: [
      field(
        'Format',
        segments('Format', wanted.format, formats, (chosen) => {
          wanted.format = chosen;
        }),
      ),
      check('Compress', wanted.isPacked, (value) => {
        wanted.isPacked = value;
      }),
    ],
    action: 'Export',
    accept: () => true,
  });
  if (!answer) {
    return;
  }
  const { format, isPacked } = wanted;
  const ending = `${format === 'insert' ? 'sql' : format}${isPacked ? '.gz' : ''}`;
  const chosen = await call('choose-export', { name: fileName(name, ending) }, chosenFile);
  if (chosen) {
    await begin(`Export ${name}`, 'export-result', { ...source, format, file: chosen.file });
  }
}

/** Tables and views as statements that make them again. */
export async function exportTables(
  { workspace, schema, hasRoutines }: Place,
  tables: readonly TableEntry[],
  only?: string,
): Promise<void> {
  const wanted = new Set(only === undefined ? tables.map(({ name }) => name) : [only]);
  let content: (typeof contents)[number][0] = 'everything';
  let replace = false;
  let routines = hasRoutines && only === undefined;
  let isPacked = false;
  const count = el('span', { class: 'muted', with: { role: 'status' } });
  const list = el('ul', { class: 'picks', with: { 'aria-label': 'Tables' } });
  const draw = (): void => {
    count.textContent = `${wanted.size} of ${tables.length}`;
  };
  const drawList = (): void => {
    fill(
      list,
      ...tables.map(({ name }) =>
        el(
          'li',
          {},
          check(name, wanted.has(name), (value) => {
            if (value) {
              wanted.add(name);
            } else {
              wanted.delete(name);
            }
            draw();
          }),
        ),
      ),
    );
    draw();
  };
  const all = (value: boolean) => (): void => {
    wanted.clear();
    for (const { name } of value ? tables : []) {
      wanted.add(name);
    }
    drawList();
  };
  drawList();
  const title = `Export ${only ?? schema}`;
  const answer = await ask({
    title,
    body: [
      ...(only === undefined
        ? [
            el(
              'div',
              { class: 'row' },
              button('All', all(true), { kind: 'plain' }),
              button('None', all(false), { kind: 'plain' }),
              el('span', { class: 'gap' }),
              count,
            ),
            list,
          ]
        : []),
      segments('Content', content, contents, (chosen) => {
        content = chosen;
      }),
      el(
        'div',
        { class: 'checks' },
        check('Replace tables that exist', replace, (value) => {
          replace = value;
        }),
        hasRoutines && only === undefined
          ? check('Procedures and functions', routines, (value) => {
              routines = value;
            })
          : undefined,
        check('Compress', isPacked, (value) => {
          isPacked = value;
        }),
      ),
    ],
    action: 'Export',
    accept: () => wanted.size > 0 || undefined,
  });
  if (!answer) {
    return;
  }
  const name = fileName(only ?? schema, isPacked ? 'sql.gz' : 'sql');
  const chosen = await call('choose-export', { name }, chosenFile);
  if (chosen) {
    await begin(title, 'export', {
      workspace,
      schema,
      tables: tables.flatMap((entry) => (wanted.has(entry.name) ? [entry.name] : [])),
      options: { content, replace, routines },
      file: chosen.file,
    });
  }
}

/** Where the rows of a CSV file go: a column for each field, or nowhere. */
async function importRows(
  place: Place,
  tables: readonly TableEntry[],
  chosen: ChosenFile,
  only: string | undefined,
): Promise<boolean> {
  const { workspace, schema, connection } = place;
  let target = only ?? tables[0]?.name ?? '';
  let header = true;
  let nothingIs: (typeof empties)[number][0] = 'empty';
  let columns: (string | undefined)[] = [];
  let names: readonly string[] = [];
  let seen: Look = await call('look-csv', { file: chosen.file }, look);
  const map = el('div', { class: 'mapping' });
  const same = (one: string, other: string): boolean =>
    one.trim().toLowerCase() === other.trim().toLowerCase();
  const guess = (): void => {
    const [first = []] = seen.records;
    columns = first.map((title, at) =>
      header ? names.find((name) => same(name, title)) : names[at],
    );
  };
  const draw = (): void => {
    const [first = [], second = []] = seen.records;
    const examples = header ? second : first;
    fill(
      map,
      el(
        'table',
        {},
        el(
          'thead',
          {},
          el('tr', {}, ...['Field', 'First value', 'Column'].map((name) => el('th', {}, name))),
        ),
        el(
          'tbody',
          {},
          ...first.map((title, at) => {
            const name = header ? title : String(at + 1);
            return el(
              'tr',
              {},
              el('td', {}, name),
              el('td', { class: 'sample' }, examples[at]?.slice(0, 80) ?? ''),
              el(
                'td',
                {},
                choose(
                  columns[at] === undefined ? '' : `=${columns[at]}`,
                  [['', 'Leave out'], ...names.map((one) => [`=${one}`, one] as const)],
                  (value) => {
                    columns[at] = value === '' ? undefined : value.slice(1);
                  },
                  `Column for ${name}`,
                ),
              ),
            );
          }),
        ),
      ),
    );
  };
  const know = async (): Promise<void> => {
    const about = await call('structure', { workspace, schema, table: target }, table);
    names = about.columns.filter(({ generated }) => !generated).map(({ name }) => name);
    guess();
    draw();
  };
  const again = async (separator: string): Promise<void> => {
    seen = await call('look-csv', { file: chosen.file, separator }, look);
    guess();
    draw();
  };
  const failed = (error: unknown): void => fill(map, el('p', { class: 'warning' }, words(error)));
  await know();
  const answer = await ask({
    title: `Import ${chosen.name}`,
    isWide: true,
    body: [
      warning(place),
      field(
        'Table',
        choose(
          target,
          tables.flatMap(({ kind, name }) => (kind === 'view' ? [] : [[name, name] as const])),
          (name) => {
            target = name;
            know().catch(failed);
          },
        ),
      ),
      field(
        'Separator',
        choose(
          seen.separator,
          separators.some(([one]) => one === seen.separator)
            ? separators
            : [...separators, [seen.separator, seen.separator] as const],
          (separator) => {
            again(separator).catch(failed);
          },
        ),
      ),
      field(
        'NULL is',
        choose(nothingIs, empties, (value) => {
          nothingIs = value;
        }),
      ),
      check('First line has the names', header, (value) => {
        header = value;
        guess();
        draw();
      }),
      map,
    ],
    action: 'Import',
    ...(connection.environment === 'production' && { kind: 'danger' as const }),
    accept: () => columns.some((name) => name !== undefined) || undefined,
  });
  return (
    answer === true &&
    begin(`Import ${chosen.name}`, 'import', {
      workspace,
      schema,
      file: chosen.file,
      table: target,
      plan: {
        separator: seen.separator,
        header,
        nothing: nothingIs,
        columns: columns.map((name) => name ?? null),
      },
    })
  );
}

function warning({ connection }: Place): HTMLElement | undefined {
  return connection.environment === 'production'
    ? el('p', { class: 'warning' }, 'Production')
    : undefined;
}

/** A file with statements, or a CSV file into a table. Says whether something may have changed. */
export async function importFile(
  place: Place,
  tables: readonly TableEntry[],
  only?: string,
): Promise<boolean> {
  const { workspace, schema, connection } = place;
  const chosen = await call('choose-import', {}, chosenFile);
  if (!chosen) {
    return false;
  }
  const title = `Import ${chosen.name}`;
  if (/\.(csv|tsv|tab|txt)(\.gz)?$/i.test(chosen.name) || only !== undefined) {
    try {
      return await importRows(place, tables, chosen, only);
    } catch (error) {
      await tell(`${title}: not finished`, el('p', { class: 'warning' }, words(error)));
      return false;
    }
  }
  const isProduction = connection.environment === 'production';
  const answer = await ask({
    title: `${title} into ${schema}?`,
    body: [warning(place), el('p', {}, titleOf(connection))],
    action: 'Import',
    kind: isProduction ? 'danger' : 'primary',
    accept: () => true,
  });
  if (answer) {
    await begin(title, 'import', { workspace, schema, file: chosen.file });
  }
  return answer === true;
}
