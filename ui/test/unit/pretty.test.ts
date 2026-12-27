import { expect, test } from 'vitest';
import { pretty } from '../../src/pretty.ts';

test('only space changes', () => {
  const text =
    '{"a": [1, 2.50, {"b": "x, {y}: \\"z\\""}], "n": 12345678901234567890, "e": [], "o": {}}';
  const shown = pretty(text) ?? '';
  expect(shown).toContain('"n": 12345678901234567890');
  expect(shown).toContain('2.50');
  expect(shown).toContain('"x, {y}: \\"z\\""');
  expect(shown.replace(/\s/g, '')).toBe(text.replace(/\s/g, ''));
  expect(shown.split('\n').length).toBeGreaterThan(5);
});

test('what is no object or list is left alone', () => {
  for (const text of ['', 'abc', '{', '12', '"a"', '[1,]']) {
    expect(pretty(text)).toBeUndefined();
  }
});
