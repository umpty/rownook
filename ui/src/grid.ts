import { type Cell, shown } from './cell.ts';
import { command, el } from './dom.ts';

type GridColumn = {
  readonly name: string;
  readonly type: string;
  readonly isNumber: boolean;
  /** Part of what names a row. */
  readonly isKey?: boolean;
};

type RowState = 'deleted' | 'inserted' | undefined;

export type GridSource = {
  readonly columns: readonly GridColumn[];
  count: () => number;
  /** Rows from `from` on. Fewer when there are no more. */
  read: (from: number, count: number) => Promise<readonly (readonly Cell[])[]>;
  /** A value that was typed and not saved yet. */
  typed?: (row: number, column: number) => Cell | undefined;
  state?: (row: number) => RowState;
  /** Somebody comes close to an end of what is here. */
  near?: (end: 'start' | 'end') => void;
  sort?: (column: number, add: boolean) => void;
  sorted?: (column: number) => 'ascending' | 'descending' | undefined;
  /** Somebody wants to change a cell. `letters` are what was typed already. */
  edit?: (row: number, column: number, letters?: string) => void;
  open?: (row: number, column: number) => void;
  menu?: (event: MouseEvent) => void;
  moved?: () => void;
  copy?: () => void;
};

export type Place = { readonly row: number; readonly column: number };

const rowHeight = 24;
const part = 200;
const spare = 6;
const nearRows = 400;
const narrowest = 48;
const widest = 420;
const padding = 22;

type Line = {
  readonly element: HTMLElement;
  readonly cells: HTMLElement[];
  row: number;
  isStale: boolean;
};

/** A table of any length. It holds elements only for what can be seen, and asks for rows when they come close. */
export class Grid {
  readonly element: HTMLElement;
  readonly #scroller: HTMLElement;
  readonly #spacer: HTMLElement;
  readonly #sheet: HTMLElement;
  readonly #header: HTMLElement;
  readonly #body: HTMLElement;
  readonly #id: string;
  #source: GridSource;
  #widths: number[] = [];
  #lefts: number[] = [];
  #lines: Line[] = [];
  #columns: readonly [number, number] = [0, 0];
  #parts = new Map<number, readonly (readonly Cell[])[]>();
  #asked = new Set<number>();
  #version = 0;
  #frame = 0;
  #place: Place = { row: 0, column: 0 };
  #anchor = 0;
  #measured = false;
  static #next = 0;

  constructor(label: string, source: GridSource) {
    Grid.#next += 1;
    this.#id = `grid-${Grid.#next}`;
    this.#source = source;
    this.#header = el('div', { class: 'grid-header', with: { role: 'row', 'aria-rowindex': 1 } });
    this.#body = el('div', { class: 'grid-body', with: { role: 'rowgroup' } });
    this.#sheet = el('div', { class: 'grid-sheet' }, this.#header, this.#body);
    this.#spacer = el('div', { class: 'grid-spacer' }, this.#sheet);
    this.#scroller = el(
      'div',
      {
        class: 'grid',
        with: { role: 'grid', tabindex: 0, 'aria-label': label, 'aria-multiselectable': 'true' },
        on: {
          scroll: () => this.#schedule(),
          keydown: (event) => this.#key(event),
          mousedown: (event) => this.#press(event),
          dblclick: (event) => this.#double(event),
          contextmenu: (event) => this.#menu(event),
        },
      },
      this.#spacer,
    );
    this.element = this.#scroller;
    new ResizeObserver(() => this.#schedule()).observe(this.#scroller);
    this.use(source);
  }

  /** Shows other columns, from the first row on. */
  use(source: GridSource): void {
    this.#source = source;
    this.#widths = source.columns.map((column) => this.#fit(column.name, []));
    this.#measured = false;
    this.#place = { row: 0, column: 0 };
    this.#anchor = 0;
    this.#scroller.scrollTo(0, 0);
    this.#layout();
    this.reload();
  }

  /** Forgets what was read, and stays where it is. */
  reload(): void {
    this.#version += 1;
    this.#parts.clear();
    this.#asked.clear();
    this.redraw();
  }

