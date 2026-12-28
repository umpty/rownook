type Events = {
  readonly [K in keyof HTMLElementEventMap]?: (event: HTMLElementEventMap[K]) => void;
};

type Options = {
  readonly class?: string;
  readonly on?: Events;
  /** `false` leaves an attribute out, `true` writes it without a value. */
  readonly with?: Readonly<Record<string, string | number | boolean | undefined>>;
};

export type Child = Node | string | undefined;

function listen<K extends keyof HTMLElementEventMap>(
  target: HTMLElement,
  events: Events,
  name: K,
): void {
  const listener = events[name];
  if (listener) {
    target.addEventListener(name, listener);
  }
}

function isEvent(target: HTMLElement, name: string): name is keyof HTMLElementEventMap {
  return `on${name}` in target || name.startsWith('composition') || name.startsWith('focus');
}

const reached: readonly string[] = ['button', 'input', 'select', 'summary'];

/** An element made of parts. Text is always text and never read as HTML. */
export function el<K extends keyof HTMLElementTagNameMap>(
  tag: K,
  options: Options = {},
  ...children: readonly Child[]
): HTMLElementTagNameMap[K] {
  const element = document.createElement(tag);
  // Without a number of their own, web views of macOS let the tab key pass over everything but fields for text.
  if (reached.includes(tag)) {
    element.tabIndex = 0;
  }
  if (options.class) {
    element.className = options.class;
  }
  for (const [name, value] of Object.entries(options.with ?? {})) {
    if (value !== undefined && value !== false) {
      element.setAttribute(name, value === true ? '' : String(value));
    }
  }
  for (const name of Object.keys(options.on ?? {})) {
    if (isEvent(element, name)) {
      listen(element, options.on ?? {}, name);
    }
  }
  element.append(...children.filter((child) => child !== undefined));
  return element;
}

const shapes = {
  add: 'M8 3v10M3 8h10',
  close: 'M4 4l8 8M12 4l-8 8',
  copy: 'M6 6h7v7H6zM10 6V3H3v7h3',
  down: 'M4 6l4 4 4-4',
  filter: 'M2.5 4h11M5 8h6M7 12h2',
  key: 'M9.5 9a3 3 0 1 0-2.6-1.5L3 11.5V13h2l.8-.8V11H7l.9-.9',
  lock: 'M4 7.5h8V13H4zM5.500 7.500V5a2.500 2.500 0 0 1 5 0v2.500',
  open: 'M2 4.500V13h12V5.500H7.500l-1.500-2H2z',
  more: 'M2.750 8h.5M7.750 8h.5M12.750 8h.5M2.750 8.250h.5M7.750 8.250h.5M12.750 8.250h.5M2.750 7.750h.5M7.750 7.750h.5M12.750 7.750h.5',
  play: 'M5 3.500v9l7-4.500z',
  reload: 'M13 8a5 5 0 1 1-1.500-3.500M13 2.500v3h-3',
  remove: 'M3.500 8h9',
  search: 'M7 11.500a4.500 4.500 0 1 0 0-9 4.500 4.500 0 0 0 0 9zM10.500 10.500l3 3',
  stop: 'M4 4h8v8H4z',
  table: 'M2.500 3h11v10h-11zM2.500 6.500h11M6.500 6.500V13',
  unlock: 'M4 7.500h8V13H4zM5.500 7.500V5a2.500 2.500 0 0 1 4.800-1',
  view: 'M1.500 8S4 4 8 4s6.500 4 6.500 4-2.500 4-6.500 4-6.500-4-6.500-4zM8 9.500a1.500 1.500 0 1 0 0-3 1.500 1.500 0 0 0 0 3z',
} as const;

export type IconName = keyof typeof shapes;

export function icon(name: IconName): SVGElement {
  const space = 'http://www.w3.org/2000/svg';
  const image = document.createElementNS(space, 'svg');
  image.setAttribute('viewBox', '0 0 16 16');
  image.setAttribute('aria-hidden', 'true');
  image.setAttribute('class', 'icon');
  const path = document.createElementNS(space, 'path');
  path.setAttribute('d', shapes[name]);
  image.append(path);
  return image;
}

type ButtonOptions = {
  readonly icon?: IconName;
  readonly kind?: 'primary' | 'danger' | 'plain';
  readonly keys?: string;
  /** Only the picture is seen. The name is for everybody who does not see it. */
  readonly isBare?: boolean;
};

export function button(
  name: string,
  press: () => void,
  options: ButtonOptions = {},
): HTMLButtonElement {
  const title = options.keys ? `${name} (${options.keys})` : options.isBare ? name : undefined;
  return el(
    'button',
    {
      class: `button ${options.kind ?? ''} ${options.isBare ? 'bare' : ''}`,
      with: { type: 'button', title, 'aria-label': options.isBare ? name : undefined },
      on: { click: press },
    },
    options.icon && icon(options.icon),
    options.isBare ? undefined : name,
  );
}

/** Puts other content in place of what an element holds. */
export function fill(parent: Element, ...children: readonly Child[]): void {
  parent.replaceChildren(...children.filter((child) => child !== undefined));
}

const isMac = navigator.platform.startsWith('Mac');

/** The key that goes with the letter of a shortcut on this system. */
export function command(event: KeyboardEvent | MouseEvent): boolean {
  return isMac ? event.metaKey : event.ctrlKey;
}

export function keys(letter: string, shift = false): string {
  return isMac
    ? `${shift ? '\u21e7' : ''}\u2318${letter}`
    : `Ctrl+${shift ? 'Shift+' : ''}${letter}`;
}

export function pause(milliseconds: number): Promise<void> {
  return new Promise((done) => setTimeout(done, milliseconds));
}
