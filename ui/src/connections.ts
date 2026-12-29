import { call, nothing, Trouble, words } from './core.ts';
import { ask, facts, tell } from './dialog.ts';
import { button, el, fill, keys } from './dom.ts';
import { check, choose, field, segments, text } from './fields.ts';
import { type Connection, connected, connection, newConnection, type Opened } from './model.ts';
import { z } from './shape.ts';
import { track } from './typing.ts';

export const environmentNames = {
  none: 'None',
  development: 'Development',
  staging: 'Staging',
  production: 'Production',
} as const;

const environmentChoices = [
  ['none', environmentNames.none],
  ['development', environmentNames.development],
  ['staging', environmentNames.staging],
  ['production', environmentNames.production],
] as const;

/** What a new connection starts with. */
const usual = {
  mysql: { port: 3306, user: 'root' },
  mariadb: { port: 3306, user: 'root' },
  postgres: { port: 5432, user: 'postgres' },
  sqlite: { port: 3306, user: 'root' },
} as const;

/** What a connection is called when nobody gave it a name. */
export function titleOf({ name, engine, file, road, socket, host }: Connection): string {
  const place = road === 'socket' ? socket : host;
  return name.trim() || (engine === 'sqlite' ? (file.split(/[\\/]/).at(-1) ?? file) : place);
}

const saved = z.object({ connection, trouble: z.string().nullable() });

/** Asks for a password that is nowhere to be found. */
function askPassword(name: string, trouble: string): Promise<string | undefined> {
  const input = text('', { type: 'password' });
  return ask({
    title: name,
    body: [el('p', { class: 'trouble' }, trouble), field('Password', input)],
    action: 'Connect',
    accept: () => input.value,
  });
}

function askTrust(name: string, trouble: Trouble): Promise<boolean | undefined> {
  return ask({
    title: 'Trust this certificate?',
    body: [
      facts([
        ['Server', name],
        ['Problem', trouble.message],
        ['SHA-256', el('code', { class: 'fingerprint' }, trouble.fingerprint ?? '')],
      ]),
    ],
    action: 'Trust',
    accept: () => true,
  });
}

/** Signs in, and asks for whatever is still missing. */
async function connect(chosen: Connection, typed?: string): Promise<Opened | undefined> {
  let wanted = chosen;
  let password = typed;
  for (;;) {
    try {
      const input = { connection: wanted, ...(password !== undefined && { password }) };
      const answer = await call('connect', input, connected);
      if ('workspace' in answer) {
        return answer;
      }
      password = await askPassword(titleOf(wanted), answer.trouble);
      if (password === undefined) {
        return undefined;
      }
    } catch (error) {
      if (!(error instanceof Trouble) || error.fingerprint === undefined) {
        throw error;
      }
      if (!(await askTrust(wanted.host, error))) {
        return undefined;
      }
      wanted = { ...wanted, pinned: error.fingerprint };
      if (wanted.id !== '') {
        await call('save-connection', { connection: wanted }, saved);
      }
    }
  }
}

/** The first screen: what was saved on the left, one of them on the right. */
export class Connections {
  readonly element: HTMLElement;
  readonly #list = el('ul', { class: 'side-list' });
  readonly #form = el('form', { class: 'connection' });
  readonly #opened: (opened: Opened) => void;
  readonly #openFile: () => void;
  #all: readonly Connection[] = [];
  #now: Connection = newConnection;
  #password: string | undefined;
  #isBusy = false;

