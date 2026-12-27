import { beforeAll, describe, expect, test } from 'vitest';
import { cdp } from 'vitest/browser';
import '../../src/tokens.css';

const text = 4.5;
const shape = 3;

const pairs: readonly [string, string, number][] = [
  ...['background', 'surface', 'surface-raised', 'stripe', 'selected', 'selected-row'].map(
    (ground): [string, string, number] => ['text', ground, text],
  ),
  ['text', 'warning-surface', text],
  ['text', 'success-surface', text],
  ['text', 'danger-surface', text],
  ['text-muted', 'background', text],
  ['text-muted', 'surface', text],
  ['text-muted', 'surface-raised', text],
  ['text-muted', 'stripe', text],
  ['text-muted', 'selected', text],
  ['text-muted', 'selected-row', text],
  ['text-on-accent', 'accent', text],
  ['text-on-accent', 'accent-hover', text],
  ['accent', 'background', text],
  ['danger', 'background', text],
  ['danger', 'surface', text],
  ['danger', 'danger-surface', text],
  ['danger', 'selected', text],
  ['warning', 'warning-surface', text],
  ['text-on-environment', 'production', text],
  ['text-on-environment', 'staging', text],
  ['text-on-environment', 'development', text],
  ['code-keyword', 'background', text],
  ['code-text', 'background', text],
  ['code-number', 'background', text],
  ['code-comment', 'background', text],
  ['border-control', 'background', shape],
  ['border-control', 'surface', shape],
  ['focus', 'background', shape],
  ['focus', 'surface', shape],
  ['focus', 'surface-raised', shape],
];

function luminance(role: string): number {
  const sample = document.createElement('span');
  sample.style.color = `var(--${role})`;
  document.body.append(sample);
  const { color } = getComputedStyle(sample);
  sample.remove();
  const [red = 0, green = 0, blue = 0] = (color.match(/[\d.]+/g) ?? []).map((channel) => {
    const share = Number(channel) / 255;
    return share <= 0.04045 ? share / 12.92 : ((share + 0.055) / 1.055) ** 2.4;
  });
  return 0.2126 * red + 0.7152 * green + 0.0722 * blue;
}

function contrast(one: string, other: string): number {
  const [low = 0, high = 0] = [luminance(one), luminance(other)].sort((a, b) => a - b);
  return (high + 0.05) / (low + 0.05);
}

describe.each(['light', 'dark'])('%s', (scheme) => {
  beforeAll(async () => {
    const features = [{ name: 'prefers-color-scheme', value: scheme }];
    await cdp().send('Emulation.setEmulatedMedia', { features });
    expect(matchMedia(`(prefers-color-scheme: ${scheme})`).matches).toBe(true);
  });

  test.each(pairs)('%s on %s has a contrast of at least %d', (one, other, least) => {
    expect(contrast(one, other)).toBeGreaterThanOrEqual(least);
  });
});
