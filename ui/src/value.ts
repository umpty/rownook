import { uuid } from './cell.ts';
import { call } from './core.ts';
import { ask, facts } from './dialog.ts';
import { el } from './dom.ts';
import { check } from './fields.ts';
import { type Input, whole } from './model.ts';
import { pretty } from './pretty.ts';
import { track, typed } from './typing.ts';

type Asked = {
  readonly sheet: number;
  readonly row: number;
  readonly column: number;
  readonly name: string;
  readonly type: string;
  readonly nullable: boolean;
  readonly isLocked: boolean;
  /** A value that was typed before and not saved yet. */
  readonly typed?: Input | undefined;
};

export async function readWhole(sheet: number, row: number, column: number): Promise<Input> {
  const value = await call('value', { sheet, row, column }, whole);
  if (value.text !== null) {
    return { kind: 'text', value: value.text };
  }
  return value.hex === null ? { kind: 'null' } : { kind: 'hex', value: value.hex };
}

/** A value in a window of its own. The answer is another value, or `undefined` when it stays as it is. */
export async function openValue(asked: Asked): Promise<Input | undefined> {
  const now = asked.typed ?? (await readWhole(asked.sheet, asked.row, asked.column));
  const isBytes = now.kind === 'hex';
  const content = now.kind === 'text' || now.kind === 'hex' ? now.value : '';
  const area = el('textarea', {
    class: 'value',
    with: { 'aria-label': asked.name, spellcheck: 'false', readonly: asked.isLocked },
  });
  area.value = content;
  area.addEventListener('input', typed);
  let isNull = now.kind === 'null';
  area.disabled = isNull;
  const nullBox = check('NULL', isNull, (value) => {
    isNull = value;
    area.disabled = value;
    typed();
  });
  const name = isBytes ? uuid(content) : undefined;
  const json = isBytes ? undefined : pretty(content);
  const size = isBytes ? content.length / 2 : new TextEncoder().encode(content).length;
  const release = track(() => !asked.isLocked && !isNull && area.value !== content);
  const answer = await ask({
    title: asked.name,
    isWide: true,
    body: [
      facts([
        ['Type', asked.type],
        ['Size', `${size.toLocaleString('en')} bytes`],
        ...(name ? [['UUID', el('code', {}, name)] as const] : []),
      ]),
      area,
      asked.nullable && !asked.isLocked ? nullBox : undefined,
      json === undefined ? undefined : el('pre', { class: 'json', with: { tabindex: 0 } }, json),
    ],
    action: asked.isLocked ? 'Close' : 'Keep',
    accept: (): Input | undefined => {
      if (isNull) {
        return { kind: 'null' };
      }
      if (!isBytes) {
        return { kind: 'text', value: area.value };
      }
      const digits = area.value.replace(/\s|^0x/g, '');
      const isRight = digits.length % 2 === 0 && /^[0-9a-f]*$/i.test(digits);
      area.setCustomValidity(isRight ? '' : 'Hexadecimal digits in pairs');
      area.reportValidity();
      return isRight ? { kind: 'hex', value: digits } : undefined;
    },
  });
  release();
  // A text area turns every line break into a plain one. What nobody changed is left as it was.
  const before = content.replace(/\r\n?/g, '\n');
  if (
    answer?.kind === 'text' &&
    answer.value !== before &&
    /\r\n/.test(content) &&
    !/[^\r]\n/.test(content)
  ) {
    return { kind: 'text', value: answer.value.replace(/\n/g, '\r\n') };
  }
  const isSame =
    answer?.kind === now.kind &&
    (!('value' in answer) || answer.value === (isBytes ? content : before));
  return asked.isLocked || isSame ? undefined : answer;
}
