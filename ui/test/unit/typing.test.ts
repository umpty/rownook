import { expect, test } from 'vitest';
import { hasTyped, onTyping, track } from '../../src/typing.ts';

test('what is being typed counts until it is kept', () => {
  let text = '';
  let told = 0;
  const stop = onTyping(() => {
    told += 1;
  });
  const release = track(() => text !== '');
  expect(hasTyped()).toBe(false);
  text = 'halfway';
  expect(hasTyped()).toBe(true);
  release();
  expect(hasTyped()).toBe(false);
  expect(told).toBe(2);
  stop();
});
