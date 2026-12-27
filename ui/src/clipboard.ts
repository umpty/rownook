import { call, nothing } from './core.ts';
import { z } from './shape.ts';

export type Format = 'plain' | 'tsv' | 'csv' | 'insert' | 'json';

type Part = {
  readonly sheet: number;
  readonly from: number;
  readonly to: number;
  readonly column?: number;
  readonly format: Format;
};

/** Puts whole values on the clipboard, also those of which only the start is shown. */
export async function copyRows(part: Part): Promise<void> {
  await copy(await call('text', part, z.string()));
}

export async function copy(text: string): Promise<void> {
  await call('copy', { text }, nothing);
}
