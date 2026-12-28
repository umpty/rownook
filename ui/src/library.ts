import { call, nothing } from './core.ts';
import { ask } from './dialog.ts';
import { button, el, fill } from './dom.ts';
import { text } from './fields.ts';
import { type Favourite, favourites, historyEntries } from './model.ts';

const most = 300;

/** A moment in the zone of this machine, written like those in a table. */
function moment(seconds: number): string {
  const date = new Date(seconds * 1000);
  const two = (part: number): string => String(part).padStart(2, '0');
  const day = [date.getFullYear(), two(date.getMonth() + 1), two(date.getDate())].join('-');
  return `${day} ${two(date.getHours())}:${two(date.getMinutes())}`;
}

/** Queries that were kept, and those that were run. */
export async function openLibrary(use: (statement: string) => void): Promise<void> {
  const [kept, before] = await Promise.all([
    call('favourites', {}, favourites),
    call('history', {}, historyEntries),
  ]);
  let mine: readonly Favourite[] = kept;
  let entries = before;
  let chosen: string | undefined;
  const list = el('ul', { class: 'library' });
  const line = (title: string, statement: string, more?: HTMLElement): HTMLElement =>
    el(
      'li',
      {},
      el(
        'button',
        {
          class: 'library-item',
          with: { type: 'submit' },
          on: {
            click: () => {
              chosen = statement;
            },
          },
        },
        el('span', { class: 'library-name' }, title),
        el('code', {}, statement.slice(0, 400)),
      ),
      more,
    );
  const draw = (): void => {
    const wanted = find.value.trim().toLowerCase();
    const fits = (...texts: readonly string[]): boolean =>
      texts.some((one) => one.toLowerCase().includes(wanted));
    const past = entries.filter(({ statement }) => fits(statement));
    fill(
      list,
      ...mine
        .filter(({ name, statement }) => fits(name, statement))
        .map(({ name, statement }) =>
          line(
            name,
            statement,
            button(
              `Remove ${name}`,
              () => {
                mine = mine.filter((one) => one.name !== name);
                void call('save-favourites', { favourites: mine }, nothing).then(draw);
              },
              { icon: 'close', kind: 'plain', isBare: true },
            ),
          ),
        ),
      ...past
        .slice(0, most)
        .map(({ at, connection, schema, statement, problem, masked }) =>
          line(
            [
              moment(at),
              connection,
              schema,
              problem ? 'failed' : undefined,
              masked ? 'text hidden' : undefined,
            ]
              .filter(Boolean)
              .join(', '),
            statement,
          ),
        ),
      past.length > most
        ? el('li', { class: 'muted' }, `${past.length - most} older ones`)
        : undefined,
      list.childElementCount === 0 && past.length === 0 && mine.length === 0
        ? el('li', { class: 'muted' }, 'Nothing yet')
        : undefined,
    );
  };
  const find = text('', { type: 'search', label: 'Search', placeholder: 'Search', change: draw });
  draw();
  const answer = await ask({
    title: 'Library',
    isWide: true,
    body: [
      el(
        'div',
        { class: 'row' },
        find,
        button('Clear history', () => {
          void call('clear-history', {}, nothing).then(() => {
            entries = [];
            draw();
          });
        }),
      ),
      list,
    ],
    action: 'Insert',
    accept: () => chosen,
  });
  if (answer !== undefined) {
    use(answer);
  }
}