  /** Rows came or went. `before` is how many of them are in front of the others. */
  resize(before = 0): void {
    if (before !== 0) {
      this.#place = { ...this.#place, row: Math.max(0, this.#place.row + before) };
      this.#anchor = Math.max(0, this.#anchor + before);
      this.#version += 1;
      this.#parts.clear();
      this.#asked.clear();
      this.#stretch();
      this.#scroller.scrollTop += before * rowHeight;
    }
    this.redraw();
  }

  /** Draws every cell again. */
  redraw(): void {
    for (const line of this.#lines) {
      line.isStale = true;
    }
    this.#head();
    this.#stretch();
    this.#schedule();
  }

  get place(): Place {
    return this.#place;
  }

  /** The first and the last row that are chosen. */
  get range(): readonly [number, number] {
    return [Math.min(this.#place.row, this.#anchor), Math.max(this.#place.row, this.#anchor)];
  }

  focus(): void {
    this.#scroller.focus({ preventScroll: true });
  }

  /** A cell that was read already. */
  cell(row: number, column: number): Cell | undefined {
    const typed = this.#source.typed?.(row, column);
    return typed === undefined
      ? this.#parts.get(Math.floor(row / part))?.[row % part]?.[column]
      : typed;
  }

  #fit(name: string, texts: readonly string[], isCode = false): number {
    const pen = document.createElement('canvas').getContext('2d');
    if (!pen) {
      return widest / 2;
    }
    const { fontFamily, fontSize } = getComputedStyle(this.#scroller);
    // Digits are all as wide as a zero in the grid, and a canvas does not know that.
    const measure = (text: string): number => pen.measureText(text.replace(/\d/g, '0')).width;
    pen.font = `600 ${fontSize} ${fontFamily}`;
    const head = measure(name) + rowHeight / 2;
    const code = getComputedStyle(this.#scroller).getPropertyValue('--font-code');
    pen.font = `${fontSize} ${isCode ? code : fontFamily}`;
    const width = Math.max(head, ...texts.map((text) => measure(text.slice(0, 80))));
    return Math.min(widest, Math.max(narrowest, Math.ceil(width) + padding));
  }

  /** Makes the columns as wide as their first values, one time. */
  #measure(rows: readonly (readonly Cell[])[]): void {
    this.#measured = true;
    this.#widths = this.#source.columns.map((column, place) =>
      this.#fit(
        column.name,
        rows.map((row) => shown(row[place] ?? null).text),
        rows.some((row) => shown(row[place] ?? null).look === 'bytes'),
      ),
    );
    this.#layout();
  }

