import { expect, test } from 'vitest';
import { isRows, shown, uuid, visible } from '../../src/cell.ts';

test('every kind of value looks like itself', () => {
  expect(shown(null)).toEqual({ text: 'NULL', look: 'null' });
  expect(shown('NULL')).toEqual({ text: 'NULL', look: 'plain' });
  expect(shown('')).toEqual({ text: 'empty', look: 'empty' });
  expect(shown({ start: 'a' })).toEqual({ text: 'a\u2026', look: 'cut' });
  expect(shown({ hex: 'FF00', more: false })).toEqual({ text: '0xff00', look: 'bytes' });
  expect(shown({ hex: 'FF', more: true })).toEqual({ text: '0xff\u2026', look: 'bytes' });
  expect(shown({ hex: '', more: false }).look).toBe('empty');
  expect(shown({ default: true })).toEqual({ text: 'DEFAULT', look: 'null' });
});

test('what cannot be seen gets a sign', () => {
  expect(visible('a\nb\tc\r\u0000')).toBe('a\u21b5b\u2409c\u240d\u2400');
  expect(visible('\u202eabc\u2066')).toBe('\u27e8U+202E\u27e9abc\u27e8U+2066\u27e9');
  expect(visible('\u007f\ufeff')).toBe('\u27e8U+007F\u27e9\u27e8U+FEFF\u27e9');
  const family = '\u{1f469}\u200d\u{1f4bb} \u00e9';
  expect(visible(family)).toBe(family);
});

test('sixteen bytes can be a UUID', () => {
  expect(uuid('00112233445566778899AABBCCDDEEFF')).toBe('00112233-4455-6677-8899-aabbccddeeff');
  expect(uuid('0011')).toBeUndefined();
});

test('an answer of another form is refused', () => {
  expect(isRows([['a', null, { start: 'b' }, { hex: '00', more: false }]])).toBe(true);
  expect(isRows([[1]])).toBe(false);
  expect(isRows([{ a: 1 }])).toBe(false);
  expect(isRows('a')).toBe(false);
  expect(isRows([[{ other: 1 }]])).toBe(false);
});
