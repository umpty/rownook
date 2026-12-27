import { copy } from './clipboard.ts';
import { button, type Child, el, fill, icon } from './dom.ts';
import type { Relation, Table } from './model.ts';

function sheet(
  label: string,
  heads: readonly string[],
  lines: readonly (readonly Child[])[],
): HTMLElement {
  return el(
    'section',
    { class: 'part' },
    el('h2', {}, label),
    lines.length === 0
      ? el('p', { class: 'muted' }, 'None')
      : el(
          'div',
          { class: 'scrolls', with: { tabindex: 0, role: 'group', 'aria-label': label } },
          el(
            'table',
            {},
            el(
              'thead',
              {},
              el('tr', {}, ...heads.map((head) => el('th', { with: { scope: 'col' } }, head))),
            ),
            el(
              'tbody',
              {},
              ...lines.map((line) => el('tr', {}, ...line.map((cell) => el('td', {}, cell)))),
            ),
          ),
        ),
  );
}

function code(text: string): HTMLElement {
  return el('code', {}, text);
}

/** What a table is made of. */
export class StructureView {
  readonly element = el('div', { class: 'structure' });
  readonly #go: (schema: string, table: string) => void;

  constructor(go: (schema: string, table: string) => void) {
    this.#go = go;
  }

  #relation(relation: Relation, isIncoming: boolean): readonly Child[] {
    const [schema, table] = isIncoming
      ? [relation.schema, relation.table]
      : [relation.other_schema, relation.other_table];
    return [
      relation.name,
      code((isIncoming ? relation.other_columns : relation.columns).join(', ')),
      el(
        'button',
        {
          class: 'link',
          with: { type: 'button' },
          on: { click: () => this.#go(schema, table) },
        },
        table,
      ),
      code((isIncoming ? relation.columns : relation.other_columns).join(', ')),
      relation.on_update,
      relation.on_delete,
    ];
  }

  show(table: Table): void {
    const inKey = new Set(
      table.keys.filter(({ primary }) => primary).flatMap(({ shown }) => shown),
    );
    fill(
      this.element,
      sheet(
        'Columns',
        ['Name', 'Type', 'NULL', 'Default', 'Extra', 'Collation', 'Comment'],
        table.columns.map((column) => [
          el(
            'span',
            { class: 'row' },
            column.name,
            inKey.has(column.name) ? icon('key') : undefined,
          ),
          code(column.type),
          column.nullable ? 'yes' : 'no',
          column.default === null ? '' : code(column.default),
          column.extra,
          column.collation ?? '',
          column.comment,
        ]),
      ),
      sheet(
        'Indexes',
        ['Name', 'Columns', 'Unique', 'Type'],
        table.keys.map((key) => [
          key.name,
          code(key.shown.join(', ')),
          key.unique ? 'yes' : 'no',
          key.type,
        ]),
      ),
      sheet(
        'Refers to',
        ['Name', 'Columns', 'Table', 'Its columns', 'On update', 'On delete'],
        table.outgoing.map((relation) => this.#relation(relation, false)),
      ),
      sheet(
        'Referred to by',
        ['Name', 'Columns', 'Table', 'Its columns', 'On update', 'On delete'],
        table.incoming.map((relation) => this.#relation(relation, true)),
      ),
      sheet(
        'Triggers',
        ['Name', 'When', 'Statement'],
        table.triggers.map((trigger) => [
          trigger.name,
          `${trigger.timing} ${trigger.event}`,
          code(trigger.statement),
        ]),
      ),
      el(
        'section',
        { class: 'part' },
        el(
          'div',
          { class: 'row' },
          el('h2', {}, 'SQL'),
          button('Copy', () => void copy(table.create), { icon: 'copy', kind: 'plain' }),
        ),
        el('pre', { class: 'create', with: { tabindex: 0 } }, table.create),
      ),
    );
  }

  fail(text: string): void {
    fill(this.element, el('p', { class: 'trouble' }, text));
  }
}
