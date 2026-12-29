import { el } from './dom.ts';
import { typed } from './typing.ts';

let next = 0;

/** A label with its control, tied together. A group of controls has a name of its own. */
export function field(name: string, control: HTMLElement): HTMLElement {
  const target = control.matches('input, select, textarea')
    ? control
    : control.querySelector('input:not([type="radio"])');
  if (!target) {
    return el('div', { class: 'field' }, el('span', { class: 'field-name' }, name), control);
  }
  next += 1;
  target.id = `field-${next}`;
  const label = el('label', { class: 'field-name', with: { for: target.id } }, name);
  return el('div', { class: 'field' }, label, control);
}

type TextOptions = {
  readonly type?: 'text' | 'password' | 'number' | 'search';
  readonly placeholder?: string;
  readonly label?: string;
  readonly change?: (value: string) => void;
};

export function text(value: string, options: TextOptions = {}): HTMLInputElement {
  const input = el('input', {
    with: {
      type: options.type ?? 'text',
      placeholder: options.placeholder,
      'aria-label': options.label,
      autocomplete: 'off',
      autocapitalize: 'off',
      autocorrect: 'off',
      spellcheck: 'false',
    },
    on: {
      input: () => {
        options.change?.(input.value);
        typed();
      },
    },
  });
  input.value = value;
  return input;
}

export function choose<T extends string>(
  value: T,
  choices: readonly (readonly [T, string])[],
  change: (value: T) => void,
  label?: string,
): HTMLSelectElement {
  const select = el(
    'select',
    {
      with: { 'aria-label': label },
      on: {
        change: () => {
          const chosen = choices[select.selectedIndex];
          if (chosen) {
            change(chosen[0]);
          }
        },
      },
    },
    ...choices.map(([key, name]) => el('option', { with: { value: key } }, name)),
  );
  select.selectedIndex = Math.max(
    0,
    choices.findIndex(([key]) => key === value),
  );
  return select;
}

/** A few choices side by side, of which one holds. */
export function segments<T extends string>(
  label: string,
  value: T,
  choices: readonly (readonly [T, string])[],
  change: (value: T) => void,
): HTMLElement {
  next += 1;
  const name = `choice-${next}`;
  return el(
    'fieldset',
    { class: 'segments' },
    el('legend', { class: 'unseen' }, label),
    ...choices.map(([key, title]) =>
      el(
        'label',
        {},
        el('input', {
          class: 'unseen',
          with: { type: 'radio', name, value: key, checked: key === value },
          on: { change: () => change(key) },
        }),
        el('span', {}, title),
      ),
    ),
  );
}

export function check(name: string, value: boolean, change: (value: boolean) => void): HTMLElement {
  const input = el('input', {
    with: { type: 'checkbox', checked: value },
    on: { change: () => change(input.checked) },
  });
  return el('label', { class: 'check' }, input, el('span', {}, name));
}