  constructor(opened: (opened: Opened) => void, openFile: () => void) {
    this.#opened = opened;
    this.#openFile = openFile;
    track(() => this.element.isConnected && this.#isDirty);
    this.element = el(
      'main',
      { class: 'split' },
      el(
        'nav',
        { class: 'side', with: { 'aria-label': 'Connections' } },
        el(
          'div',
          { class: 'side-head' },
          el('h1', {}, 'Connections'),
          button('Open .sql file', () => this.#openFile(), {
            icon: 'open',
            kind: 'plain',
            isBare: true,
            keys: keys('O'),
          }),
          button('New connection', () => this.#choose(newConnection), {
            icon: 'add',
            kind: 'plain',
            isBare: true,
          }),
        ),
        this.#list,
      ),
      el('section', { class: 'stage', with: { 'aria-label': 'Connection' } }, this.#form),
    );
    this.#form.addEventListener('submit', (event) => {
      event.preventDefault();
      void this.#connect();
    });
  }

  async load(): Promise<void> {
    this.#all = await call('connections', {}, z.array(connection));
    this.#choose(this.#all.find(({ id }) => id === this.#now.id) ?? this.#all[0] ?? newConnection);
    this.focus();
  }

  /** The return key then connects. */
  focus(): void {
    const first = this.#form.querySelector('input:not([type="radio"])');
    if (first instanceof HTMLElement) {
      first.focus();
    }
  }

  startNew(): void {
    this.#choose(newConnection);
  }

  #choose(chosen: Connection): void {
    this.#now = chosen;
    this.#password = undefined;
    this.#drawList();
    this.#drawForm();
  }

  /** What is on the form differs from what was kept, or a password was typed. */
  get #isDirty(): boolean {
    const kept = this.#all.find((one) => one.id !== '' && one.id === this.#now.id) ?? newConnection;
    const sorted = (value: unknown): string =>
      JSON.stringify(value, (_, inner: unknown) =>
        inner !== null && typeof inner === 'object' && !Array.isArray(inner)
          ? Object.fromEntries(
              Object.entries(inner).sort(([one], [other]) => one.localeCompare(other)),
            )
          : inner,
      );
    return sorted(kept) !== sorted(this.#now) || (this.#password ?? '') !== '';
  }

  #change(change: Partial<Connection>, redraw = false): void {
    this.#now = { ...this.#now, ...change };
    if (redraw) {
      this.#drawForm();
    }
  }

  /** What nobody typed follows the engine. */
  #changeEngine(engine: Connection['engine']): void {
    const { port, user } = this.#now;
    const before = usual[this.#now.engine];
    this.#change(
      {
        engine,
        port: port === before.port ? usual[engine].port : port,
        user: user === before.user ? usual[engine].user : user,
      },
      true,
    );
  }

  #drawList(): void {
    fill(
      this.#list,
      ...this.#all.map((one) =>
        el(
          'li',
          {},
          el(
            'button',
            {
              class: 'side-item',
              with: {
                type: 'button',
                'aria-current': one.id === this.#now.id ? 'true' : undefined,
              },
              on: { click: () => this.#choose(one), dblclick: () => void this.#connect() },
            },
            el('span', { class: 'side-name' }, titleOf(one)),
            one.environment === 'none'
              ? undefined
              : el(
                  'span',
                  { class: 'tag', with: { 'data-environment': one.environment } },
                  environmentNames[one.environment],
                ),
          ),
        ),
      ),
    );
    this.#list.hidden = this.#all.length === 0;
  }

  #port(value: string, usual: number | null): number | null {
    const port = Number(value);
    return Number.isInteger(port) && port > 0 && port < 65_536 ? port : usual;
  }

  #server(): readonly HTMLElement[] {
    const now = this.#now;
    if (now.road === 'socket') {
      return [field('Socket', text(now.socket, { change: (socket) => this.#change({ socket }) }))];
    }
    return [
      el(
        'div',
        { class: 'pair' },
        field('Host', text(now.host, { change: (host) => this.#change({ host }) })),
        field(
          'Port',
          text(String(now.port), {
            type: 'number',
            change: (port) => {
              const known = usual[now.engine].port;
              this.#change({ port: this.#port(port, known) ?? known });
            },
          }),
        ),
      ),
    ];
  }

  #ssh(): readonly HTMLElement[] {
    const now = this.#now;
    if (now.road !== 'ssh') {
      return [];
    }
    return [
      el(
        'div',
        { class: 'pair' },
        field(
          'SSH host',
          text(now.ssh_host, { change: (host) => this.#change({ ssh_host: host }) }),
        ),
        field(
          'Port',
          text(now.ssh_port === null ? '' : String(now.ssh_port), {
            type: 'number',
            change: (port) => this.#change({ ssh_port: this.#port(port, null) }),
          }),
        ),
      ),
      field('SSH user', text(now.ssh_user, { change: (user) => this.#change({ ssh_user: user }) })),
      field(
        'SSH key',
        this.#path(now.ssh_key, (key) => this.#change({ ssh_key: key })),
      ),
    ];
  }

  #file(): readonly HTMLElement[] {
    const now = this.#now;
    return [
      field(
        'File',
        this.#path(now.file, (file) => this.#change({ file })),
      ),
      check('Read only', now.read_only, (only) => this.#change({ read_only: only })),
    ];
  }

  /** A path that can be typed or chosen. */
  #path(value: string, change: (path: string) => void): HTMLElement {
    const input = text(value, { change });
    const choose = async (): Promise<void> => {
      const path = await call('choose-file', {}, z.string().nullable());
      if (path !== null) {
        input.value = path;
        change(path);
      }
    };
    return el(
      'div',
      { class: 'row' },
      input,
      button('Choose', () => void choose()),
    );
  }

  #network(isKnown: boolean): readonly HTMLElement[] {
    const now = this.#now;
    return [
      field(
        'Via',
        segments(
          'Via',
          now.road,
          [
            ['direct', 'Address'],
            ['socket', 'Socket'],
            ['ssh', 'SSH'],
          ],
          (road) => this.#change({ road }, true),
        ),
      ),
      ...this.#ssh(),
      ...this.#server(),
      field('User', text(now.user, { change: (user) => this.#change({ user }) })),
      field(
        'Password',
        text('', {
          type: 'password',
          placeholder: isKnown ? 'Unchanged' : '',
          change: (password) => {
            this.#password = password;
          },
        }),
      ),
      field('Database', text(now.database, { change: (database) => this.#change({ database }) })),
      el(
        'details',
        { with: { open: now.encryption === 'off' || now.authority !== '' || now.read_only } },
        el('summary', {}, 'More'),
        field(
          'Encryption',
          choose(
            now.encryption,
            [
              ['automatic', 'Required'],
              ['off', 'Off'],
            ],
            (encryption) => this.#change({ encryption }),
          ),
        ),
        field(
          'CA file',
          this.#path(now.authority, (authority) => this.#change({ authority })),
        ),
        now.pinned
          ? field(
              'Certificate',
              el(
                'div',
                { class: 'row' },
                el('code', { class: 'fingerprint' }, now.pinned.slice(0, 23)),
                button('Forget', () => this.#change({ pinned: null }, true)),
              ),
            )
          : undefined,
        field(
          'Time zone',
          choose(
            now.time_zone,
            [
              ['', 'Server'],
              ['+00:00', 'UTC'],
            ],
            (zone) => this.#change({ time_zone: zone }),
          ),
        ),
        check('Read only', now.read_only, (only) => this.#change({ read_only: only })),
      ),
    ];
  }

  #drawForm(): void {
    const now = this.#now;
    const isKnown = now.id !== '';
    const isFile = now.engine === 'sqlite';
    fill(
      this.#form,
      el('h2', {}, isKnown ? titleOf(now) : 'New connection'),
      field(
        'Engine',
        segments(
          'Engine',
          now.engine === 'mariadb' ? 'mysql' : now.engine,
          [
            ['mysql', 'MySQL, MariaDB'],
            ['postgres', 'PostgreSQL'],
            ['sqlite', 'SQLite'],
          ],
          (engine) => this.#changeEngine(engine),
        ),
      ),
      field('Name', text(now.name, { change: (name) => this.#change({ name }) })),
      field(
        'Environment',
        segments('Environment', now.environment, environmentChoices, (environment) =>
          this.#change({ environment }),
        ),
      ),
      ...(isFile ? this.#file() : this.#network(isKnown)),
      el(
        'div',
        { class: 'actions' },
        isKnown ? button('Delete', () => void this.#delete(), { kind: 'plain' }) : undefined,
        el('span', { class: 'gap' }),
        button('Save', () => void this.#save()),
        el(
          'button',
          { class: 'button primary', with: { type: 'submit', 'aria-busy': this.#isBusy } },
          this.#isBusy ? 'Connecting' : 'Connect',
        ),
      ),
    );
  }

  async #save(): Promise<boolean> {
    const isNew = this.#now.id === '';
    const wanted = { ...this.#now, name: titleOf(this.#now) };
    try {
      const input = {
        connection: wanted,
        ...((this.#password !== undefined || isNew) && { password: this.#password ?? '' }),
      };
      const answer = await call('save-connection', input, saved);
      this.#now = answer.connection;
      this.#all = await call('connections', {}, z.array(connection));
      this.#drawList();
      this.#drawForm();
      if (answer.trouble !== null && this.#password) {
        await tell('The password was not saved', el('p', {}, answer.trouble));
      } else {
        this.#password = undefined;
      }
      return true;
    } catch (error) {
      await tell('Not saved', el('p', {}, words(error)));
      return false;
    }
  }

  async #delete(): Promise<void> {
    const { id } = this.#now;
    const name = titleOf(this.#now);
    const isSure = await ask({
      title: `Delete ${name}?`,
      body: [],
      action: 'Delete',
      kind: 'danger',
      accept: () => true,
    });
    if (isSure) {
      await call('delete-connection', { id }, z.unknown());
      this.#now = newConnection;
      await this.load();
    }
  }

  async #connect(): Promise<void> {
    if (this.#isBusy) {
      return;
    }
    this.#isBusy = true;
    this.#drawForm();
    let opened: Opened | undefined;
    let trouble: string | undefined;
    try {
      opened = await connect(this.#now, this.#password);
    } catch (error) {
      trouble = words(error);
    }
    this.#isBusy = false;
    this.#drawForm();
    if (opened) {
      this.#opened(opened);
    } else if (trouble !== undefined) {
      await tell('Not connected', el('p', {}, trouble));
    }
  }
}

export async function disconnect(workspace: number): Promise<void> {
  await call('disconnect', { workspace }, nothing);
}
