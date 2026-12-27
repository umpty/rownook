import { call } from './core.ts';
import { ask } from './dialog.ts';
import { button, el, fill } from './dom.ts';
import { check, field, segments } from './fields.ts';
import { chosenFile, type TableEntry } from './model.ts';
import { begin, type Place } from './work.ts';

const formats = [
  ['csv', 'CSV'],
  ['tsv', 'TSV'],
  ['json', 'JSON'],
  ['insert', 'SQL'],
] as const;

type FileFormat = (typeof formats)[number][0];

const contents = [
  ['everything', 'Structure and rows'],
  ['structure', 'Structure'],
  ['data', 'Rows'],
] as const;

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