  #layout(): void {
    let left = 0;
    this.#lefts = this.#widths.map((width) => {
      left += width;
      return left - width;
    });
    this.#lines = [];
    this.#body.replaceChildren();
    this.#columns = [0, 0];
    this.#stretch();
  }

  #width(): number {
    return (this.#lefts.at(-1) ?? 0) + (this.#widths.at(-1) ?? 0);
  }

  #stretch(): void {
    const count = this.#source.count();
    this.#spacer.style.height = `${(count + 1) * rowHeight}px`;
    this.#spacer.style.width = `${this.#width()}px`;
    this.#scroller.setAttribute('aria-rowcount', String(count + 1));
    this.#scroller.setAttribute('aria-colcount', String(this.#source.columns.length));
  }

  #head(): void {
    this.#header.replaceChildren(
      ...this.#source.columns.map((column, place) => {
        const sorted = this.#source.sorted?.(place);
        const sign = sorted === 'ascending' ? '\u2191' : '\u2193';
        const cell = el(
          'div',
          {
            class: `grid-head ${column.isNumber ? 'number' : ''}`,
            with: {
              role: 'columnheader',
              title: `${column.name}  ${column.type}`,
              'aria-colindex': place + 1,
              'aria-sort': sorted ?? (this.#source.sort ? 'none' : undefined),
              'data-column': place,
              'data-key': column.isKey === true,
              'data-sorts': this.#source.sort !== undefined,
            },
          },
          el('span', { class: 'grid-name' }, column.name),
          sorted && el('span', { class: 'grid-sort', with: { 'aria-hidden': 'true' } }, sign),
          el('span', { class: 'grid-grip', with: { 'data-grip': place } }),
        );
        cell.style.left = `${this.#lefts[place] ?? 0}px`;
        cell.style.width = `${this.#widths[place] ?? 0}px`;
        return cell;
      }),
    );
  }

  #schedule(): void {
    if (this.#frame === 0) {
      this.#frame = requestAnimationFrame(() => {
        this.#frame = 0;
        this.#draw();
      });
    }
  }

  #seen(): { first: number; last: number } {
    const top = this.#scroller.scrollTop;
    const count = this.#source.count();
    const first = Math.min(Math.max(0, Math.floor(top / rowHeight)), Math.max(0, count - 1));
    const rows = Math.ceil(this.#scroller.clientHeight / rowHeight);
    return { first, last: Math.min(count, first + rows + 1) };
  }

  #draw(): void {
    const { scrollLeft, scrollTop, clientWidth, clientHeight } = this.#scroller;
    if (clientHeight === 0) {
      return;
    }
    const count = this.#source.count();
    const { first, last } = this.#seen();
    this.#ask(first, last);
    const from = this.#lefts.findIndex((left, at) => left + (this.#widths[at] ?? 0) > scrollLeft);
    const after = this.#lefts.findIndex((left) => left > scrollLeft + clientWidth);
    const until = after === -1 ? this.#lefts.length : after;
    const start = Math.max(0, from);
    if (this.#columns[0] !== start || this.#columns[1] !== until) {
      this.#columns = [start, until];
      this.#lines = [];
      this.#body.replaceChildren();
    }
    this.#sheet.style.width = `${clientWidth}px`;
    this.#sheet.style.height = `${clientHeight}px`;
    this.#header.style.transform = `translateX(${-scrollLeft}px)`;
    this.#body.style.transform = `translate(${-scrollLeft}px, ${-(scrollTop % rowHeight)}px)`;
    const wanted = Math.min(Math.ceil(clientHeight / rowHeight) + spare, Math.max(0, last - first));
    while (this.#lines.length < wanted) {
      this.#lines.push(this.#line());
    }
    for (const [at, line] of this.#lines.entries()) {
      const row = first + at;
      line.element.hidden = row >= count || at >= wanted;
      if (!line.element.hidden && (line.row !== row || line.isStale)) {
        this.#paint(line, row);
      }
    }
    const active = this.#lines.find((line) => line.row === this.#place.row && !line.element.hidden);
    const cell = active?.cells[this.#place.column - start];
    if (cell) {
      cell.id = `${this.#id}-active`;
      this.#scroller.setAttribute('aria-activedescendant', cell.id);
    } else {
      this.#scroller.removeAttribute('aria-activedescendant');
    }
    if (count > 0 && last > count - nearRows) {
      this.#source.near?.('end');
    }
    if (count > 0 && first < nearRows) {
      this.#source.near?.('start');
    }
  }

  #line(): Line {
    const [start, until] = this.#columns;
    const cells = this.#source.columns.slice(start, until).map((column, at) => {
      const place = start + at;
      const cell = el('div', {
        class: `grid-cell ${column.isNumber ? 'number' : ''}`,
        with: { role: 'gridcell', 'aria-colindex': place + 1, 'data-column': place },
      });
      cell.style.left = `${this.#lefts[place] ?? 0}px`;
      cell.style.width = `${this.#widths[place] ?? 0}px`;
      return cell;
    });
    const element = el('div', { class: 'grid-row', with: { role: 'row' } }, ...cells);
    element.style.width = `${this.#width()}px`;
    this.#body.append(element);
    return { element, cells, row: -1, isStale: true };
  }

  #paint(line: Line, row: number): void {
    const values = this.#parts.get(Math.floor(row / part))?.[row % part];
    const [low, high] = this.range;
    const isChosen = row >= low && row <= high;
    const { element } = line;
    line.row = row;
    line.isStale = false;
    element.setAttribute('aria-rowindex', String(row + 2));
    element.setAttribute('aria-selected', String(isChosen));
    const state = this.#source.state?.(row) ?? '';
    element.dataset['state'] = state;
    element.dataset['stripe'] = String(row % 2);
    for (const [at, cell] of line.cells.entries()) {
      const place = this.#columns[0] + at;
      const typed = this.#source.typed?.(row, place);
      const value = typed === undefined ? values?.[place] : typed;
      const { text, look } = value === undefined ? { text: '', look: 'wait' } : shown(value);
      if (cell.textContent !== text) {
        cell.textContent = text;
      }
      cell.dataset['look'] = look;
      // In a new row, what nobody typed is only the default.
      const isUntouched = state === 'inserted' && text === 'DEFAULT' && look === 'null';
      cell.dataset['typed'] = String(typed !== undefined && !isUntouched);
      const isActive = row === this.#place.row && place === this.#place.column;
      cell.dataset['active'] = String(isActive);
      if (cell.id && !isActive) {
        cell.removeAttribute('id');
      }
    }
  }

  #ask(first: number, last: number): void {
    const until = Math.min(this.#source.count(), last + part / 2);
    for (let at = Math.floor(Math.max(0, first - part / 2) / part); at * part < until; at += 1) {
      const known = this.#parts.get(at);
      const isShort = known !== undefined && known.length < part;
      const canGrow = isShort && at * part + known.length < this.#source.count();
      if ((known === undefined || canGrow) && !this.#asked.has(at)) {
        this.#asked.add(at);
        void this.#read(at, this.#version);
      }
    }
  }

  async #read(at: number, version: number): Promise<void> {
    try {
      const rows = await this.#source.read(at * part, part);
      if (version !== this.#version) {
        return;
      }
      this.#parts.set(at, rows);
      if (!this.#measured && rows.length > 0) {
        this.#measure(rows);
        this.#head();
      }
      this.#forget(at);
      for (const line of this.#lines) {
        if (Math.floor(line.row / part) === at) {
          line.isStale = true;
        }
      }
      this.#schedule();
    } finally {
      if (version === this.#version) {
        this.#asked.delete(at);
      }
    }
  }

  /** What is far away is let go. The core still has it. */
  #forget(near: number): void {
    const most = 40;
    if (this.#parts.size > most) {
      for (const at of this.#parts.keys()) {
        if (Math.abs(at - near) > most / 2) {
          this.#parts.delete(at);
        }
      }
    }
  }

  /** Goes to a cell and makes sure that it can be seen. */
  go(row: number, column: number, extend = false): void {
    const count = this.#source.count();
    if (count === 0 || this.#source.columns.length === 0) {
      return;
    }
    const next = {
      row: Math.min(Math.max(0, row), count - 1),
      column: Math.min(Math.max(0, column), this.#source.columns.length - 1),
    };
    this.#place = next;
    if (!extend) {
      this.#anchor = next.row;
    }
    this.#show(next);
    for (const line of this.#lines) {
      line.isStale = true;
    }
    this.#schedule();
    this.#source.moved?.();
  }

  #show({ row, column }: Place): void {
    const { clientHeight, clientWidth, scrollTop, scrollLeft } = this.#scroller;
    const top = row * rowHeight;
    const room = clientHeight - rowHeight;
    if (top < scrollTop) {
      this.#scroller.scrollTop = top;
    } else if (top + rowHeight > scrollTop + room) {
      this.#scroller.scrollTop = top + rowHeight - room;
    }
    const left = this.#lefts[column] ?? 0;
    const width = this.#widths[column] ?? 0;
    if (left < scrollLeft) {
      this.#scroller.scrollLeft = left;
    } else if (left + width > scrollLeft + clientWidth) {
      this.#scroller.scrollLeft = Math.min(left, left + width - clientWidth);
    }
  }

  /** Where a cell is, so that a field can lie on it. */
  box({ row, column }: Place): { left: number; top: number; width: number; height: number } {
    const { scrollLeft, scrollTop } = this.#scroller;
    return {
      left: (this.#lefts[column] ?? 0) - scrollLeft,
      top: (row + 1) * rowHeight - scrollTop,
      width: this.#widths[column] ?? 0,
      height: rowHeight,
    };
  }

  #key(event: KeyboardEvent): void {
    const { row, column } = this.#place;
    const page = Math.max(1, Math.floor(this.#scroller.clientHeight / rowHeight) - 2);
    const far = command(event);
    const last = this.#source.count() - 1;
    const steps: Readonly<Record<string, readonly [number, number]>> = {
      ArrowDown: [far ? last : row + 1, column],
      ArrowUp: [far ? 0 : row - 1, column],
      ArrowLeft: [row, far ? 0 : column - 1],
      ArrowRight: [row, far ? Number.POSITIVE_INFINITY : column + 1],
      PageDown: [row + page, column],
      PageUp: [row - page, column],
      Home: [far ? 0 : row, far ? column : 0],
      End: [far ? last : row, far ? column : Number.POSITIVE_INFINITY],
    };
    const step = steps[event.key];
    if (step && !event.altKey) {
      event.preventDefault();
      this.go(step[0], step[1], event.shiftKey);
      return;
    }
    if (far && event.key.toLowerCase() === 'c' && !event.shiftKey && !event.altKey) {
      event.preventDefault();
      this.#source.copy?.();
    } else if (far && event.key.toLowerCase() === 'a') {
      event.preventDefault();
      this.#anchor = 0;
      this.go(last, column, true);
    } else if (event.key === 'Enter' && event.altKey) {
      event.preventDefault();
      this.#source.open?.(row, column);
    } else if ((event.key === 'Enter' || event.key === 'F2') && !far) {
      event.preventDefault();
      (this.#source.edit ?? this.#source.open)?.(row, column);
    } else if (
      event.key.length === 1 &&
      !far &&
      !event.ctrlKey &&
      !event.altKey &&
      event.key !== ' '
    ) {
      if (this.#source.edit) {
        event.preventDefault();
        this.#source.edit(row, column, event.key);
      }
    } else if (event.key === ' ') {
      event.preventDefault();
      this.#source.open?.(row, column);
    }
  }

  /** The cell under the pointer. */
  #at(event: MouseEvent): Place | undefined {
    const cell = event.target instanceof Element ? event.target.closest('.grid-cell') : null;
    const line = this.#lines.find((candidate) => candidate.element === cell?.parentElement);
    return cell instanceof HTMLElement && line
      ? { row: line.row, column: Number(cell.dataset['column']) }
      : undefined;
  }

  #press(event: MouseEvent): void {
    const target = event.target instanceof HTMLElement ? event.target : undefined;
    if (event.button === 0 && target?.dataset['grip'] !== undefined) {
      this.#stretchColumn(event, Number(target.dataset['grip']));
      return;
    }
    const head = target?.closest('.grid-head');
    if (event.button === 0 && head instanceof HTMLElement) {
      this.#source.sort?.(Number(head.dataset['column']), event.shiftKey);
      return;
    }
    const place = this.#at(event);
    if (!place) {
      return;
    }
    const [low, high] = this.range;
    if (event.button === 2 && place.row >= low && place.row <= high) {
      this.go(place.row, place.column, true);
      this.#anchor = place.row === high ? low : high;
      return;
    }
    this.go(place.row, place.column, event.shiftKey);
    if (event.button === 0) {
      const drag = (moved: MouseEvent): void => {
        const over = this.#at(moved);
        if (over && over.row !== this.#place.row) {
          this.go(over.row, place.column, true);
        }
      };
      const end = (): void => {
        removeEventListener('mousemove', drag);
        removeEventListener('mouseup', end);
      };
      addEventListener('mousemove', drag);
      addEventListener('mouseup', end);
    }
  }

  #double(event: MouseEvent): void {
    const target = event.target instanceof HTMLElement ? event.target : undefined;
    if (target?.dataset['grip'] !== undefined) {
      const column = Number(target.dataset['grip']);
      const texts = [...this.#parts.values()].flat().map((row) => shown(row[column] ?? null).text);
      this.#widths[column] = this.#fit(this.#source.columns[column]?.name ?? '', texts);
      this.#layout();
      this.redraw();
      return;
    }
    const place = this.#at(event);
    if (place) {
      (this.#source.edit ?? this.#source.open)?.(place.row, place.column);
    }
  }

  #menu(event: MouseEvent): void {
    event.preventDefault();
    this.#source.menu?.(event);
  }

  #stretchColumn(event: MouseEvent, column: number): void {
    event.preventDefault();
    const start = event.clientX;
    const width = this.#widths[column] ?? narrowest;
    const drag = (moved: MouseEvent): void => {
      this.#widths[column] = Math.max(narrowest, width + moved.clientX - start);
      this.#layout();
      this.redraw();
    };
    const end = (): void => {
      removeEventListener('mousemove', drag);
      removeEventListener('mouseup', end);
    };
    addEventListener('mousemove', drag);
    addEventListener('mouseup', end);
  }
}
