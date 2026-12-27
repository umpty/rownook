/** A value as the core shows it: `null` is `NULL`, a text is all of it, and the others say that there is more to know. */
export type Cell =
  | null
  | string
  | { readonly start: string }
  | { readonly hex: string; readonly more: boolean }
  | { readonly default: true };

export type Shown = {
  readonly text: string;
  readonly look: 'plain' | 'null' | 'empty' | 'bytes' | 'cut';
};

function isObject(value: unknown): value is Readonly<Record<string, unknown>> {
  return typeof value === 'object' && value !== null;
}

function isCell(value: unknown): value is Cell {
  return (
    value === null ||
    typeof value === 'string' ||
    (isObject(value) && (typeof value['start'] === 'string' || typeof value['hex'] === 'string'))
  );
}

/** Rows arrive while somebody scrolls, so they are checked by hand and not by the library. */
export function isRows(value: unknown): value is readonly (readonly Cell[])[] {
  return Array.isArray(value) && value.every((row) => Array.isArray(row) && row.every(isCell));
}

const pictures = 0x2400;
const hidden =
  // biome-ignore lint/suspicious/noControlCharactersInRegex: these are the characters that have to be shown
  /[\u0000-\u001f\u007f\u0085\u200b\u200e\u200f\u2028\u2029\u202a-\u202e\u2066-\u2069\ufeff]/g;

function picture(letter: string): string {
  const code = letter.codePointAt(0) ?? 0;
  if (code === 0x0a) {
    return '\u21b5';
  }
  if (code < 0x20) {
    return String.fromCodePoint(pictures + code);
  }
  return `\u27e8U+${code.toString(16).toUpperCase().padStart(4, '0')}\u27e9`;
}

/** The text on one line, with a sign for everything that cannot be seen or changes the order of what is seen. */
export function visible(text: string): string {
  return text.replace(hidden, picture);
}

function grouped(hex: string): string {
  return hex.toLowerCase();
}

/** A key that many tables keep as sixteen bytes. */
export function uuid(hex: string): string | undefined {
  const parts = /^(.{8})(.{4})(.{4})(.{4})(.{12})$/.exec(hex.toLowerCase());
  return parts?.slice(1).join('-');
}

export function shown(cell: Cell): Shown {
  if (cell === null) {
    return { text: 'NULL', look: 'null' };
  }
  if (cell === '') {
    return { text: 'empty', look: 'empty' };
  }
  if (typeof cell === 'string') {
    return { text: visible(cell), look: 'plain' };
  }
  if ('default' in cell) {
    return { text: 'DEFAULT', look: 'null' };
  }
  if ('start' in cell) {
    return { text: `${visible(cell.start)}\u2026`, look: 'cut' };
  }
  const text = `0x${grouped(cell.hex)}${cell.more ? '\u2026' : ''}`;
  return { text: cell.hex === '' ? 'empty' : text, look: cell.hex === '' ? 'empty' : 'bytes' };
}
