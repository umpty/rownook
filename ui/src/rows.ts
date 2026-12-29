import { type Cell, isRows } from './cell.ts';
import { copy, copyRows, type Format } from './clipboard.ts';
import { call, nothing, Trouble, words } from './core.ts';
import { type Choice, menu, tell } from './dialog.ts';
import { button, command, el, fill, keys, pause } from './dom.ts';
import { Journal, preview } from './edits.ts';
import { exportRows } from './export.ts';
import { Filters } from './filters.ts';
import { Grid, type Place } from './grid.ts';
import {
  applied,
  browsed,
  type Environment,
  type Extent,
  everything,
  extent,
  type Filter,
  type Input,
  plan,
  type Table,
  type TableColumn,
  type View,
} from './model.ts';
import { review, rows as rowsText } from './review.ts';
import { z } from './shape.ts';
import { track, typed } from './typing.ts';
import { openValue, readWhole } from './value.ts';

const locks = {
  'read-only': 'Read only',
  view: 'View',
  'no-key': 'No unique key',
} as const;

type Where = {
  readonly workspace: number;
  readonly schema: string;
  readonly table: string;
  readonly environment: Environment;
  /** Changes go to the copy of a file first. */
  readonly isCopy: boolean;
  /** What is typed and not saved is more or less than before. */
  readonly touched: () => void;
  /** Opens another table with the rows that match. */
  readonly follow: (schema: string, table: string, filters: readonly Filter[]) => void;
};

const nothingYet: Extent = { first: 0, count: 0, start: true, end: true };

export async function readCells(
  sheet: number,
  from: number,
  count: number,
): Promise<readonly (readonly Cell[])[]> {
  const answer = await call('cells', { sheet, from, count }, z.unknown());
  if (!isRows(answer)) {
    throw new Error('The rows have an unknown form');
  }
  return answer;
}

