import { titleOf } from './connections.ts';
import { call, words } from './core.ts';
import { ask, tell } from './dialog.ts';
import { el, fill } from './dom.ts';
import { check, choose, field } from './fields.ts';
import { type ChosenFile, chosenFile, type Look, look, type TableEntry, table } from './model.ts';
import { begin, type Place } from './work.ts';

const separators = [
  [',', 'Comma'],
  [';', 'Semicolon'],
  ['\t', 'Tab'],
  ['|', 'Bar'],
] as const;

const empties = [
  ['empty', 'Empty, without quotes'],
  ['word', 'NULL, without quotes'],
  ['backslash', '\\N'],
  ['never', 'Never'],
] as const;

function warning({ connection }: Place): HTMLElement | undefined {
  return connection.environment === 'production'
    ? el('p', { class: 'warning' }, 'Production')
    : undefined;
}

const same = (one: string, other: string): boolean =>
  one.trim().toLowerCase() === other.trim().toLowerCase();

/** Where the fields of a CSV file go: a column for each of them, or nowhere. */
class Mapping {
  readonly element = el('div', { class: 'mapping' });
  readonly #file: string;
  #seen: Look;
  #header = true;
  /** The columns that can be filled. */
  #names: readonly string[] = [];
  #columns: (string | undefined)[] = [];

  constructor(file: string, seen: Look) {
    this.#file = file;
    this.#seen = seen;
  }

  get separator(): string {
    return this.#seen.separator;
  }

  get isEmpty(): boolean {
    return this.#columns.every((name) => name === undefined);
  }

  /** What the core needs to know. */
  get plan(): object {
    const columns = this.#columns.map((name) => name ?? null);
    return { separator: this.separator, header: this.#header, columns };
  }

  setHeader(value: boolean): void {
    this.#header = value;
    this.#guess();
  }

  async separate(separator: string): Promise<void> {
    this.#seen = await call('look-csv', { file: this.#file, separator }, look);
    this.#guess();
  }

  async fit({ workspace, schema }: Place, target: string): Promise<void> {
    const about = await call('structure', { workspace, schema, table: target }, table);
    this.#names = about.columns.filter(({ generated }) => !generated).map(({ name }) => name);
    this.#guess();
  }

  readonly fail = (error: unknown): void => {
    fill(this.element, el('p', { class: 'warning' }, words(error)));
  };

  #guess(): void {
    const [first = []] = this.#seen.records;
    this.#columns = first.map((title, at) =>
      this.#header ? this.#names.find((name) => same(name, title)) : this.#names[at],
    );
    this.#draw();
  }

  #draw(): void {
    const [first = [], second = []] = this.#seen.records;
    const examples = this.#header ? second : first;
    const titles = ['Field', 'First value', 'Column'];
    fill(
      this.element,
      el(
        'table',
        {},
        el('thead', {}, el('tr', {}, ...titles.map((name) => el('th', {}, name)))),
        el(
          'tbody',
          {},
          ...first.map((title, at) =>
            this.#line(at, this.#header ? title : String(at + 1), examples[at] ?? ''),
          ),
        ),
      ),
    );
  }

  #line(at: number, name: string, example: string): HTMLElement {
    const column = this.#columns[at];
    return el(
      'tr',
      {},
      el('td', {}, name),
      el('td', { class: 'sample' }, example.slice(0, 80)),
      el(
        'td',
        {},
        choose(
          column === undefined ? '' : `=${column}`,
          [['', 'Leave out'], ...this.#names.map((one) => [`=${one}`, one] as const)],
          (value) => {
            this.#columns[at] = value === '' ? undefined : value.slice(1);
          },
          `Column for ${name}`,
        ),
      ),
    );
  }
}

async function importRows(
  place: Place,
  tables: readonly TableEntry[],
  chosen: ChosenFile,
  only: string | undefined,
): Promise<boolean> {
  const { workspace, schema, connection } = place;
  let target = only ?? tables.find(({ kind }) => kind !== 'view')?.name ?? '';
  let nothingIs: (typeof empties)[number][0] = 'empty';
  const mapping = new Mapping(chosen.file, await call('look-csv', { file: chosen.file }, look));
  await mapping.fit(place, target);
  const { separator } = mapping;
  const isKnown = separators.some(([one]) => one === separator);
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
            mapping.fit(place, target).catch(mapping.fail);
          },
        ),
      ),
      field(
        'Separator',
        choose(
          separator,
          isKnown ? separators : [...separators, [separator, separator] as const],
          (value) => {
            mapping.separate(value).catch(mapping.fail);
          },
        ),
      ),
      field(
        'NULL is',
        choose(nothingIs, empties, (value) => {
          nothingIs = value;
        }),
      ),
      check('First line has the names', true, (value) => mapping.setHeader(value)),
      mapping.element,
    ],
    action: 'Import',
    ...(connection.environment === 'production' && { kind: 'danger' as const }),
    accept: () => !mapping.isEmpty || undefined,
  });
  return (
    answer === true &&
    begin(`Import ${chosen.name}`, 'import', {
      workspace,
      schema,
      file: chosen.file,
      table: target,
      plan: { ...mapping.plan, nothing: nothingIs },
    })
  );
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
