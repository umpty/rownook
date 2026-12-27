import { button, el, fill } from './dom.ts';
import { choose, text } from './fields.ts';
import { type Column, type Filter, type Operator, operators, type View } from './model.ts';

const first: Filter = { column: null, operator: 'contains', value: '', until: '' };

function operatorNames(): readonly (readonly [Operator, string])[] {
  return [
    ['contains', operators.contains],
    ['is', operators.is],
    ['is-not', operators['is-not']],
    ['less', operators.less],
    ['at-most', operators['at-most']],
    ['greater', operators.greater],
    ['at-least', operators['at-least']],
    ['between', operators.between],
    ['one-of', operators['one-of']],
    ['starts', operators.starts],
    ['ends', operators.ends],
    ['contains-not', operators['contains-not']],
    ['null', operators.null],
    ['not-null', operators['not-null']],
  ];
}

/** One line for each filter, and one for a condition in SQL. */
export class Filters {
  readonly element = el('form', { class: 'filters', with: { 'aria-label': 'Filter' } });
  readonly #columns: readonly Column[];
  readonly #apply: (part: Pick<View, 'filters' | 'any' | 'condition'>) => void;
  #lines: Filter[] = [];
  #any = false;
  #condition = '';

  constructor(
    columns: readonly Column[],
    apply: (part: Pick<View, 'filters' | 'any' | 'condition'>) => void,
  ) {
    this.#columns = columns;
    this.#apply = apply;
    this.element.addEventListener('submit', (event) => {
      event.preventDefault();
      this.apply();
    });
    this.element.addEventListener('keydown', (event) => {
      if (event.key === 'Escape') {
        this.clear();
      }
    });
    this.element.hidden = true;
  }

  get isActive(): boolean {
    return this.#lines.length > 0 || this.#condition.trim() !== '';
  }

  /** Opens the filters with a line for `column`, or puts the cursor in the first one. */
  open(line?: Partial<Filter>): void {
    if (this.#lines.length === 0 || line) {
      this.#lines.push({ ...first, ...line });
    }
    this.element.hidden = false;
    this.#draw();
    const inputs = this.element.querySelectorAll('input');
    (inputs[this.#lines.length - 1] ?? inputs[0])?.focus();
  }

  /** Shows the rows for a relation: one line for each of its columns. */
  use(lines: readonly Filter[]): void {
    this.#lines = [...lines];
    this.#condition = '';
    this.element.hidden = false;
    this.#draw();
  }

  clear(): void {
    this.#lines = [];
    this.#condition = '';
    this.element.hidden = true;
    this.apply();
  }

  apply(): void {
    const filters = this.#lines.filter(
      ({ column, operator, value }) => column !== null || operator !== 'contains' || value !== '',
    );
    this.#apply({ filters, any: this.#any, condition: this.#condition });
  }

  #set(at: number, change: Partial<Filter>, redraw = false): void {
    this.#lines = this.#lines.map((line, place) => (place === at ? { ...line, ...change } : line));
    if (redraw) {
      this.#draw();
    }
  }

  #line(line: Filter, at: number): HTMLElement {
    const names: readonly (readonly [string, string])[] = [
      ['', 'All columns'],
      ...this.#columns.map(({ name }): readonly [string, string] => [`:${name}`, name]),
    ];
    const needsValue = line.operator !== 'null' && line.operator !== 'not-null';
    const allowed = line.column === null ? operatorNames().slice(0, 1) : operatorNames();
    return el(
      'div',
      { class: 'filter' },
      choose(
        line.column === null ? '' : `:${line.column}`,
        names,
        (name) => {
          const column = name === '' ? null : name.slice(1);
          this.#set(at, column === null ? { column, operator: 'contains' } : { column }, true);
        },
        'Column',
      ),
      choose(line.operator, allowed, (operator) => this.#set(at, { operator }, true), 'Comparison'),
      needsValue
        ? text(line.value, { label: 'Value', change: (value) => this.#set(at, { value }) })
        : undefined,
      line.operator === 'between'
        ? text(line.until, { label: 'Until', change: (until) => this.#set(at, { until }) })
        : undefined,
      button(
        'Remove filter',
        () => {
          this.#lines.splice(at, 1);
          if (this.isActive) {
            this.#draw();
            this.apply();
          } else {
            this.clear();
          }
        },
        { icon: 'remove', kind: 'plain', isBare: true },
      ),
    );
  }

  #draw(): void {
    fill(
      this.element,
      ...this.#lines.map((line, at) => this.#line(line, at)),
      el(
        'div',
        { class: 'filter' },
        this.#lines.length > 1
          ? choose(
              this.#any ? 'any' : 'all',
              [
                ['all', 'All of them'],
                ['any', 'One of them'],
              ],
              (which) => {
                this.#any = which === 'any';
              },
              'Matches',
            )
          : undefined,
        text(this.#condition, {
          label: 'Condition in SQL',
          placeholder: 'WHERE',
          change: (condition) => {
            this.#condition = condition;
          },
        }),
        button('Add filter', () => this.open({}), { icon: 'add', kind: 'plain', isBare: true }),
        button('Clear', () => this.clear()),
        el('button', { class: 'button primary', with: { type: 'submit' } }, 'Filter'),
      ),
    );
  }
}