/** The rows of one table: looking, filtering, sorting and changing. */
export class RowsView {
  readonly element: HTMLElement;
  readonly #where: Where;
  readonly #status = el('span', { class: 'status-text', with: { role: 'status' } });
  readonly #tools = el('div', { class: 'row' });
  readonly #holder = el('div', { class: 'grid-holder' });
  readonly #bar = el('div', {
    class: 'changes',
    with: { role: 'region', 'aria-label': 'Changes' },
  });
  readonly #journal = new Journal();
  readonly grid: Grid;
  #filters: Filters | undefined;
  #table: Table | undefined;
  #identity: readonly number[] = [];
  #sheet = 0;
  #lock: keyof typeof locks | null = null;
  #view: View;
  #extent = nothingYet;
  #isTurning = false;
  #run = 0;
  #count: number | undefined;
  #editor: HTMLElement | undefined;
  /** How many new rows the grid knows. */
  #fresh = 0;

  constructor(where: Where, filters: readonly Filter[] = []) {
    this.#where = where;
    this.#view = { ...everything, filters };
    this.grid = new Grid(where.table, {
      columns: [],
      count: () => 0,
      read: () => Promise.resolve([]),
    });
    this.#holder.append(this.grid.element);
    this.#bar.hidden = true;
    this.element = el(
      'section',
      {
        class: 'rows',
        with: { 'aria-label': where.table },
        on: { keydown: (event) => this.#key(event) },
      },
      this.#holder,
      this.#bar,
      el('footer', { class: 'status' }, this.#status, el('span', { class: 'gap' }), this.#tools),
    );
  }

  get hasChanges(): boolean {
    return this.#journal.count > 0;
  }

  get columns(): readonly TableColumn[] {
    return this.#table?.columns ?? [];
  }

  /** Reads the table with the filters and the order of now. */
  async open(): Promise<void> {
    this.#run += 1;
    const run = this.#run;
    this.#say('Loading', true);
    const before = this.#sheet;
    this.#sheet = 0;
    if (before !== 0) {
      await call('stop', { sheet: before }, nothing).catch(() => undefined);
      await call('close-sheet', { sheet: before }, nothing).catch(() => undefined);
    }
    try {
      const { workspace, schema, table } = this.#where;
      const answer = await call('browse', { workspace, schema, table, view: this.#view }, browsed);
      if (run !== this.#run) {
        await call('close-sheet', { sheet: answer.sheet }, nothing);
        return;
      }
      this.#sheet = answer.sheet;
      this.#table = answer.table;
      this.#identity = answer.identity;
      this.#lock = answer.locked;
      this.#count = undefined;
      this.#extent = await call('turn', { sheet: answer.sheet, to: 'start' }, extent);
      if (run !== this.#run) {
        return;
      }
      this.#show();
    } catch (error) {
      if (run === this.#run) {
        this.#fail(error);
      }
    }
  }

  async close(): Promise<void> {
    this.#run += 1;
    if (this.#sheet !== 0) {
      const sheet = this.#sheet;
      this.#sheet = 0;
      await call('stop', { sheet }, nothing).catch(() => undefined);
      await call('close-sheet', { sheet }, nothing).catch(() => undefined);
    }
  }

  #fail(error: unknown): void {
    const text = words(error);
    this.#say(text, false, true);
    fill(
      this.#tools,
      button('Try again', () => void this.open(), { icon: 'reload' }),
    );
  }

  #say(text: string, isBusy = false, isTrouble = false): void {
    this.#status.textContent = text;
    this.#status.dataset['trouble'] = String(isTrouble);
    this.element.setAttribute('aria-busy', String(isBusy));
    if (isBusy) {
      fill(
        this.#tools,
        button('Stop', () => void this.#stop(), { icon: 'stop' }),
      );
    }
  }

  async #stop(): Promise<void> {
    const run = this.#run;
    while (
      run === this.#run &&
      this.#sheet !== 0 &&
      this.element.getAttribute('aria-busy') === 'true'
    ) {
      await call('stop', { sheet: this.#sheet }, nothing);
      await pause(200);
    }
  }

  #show(): void {
    const table = this.#table;
    if (!table) {
      return;
    }
    if (!this.#filters) {
      this.#filters = new Filters(table.columns, (part) => {
        this.#view = { ...this.#view, ...part };
        void this.#leave(() => this.open());
      });
      this.element.prepend(this.#filters.element);
      if (this.#view.filters.length > 0) {
        this.#filters.use(this.#view.filters);
      }
    }
    const isEditable = this.#lock === null;
    this.grid.use({
      columns: table.columns.map((column, place) => ({
        name: column.name,
        type: column.type,
        isNumber: ['integer', 'decimal', 'float', 'double', 'year'].includes(column.kind),
        isKey: this.#identity.includes(place),
      })),
      count: () => this.#inserts.length + this.#extent.count,
      read: (from, count) => this.#read(from, count),
      typed: (row, column) => this.#typed(row, column),
      state: (row) => this.#state(row),
      near: (end) => void this.#near(end),
      sort: (column, add) => void this.#leave(() => this.#sort(column, add)),
      sorted: (column) => {
        const sort = this.#view.sort.find((one) => one.column === table.columns[column]?.name);
        return sort && (sort.descending ? 'descending' : 'ascending');
      },
      ...(isEditable && {
        edit: (row: number, column: number, letters?: string) =>
          void this.#edit(row, column, letters),
      }),
      open: (row, column) => void this.#openValue(row, column),
      menu: (event) => this.#menu(event),
      copy: () => void this.#copy(),
    });
    this.#draw();
  }

  get #inserts(): readonly number[] {
    return [...this.#journal.now.inserts.keys()];
  }

  /** The number that the core knows a row by, or the new row that is meant. */
  #real(row: number): { readonly row: number } | { readonly insert: number } {
    const insert = this.#inserts[row];
    return insert === undefined
      ? { row: this.#extent.first + row - this.#inserts.length }
      : { insert };
  }

  async #read(from: number, count: number): Promise<readonly (readonly Cell[])[]> {
    const fresh = this.#inserts.length;
    const blank: readonly Cell[] = this.columns.map(() => ({ default: true }));
    const own = Array.from({ length: Math.max(0, Math.min(fresh - from, count)) }, () => blank);
    const rest = count - own.length;
    const start = this.#extent.first + Math.max(0, from - fresh);
    return rest > 0 && this.#sheet !== 0
      ? [...own, ...(await readCells(this.#sheet, start, rest))]
      : own;
  }

  #typed(row: number, column: number): Cell | undefined {
    const name = this.columns[column]?.name ?? '';
    const real = this.#real(row);
    const { updates, inserts } = this.#journal.now;
    const values = 'insert' in real ? inserts.get(real.insert) : updates.get(real.row);
    const input = values?.[name];
    if (input === undefined) {
      return 'insert' in real ? { default: true } : undefined;
    }
    return preview(input);
  }

  #state(row: number): 'deleted' | 'inserted' | undefined {
    const real = this.#real(row);
    if ('insert' in real) {
      return 'inserted';
    }
    return this.#journal.now.deletes.has(real.row) ? 'deleted' : undefined;
  }

  #draw(): void {
    const { count, start, end } = this.#extent;
    const guess = this.#table?.rows;
    const isWhole = start && end;
    const hasFilter = this.#view.filters.length > 0 || this.#view.condition.trim() !== '';
    const known = this.#count === undefined ? '' : ` of ${this.#count.toLocaleString('en')}`;
    const about = guess && !hasFilter ? ` of about ${guess.toLocaleString('en')}` : '';
    const sizes = isWhole ? rowsText(count) : `${rowsText(count)} loaded${known || about}`;
    const lock = this.#lock === null ? '' : `, ${locks[this.#lock]}`;
    this.#say(count === 0 && hasFilter ? 'No matching rows' : `${sizes}${lock}`);
    fill(
      this.#tools,
      isWhole || this.#count !== undefined
        ? undefined
        : button('Count', () => void this.#countAll(), { kind: 'plain' }),
      isWhole ? undefined : button('First', () => void this.#go('start'), { kind: 'plain' }),
      isWhole ? undefined : button('Last', () => void this.#go('end'), { kind: 'plain' }),
      this.#lock === null
        ? button('Add row', () => this.addRow(), { icon: 'add', kind: 'plain', keys: keys('I') })
        : undefined,
      button('Export', () => void exportRows(this.#where.table, { sheet: this.#sheet }), {
        kind: 'plain',
      }),
      button('Filter', () => this.openFilter(), { icon: 'filter', kind: 'plain', keys: keys('F') }),
      button('Reload', () => void this.#leave(() => this.open()), {
        icon: 'reload',
        kind: 'plain',
        keys: keys('R'),
      }),
    );
    this.#drawBar();
  }

  #drawBar(): void {
    this.#where.touched();
    const { count } = this.#journal;
    this.#bar.hidden = count === 0;
    fill(
      this.#bar,
      el('span', { with: { role: 'status' } }, `${rowsText(count)} changed, not saved`),
      el('span', { class: 'gap' }),
      button('Undo', () => this.#step('undo'), { kind: 'plain', keys: keys('Z') }),
      button('Discard', () => this.#discard()),
      button('Review', () => void this.save(), { kind: 'primary', keys: keys('S') }),
    );
  }

  #changed(): void {
    const { size } = this.#journal.now.inserts;
    // What was read stays valid until rows move. Without it the next key would find no cell.
    if (size === this.#fresh) {
      this.grid.redraw();
    } else {
      this.grid.reload();
    }
    this.#fresh = size;
    this.#drawBar();
  }

  #discard(): void {
    this.#journal.clear();
    this.#changed();
    this.grid.focus();
  }

  #step(way: 'undo' | 'redo'): void {
    this.#journal[way]();
    this.#changed();
  }

  /** Something that forgets what was typed. Somebody has to agree when there is anything. */
  async #leave(go: () => Promise<void>): Promise<void> {
    if (this.hasChanges) {
      await tell(
        'Not saved',
        el('p', {}, `${rowsText(this.#journal.count)} changed. Save or discard first`),
      );
      return;
    }
    await go();
  }

  openFilter(): void {
    this.#filters?.open();
  }

  async #sort(place: number, add: boolean): Promise<void> {
    const column = this.columns[place]?.name;
    if (column === undefined) {
      return;
    }
    const now = this.#view.sort.find((one) => one.column === column);
    const others = add ? this.#view.sort.filter((one) => one.column !== column) : [];
    const next = now?.descending ? [] : [{ column, descending: now !== undefined }];
    this.#view = { ...this.#view, sort: [...others, ...next] };
    await this.open();
  }

  async #go(to: 'start' | 'end'): Promise<void> {
    await this.#leave(async () => {
      await this.#turn(to);
      this.grid.reload();
      this.grid.go(to === 'start' ? 0 : this.#extent.count - 1, this.grid.place.column);
      this.grid.focus();
    });
  }

  async #turn(to: 'start' | 'end' | 'forward' | 'back'): Promise<void> {
    if (this.#isTurning || this.#sheet === 0) {
      return;
    }
    this.#isTurning = true;
    const run = this.#run;
    const { first } = this.#extent;
    this.#say('Loading', true);
    try {
      const next = await call('turn', { sheet: this.#sheet, to }, extent);
      if (run !== this.#run) {
        return;
      }
      this.#extent = next;
      this.#draw();
      this.grid.resize(to === 'forward' || to === 'back' ? first - next.first : 0);
    } catch (error) {
      if (run === this.#run) {
        this.#fail(error);
      }
    } finally {
      this.#isTurning = false;
    }
  }

  async #near(end: 'start' | 'end'): Promise<void> {
    const hasMore = end === 'end' ? !this.#extent.end : !this.#extent.start;
    if (hasMore && this.#status.dataset['trouble'] !== 'true') {
      await this.#turn(end === 'end' ? 'forward' : 'back');
    }
  }

  async #countAll(): Promise<void> {
    const run = this.#run;
    this.#say('Counting', true);
    try {
      const count = await call('count', { sheet: this.#sheet }, z.number());
      if (run === this.#run) {
        this.#count = count;
        this.#draw();
      }
    } catch (error) {
      if (run === this.#run && error instanceof Trouble && error.kind === 'stopped') {
        this.#draw();
      } else if (run === this.#run) {
        this.#fail(error);
      }
    }
  }

  #keep(row: number, column: string, input: Input | undefined): void {
    const real = this.#real(row);
    if ('insert' in real) {
      this.#journal.setNew(real.insert, column, input ?? { kind: 'default' });
    } else {
      this.#journal.set(real.row, column, input);
    }
    this.#changed();
  }

  #input(row: number, name: string): Input | undefined {
    const real = this.#real(row);
    const { updates, inserts } = this.#journal.now;
    return 'insert' in real ? inserts.get(real.insert)?.[name] : updates.get(real.row)?.[name];
  }

  async #openValue(row: number, place: number): Promise<void> {
    const column = this.columns[place];
    const real = this.#real(row);
    if (!column) {
      return;
    }
    const typed = this.#input(row, column.name);
    const fresh: Input | undefined = 'insert' in real ? { kind: 'text', value: '' } : undefined;
    try {
      const input = await openValue({
        sheet: this.#sheet,
        row: 'row' in real ? real.row : 0,
        column: place,
        name: column.name,
        type: column.type,
        nullable: column.nullable,
        isLocked: this.#lock !== null || column.generated || column.kind === 'spatial',
        typed: typed && typed.kind !== 'default' ? typed : fresh,
      });
      if (input) {
        this.#keep(row, column.name, input);
      }
    } catch (error) {
      await tell(column.name, el('p', {}, words(error)));
    }
    this.grid.focus();
  }

  /** Puts a field on the cell. What does not fit on one line gets a window. */
  async #edit(row: number, place: number, letters?: string): Promise<void> {
    const column = this.columns[place];
    const cell = this.grid.cell(row, place);
    if (!column || cell === undefined || this.#state(row) === 'deleted') {
      return;
    }
    if (column.generated || column.kind === 'spatial') {
      await tell(
        column.name,
        el('p', {}, column.generated ? 'Computed by the server' : 'Only with a query'),
      );
      return;
    }
    const isShort = cell === null || typeof cell === 'string' || 'default' in cell;
    const value = typeof cell === 'string' ? cell : '';
    if (!isShort || /[\r\n]/.test(value)) {
      await this.#openValue(row, place);
      return;
    }
    this.#editor?.remove();
    const input = el('input', {
      class: 'editor',
      with: { type: 'text', 'aria-label': column.name, spellcheck: 'false', autocomplete: 'off' },
    });
    input.value = letters ?? value;
    const list = column.choices.length > 0 && column.type.startsWith('enum') ? column.choices : [];
    const names = el(
      'datalist',
      { with: { id: 'choices' } },
      ...list.map((name) => el('option', { with: { value: name } })),
    );
    if (list.length > 0) {
      input.setAttribute('list', 'choices');
    }
    const box = this.grid.box({ row, column: place });
    const holder = el('div', { class: 'editor-holder' }, input, names);
    holder.style.left = `${Math.max(0, box.left)}px`;
    holder.style.top = `${box.top}px`;
    holder.style.width = `${Math.max(box.width, 120)}px`;
    let isDone = false;
    const release = track(() => input.value !== value);
    input.addEventListener('input', typed);
    const finish = (isKept: boolean, next?: Place): void => {
      if (isDone) {
        return;
      }
      isDone = true;
      release();
      this.#editor = undefined;
      const typed = input.value;
      holder.remove();
      if (isKept && (typed !== value || letters !== undefined || cell === null)) {
        const isUntouched = cell === null && typed === '' && letters === undefined;
        if (!isUntouched && !(typed === value && cell !== null)) {
          this.#keep(row, column.name, { kind: 'text', value: typed });
        }
      }
      this.grid.focus();
      if (next) {
        this.grid.go(next.row, next.column);
      }
    };
    input.addEventListener('keydown', (event) => {
      event.stopPropagation();
      if (event.isComposing) {
        return;
      }
      if (event.key === 'Enter') {
        event.preventDefault();
        finish(true, { row: row + 1, column: place });
      } else if (event.key === 'Escape') {
        event.preventDefault();
        finish(false);
      } else if (event.key === 'Tab') {
        event.preventDefault();
        finish(true, { row, column: place + (event.shiftKey ? -1 : 1) });
      }
    });
    input.addEventListener('blur', () => {
      // A question that comes over the field does not end what is typed in it.
      if (document.querySelector('dialog[open]') === null) {
        finish(true);
      }
    });
    this.#editor = holder;
    this.#holder.append(holder);
    input.focus();
    if (letters === undefined) {
      input.select();
    }
    this.grid.element.addEventListener('scroll', () => finish(true), { once: true });
  }

  addRow(values: Readonly<Record<string, Input>> = {}): void {
    if (this.#lock !== null) {
      return;
    }
    this.#journal.add(values);
    this.#changed();
    const place = this.columns.findIndex((column) => !column.counts && !column.generated);
    this.grid.go(this.#inserts.length - 1, Math.max(0, place));
    this.grid.focus();
  }

  #delete(): void {
    if (this.#lock !== null) {
      return;
    }
    const [low, high] = this.grid.range;
    const chosen = Array.from({ length: high - low + 1 }, (_, at) => this.#real(low + at));
    this.#journal.toggleDeletes(
      chosen.flatMap((real) => ('row' in real ? [real.row] : [])),
      chosen.flatMap((real) => ('insert' in real ? [real.insert] : [])),
    );
    this.#changed();
  }

  /** Copies a row into a new one, without what the server counts itself. */
  async #duplicate(): Promise<void> {
    const real = this.#real(this.grid.place.row);
    if ('insert' in real) {
      this.addRow(this.#journal.now.inserts.get(real.insert));
      return;
    }
    const wanted = this.columns.flatMap((column, place) =>
      column.counts || column.generated ? [] : [[column.name, place] as const],
    );
    const values = await Promise.all(
      wanted.map(
        async ([name, place]) => [name, await readWhole(this.#sheet, real.row, place)] as const,
      ),
    );
    this.addRow(Object.fromEntries(values));
  }

  async #copy(format?: Format): Promise<void> {
    const [low, high] = this.grid.range;
    const { row, column } = this.grid.place;
    const first = this.#real(low);
    const last = this.#real(high);
    if ('insert' in first || 'insert' in last) {
      const cell = this.grid.cell(row, column);
      if (typeof cell === 'string') {
        await copy(cell);
      }
      return;
    }
    const isCell = format === undefined && low === high;
    try {
      await copyRows({
        sheet: this.#sheet,
        from: first.row,
        to: last.row,
        ...(isCell && { column }),
        format: format ?? (isCell ? 'plain' : 'tsv'),
      });
      const what = isCell ? 'Copied' : `${rowsText(high - low + 1)} copied`;
      this.#status.textContent = what;
    } catch (error) {
      await tell('Not copied', el('p', {}, words(error)));
    }
  }

  #relations(row: number, place: number): readonly Choice[] {
    const table = this.#table;
    const name = this.columns[place]?.name ?? '';
    const real = this.#real(row);
    if (!table || 'insert' in real) {
      return [];
    }
    const go = async (
      schema: string,
      other: string,
      pairs: readonly (readonly [string, string])[],
    ): Promise<void> => {
      const filters = await Promise.all(
        pairs.map(async ([own, theirs]): Promise<Filter> => {
          const at = this.columns.findIndex((column) => column.name === own);
          const value = await readWhole(this.#sheet, real.row, at);
          return value.kind === 'text' || value.kind === 'hex'
            ? {
                column: theirs,
                operator: 'is',
                value: value.kind === 'hex' ? `0x${value.value}` : value.value,
                until: '',
              }
            : { column: theirs, operator: 'null', value: '', until: '' };
        }),
      );
      this.#where.follow(schema, other, filters);
    };
    return [
      ...table.outgoing
        .filter((relation) => relation.columns.includes(name))
        .map((relation) => ({
          name: `Go to ${relation.other_table}`,
          choose: () =>
            void go(
              relation.other_schema,
              relation.other_table,
              relation.columns.map((own, at) => [own, relation.other_columns[at] ?? '']),
            ),
        })),
      ...table.incoming
        .filter((relation) => relation.other_columns.includes(name))
        .map((relation) => ({
          name: `Rows in ${relation.table} (${relation.columns.join(', ')})`,
          choose: () =>
            void go(
              relation.schema,
              relation.table,
              relation.other_columns.map((own, at) => [own, relation.columns[at] ?? '']),
            ),
        })),
    ];
  }

  #filterBy(row: number, place: number): void {
    const column = this.columns[place]?.name ?? null;
    const cell = this.grid.cell(row, place);
    if (cell === null) {
      this.#filters?.open({ column, operator: 'null' });
    } else if (typeof cell === 'string') {
      this.#filters?.open({ column, operator: 'is', value: cell });
    } else {
      this.#filters?.open({ column });
      return;
    }
    this.#filters?.apply();
  }

  #menu(event: MouseEvent): void {
    const { row, column } = this.grid.place;
    const about = this.columns[column];
    const isLocked = this.#lock !== null;
    const isFixed = isLocked || about === undefined || about.generated;
    if (!about) {
      return;
    }
    menu({ x: event.clientX, y: event.clientY }, [
      { name: 'Open value', keys: 'Space', choose: () => void this.#openValue(row, column) },
      { name: 'Filter by this value', choose: () => this.#filterBy(row, column) },
      ...this.#relations(row, column),
      { name: 'Copy', keys: keys('C'), choose: () => void this.#copy() },
      { name: 'Copy as INSERT', choose: () => void this.#copy('insert') },
      { name: 'Copy as CSV', choose: () => void this.#copy('csv') },
      { name: 'Copy as JSON', choose: () => void this.#copy('json') },
      {
        name: 'Set to NULL',
        isOff: isFixed || !about.nullable,
        choose: () => this.#keep(row, about.name, { kind: 'null' }),
      },
      {
        name: 'Set to empty',
        isOff: isFixed || !['text', 'binary', 'choice'].includes(about.kind),
        choose: () => this.#keep(row, about.name, { kind: 'text', value: '' }),
      },
      {
        name: 'Set to default',
        isOff: isFixed,
        choose: () => this.#keep(row, about.name, { kind: 'default' }),
      },
      { name: 'Duplicate row', isOff: isLocked, choose: () => void this.#duplicate() },
      { name: 'Delete', keys: keys('\u232b'), isOff: isLocked, choose: () => this.#delete() },
    ]);
  }

  /** Shows what would be saved, and saves it when somebody agrees. */
  async save(): Promise<void> {
    if (!this.hasChanges) {
      return;
    }
    const changes = this.#journal.changes();
    const input = { sheet: this.#sheet, changes };
    try {
      const wanted = await call('plan', input, plan);
      if (!(await review(wanted, this.#where.environment === 'production', this.#where.isCopy))) {
        return;
      }
      this.#say('Saving', true);
      const { applied: done, extent: next } = await call('apply', input, applied);
      this.#journal.clear();
      this.#fresh = 0;
      this.#extent = next;
      this.#draw();
      this.grid.reload();
      this.#status.textContent = `${rowsText(done.rows)} ${this.#where.isCopy ? 'applied' : 'saved'}`;
      if (done.altered.length > 0) {
        await tell(
          'Stored differently',
          ...done.altered.map(({ row, column, typed, stored }) =>
            el('p', {}, `${column} (${row}): ${typed} \u2192 ${stored ?? 'NULL'}`),
          ),
        );
      }
    } catch (error) {
      this.#draw();
      await tell('Not saved', el('p', {}, words(error)));
    }
    this.grid.focus();
  }

  #key(event: KeyboardEvent): void {
    const letter = event.key.toLowerCase();
    if (command(event) && !event.altKey) {
      const acts: Readonly<Record<string, () => void>> = {
        f: () => this.openFilter(),
        i: () => this.addRow(),
        r: () => void this.#leave(() => this.open()),
        s: () => void this.save(),
        z: () => this.#step(event.shiftKey ? 'redo' : 'undo'),
        y: () => this.#step('redo'),
        backspace: () => this.#delete(),
        delete: () => this.#delete(),
      };
      const act = acts[letter];
      const isField = event.target instanceof HTMLInputElement;
      if (act && !(isField && ['z', 'y', 'backspace', 'delete'].includes(letter))) {
        event.preventDefault();
        act();
      }
    } else if (event.key === 'Delete' && event.target === this.grid.element) {
      event.preventDefault();
      this.#delete();
    }
  }
}
