import type { Cell } from './cell.ts';
import type { Input } from './model.ts';

type Values = Readonly<Record<string, Input>>;

/** Everything that was typed and is not in the database yet. */
export type Edits = {
  readonly updates: ReadonlyMap<number, Values>;
  readonly deletes: ReadonlySet<number>;
  /** New rows, by a number of their own. */
  readonly inserts: ReadonlyMap<number, Values>;
};

export type Change =
  | { readonly action: 'update'; readonly row: number; readonly values: Values }
  | { readonly action: 'delete'; readonly row: number }
  | { readonly action: 'insert'; readonly values: Values };

const none: Edits = { updates: new Map(), deletes: new Set(), inserts: new Map() };

/** The changes of one table, with every earlier state of them. */
export class Journal {
  #states: Edits[] = [none];
  #at = 0;
  #next = 1;

  get now(): Edits {
    return this.#states[this.#at] ?? none;
  }

  get count(): number {
    const { updates, deletes, inserts } = this.now;
    return updates.size + deletes.size + inserts.size;
  }

  get canUndo(): boolean {
    return this.#at > 0;
  }

  get canRedo(): boolean {
    return this.#at < this.#states.length - 1;
  }

  #keep(edits: Edits): void {
    this.#states = [...this.#states.slice(0, this.#at + 1), edits];
    this.#at += 1;
  }

  undo(): void {
    this.#at = Math.max(0, this.#at - 1);
  }

  redo(): void {
    this.#at = Math.min(this.#states.length - 1, this.#at + 1);
  }

  /** Forgets everything, also the way back. */
  clear(): void {
    this.#states = [none];
    this.#at = 0;
  }

  set(row: number, column: string, input: Input | undefined): void {
    const updates = new Map(this.now.updates);
    const { [column]: _, ...others } = updates.get(row) ?? {};
    const values = input === undefined ? others : { ...others, [column]: input };
    if (Object.keys(values).length === 0) {
      updates.delete(row);
    } else {
      updates.set(row, values);
    }
    this.#keep({ ...this.now, updates });
  }

  setNew(insert: number, column: string, input: Input): void {
    const inserts = new Map(this.now.inserts);
    inserts.set(insert, { ...inserts.get(insert), [column]: input });
    this.#keep({ ...this.now, inserts });
  }

  add(values: Values = {}): void {
    const inserts = new Map(this.now.inserts);
    inserts.set(this.#next, values);
    this.#next += 1;
    this.#keep({ ...this.now, inserts });
  }

  /** Marks rows for deletion, or takes the mark away when all of them have it. */
  toggleDeletes(rows: readonly number[], inserts: readonly number[]): void {
    const deletes = new Set(this.now.deletes);
    const updates = new Map(this.now.updates);
    const isMarked = rows.length > 0 && rows.every((row) => deletes.has(row));
    for (const row of rows) {
      if (isMarked) {
        deletes.delete(row);
      } else {
        deletes.add(row);
        updates.delete(row);
      }
    }
    const left = new Map([...this.now.inserts].filter(([insert]) => !inserts.includes(insert)));
    this.#keep({ updates, deletes, inserts: left });
  }

  changes(): readonly Change[] {
    const { updates, deletes, inserts } = this.now;
    return [
      ...[...deletes].map((row): Change => ({ action: 'delete', row })),
      ...[...updates].map(([row, values]): Change => ({ action: 'update', row, values })),
      ...[...inserts.values()].map((values): Change => ({ action: 'insert', values })),
    ];
  }
}

/** What a typed value looks like in the grid. */
export function preview(input: Input): Cell {
  switch (input.kind) {
    case 'null':
      return null;
    case 'default':
      return { default: true };
    case 'hex':
      return { hex: input.value.slice(0, 64), more: input.value.length > 64 };
    case 'text':
      return input.value;
  }
}
