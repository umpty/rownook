import { expect, test } from 'vitest';
import { Journal, preview } from '../../src/edits.ts';

const text = (value: string) => ({ kind: 'text', value }) as const;

test('changes of one row are one change', () => {
  const journal = new Journal();
  journal.set(4, 'a', text('1'));
  journal.set(4, 'b', { kind: 'null' });
  expect(journal.count).toBe(1);
  expect(journal.changes()).toEqual([
    { action: 'update', row: 4, values: { a: text('1'), b: { kind: 'null' } } },
  ]);
  journal.set(4, 'a', undefined);
  journal.set(4, 'b', undefined);
  expect(journal.count).toBe(0);
});

test('every step can be taken back and done again', () => {
  const journal = new Journal();
  const states: string[] = [];
  const steps = [
    () => journal.set(1, 'a', text('x')),
    () => journal.add({ a: text('new') }),
    () => journal.setNew(1, 'b', { kind: 'default' }),
    () => journal.toggleDeletes([1, 2], []),
    () => journal.toggleDeletes([1, 2], []),
    () => journal.toggleDeletes([], [1]),
  ];
  for (const step of steps) {
    states.push(JSON.stringify(journal.changes()));
    step();
  }
  const last = JSON.stringify(journal.changes());
  expect(journal.canRedo).toBe(false);
  for (const state of states.toReversed()) {
    expect(journal.canUndo).toBe(true);
    journal.undo();
    expect(JSON.stringify(journal.changes())).toBe(state);
  }
  journal.undo();
  expect(journal.canUndo).toBe(false);
  for (const _ of steps) {
    journal.redo();
  }
  journal.redo();
  expect(JSON.stringify(journal.changes())).toBe(last);
});

test('a row that goes is not changed as well', () => {
  const journal = new Journal();
  journal.set(1, 'a', text('x'));
  journal.toggleDeletes([1], []);
  expect(journal.changes()).toEqual([{ action: 'delete', row: 1 }]);
  journal.clear();
  expect(journal.canUndo).toBe(false);
});

test('a typed value is shown as what it will be', () => {
  expect(preview({ kind: 'null' })).toBeNull();
  expect(preview({ kind: 'default' })).toEqual({ default: true });
  expect(preview(text('NULL'))).toBe('NULL');
  expect(preview({ kind: 'hex', value: '00'.repeat(40) })).toEqual({
    hex: '00'.repeat(32),
    more: true,
  });
});
