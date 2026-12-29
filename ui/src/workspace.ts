import { disconnect, environmentNames, titleOf } from './connections.ts';
import { call, nothing, words } from './core.ts';
import { ask, type Choice, menu, tell } from './dialog.ts';
import { button, command, el, fill, icon, keys } from './dom.ts';
import { dropTable, isUnsaved, saveDump, showNotes } from './dump.ts';
import { exportTables } from './export.ts';
import { choose, segments, text } from './fields.ts';
import { importFile } from './import.ts';
import { entries, type Filter, type Opened, type TableEntry, table } from './model.ts';
import { QueryView } from './query.ts';
import { RowsView } from './rows.ts';
import { z } from './shape.ts';
import { StructureView } from './structure.ts';
import { hasTyped, onTyping } from './typing.ts';
import type { Place } from './work.ts';

const engines = {
  mysql: 'MySQL',
  mariadb: 'MariaDB',
  postgres: 'PostgreSQL',
  sqlite: 'SQLite',
} as const;

type Tab = {
  readonly key: string;
  readonly name: string;
  readonly element: HTMLElement;
  readonly rows?: RowsView;
  readonly query?: QueryView;
  /** How to bring the tab back after it was closed. */
  readonly reopen?: () => void;
  readonly focus: () => void;
  readonly close: () => Promise<void>;
};

/** How the road to the server is protected, in words. */
function protectionText({ protection, tunnel, local }: Opened['server']): string {
  const { state, version } = protection;
  const road = tunnel ? 'SSH' : local ? 'Local' : undefined;
  const secure = {
    verified: `${version}, verified`,
    pinned: `${version}, trusted by hand`,
    unverified: road ? version : `${version}, not verified`,
    local: undefined,
    none: road ? undefined : 'Not encrypted',
  }[state];
  return [road, secure].filter(Boolean).join(', ');
}

function loses(tab: Tab): boolean {
  return tab.rows?.hasChanges === true || tab.query?.hasTransaction === true;
}

function loss(tab: Tab): string {
  return `${tab.name}: ${tab.rows ? 'changed rows' : 'open transaction'}`;
}

function size(rows: number): string {
  const steps: readonly (readonly [number, string])[] = [
    [1e9, 'B'],
    [1e6, 'M'],
    [1e3, 'k'],
  ];
  const step = steps.find(([least]) => rows >= least);
  return step ? `${(rows / step[0]).toFixed(rows / step[0] < 10 ? 1 : 0)}${step[1]}` : String(rows);
}

/** One database: its tables on the side, and what is open in tabs. */
export class Workspace {
  readonly element: HTMLElement;
  readonly #opened: Opened;
  readonly #left: () => void;
  readonly #list = el('ul', { class: 'side-list', with: { 'aria-label': 'Tables' } });
  readonly #tabs = el('ul', { class: 'tabs', with: { 'aria-label': 'Open' } });
  readonly #stage = el('div', { class: 'stage-body' });
  readonly #find: HTMLInputElement;
  readonly #more: HTMLButtonElement;
  #schema: string;
  #tables: readonly TableEntry[] = [];
  #names: Readonly<Record<string, readonly string[]>> = {};
  #open: Tab[] = [];
  #now: Tab | undefined;
  #next = 1;
  #saving = 0;
  #isUnsaved = false;
  #isClosing = false;
  /** The texts of query tabs that were closed, the last one on top. */
  readonly #closed: (() => void)[] = [];
  /** Something was typed that is not written yet. */
  #isTyped = false;
  /** Changes of a file that are not in any file yet. */
  #isAhead = false;
  readonly #ahead = el('span', { with: { role: 'status' } });

  constructor(opened: Opened, left: () => void) {
    this.#opened = opened;
    this.#left = left;
    onTyping(() => this.#tell());
    const { connection, server, schemas, schema } = opened;
    const system = ['information_schema', 'pg_catalog', 'mysql', 'performance_schema', 'sys'];
    this.#schema = schema ?? schemas.find((name) => !system.includes(name)) ?? schemas[0] ?? '';
    this.#find = text('', {
      type: 'search',
      label: 'Filter tables',
      placeholder: 'Filter',
      change: () => this.#drawList(),
    });
    this.#find.addEventListener('keydown', (event) => {
      if (event.key === 'Enter' || event.key === 'ArrowDown') {
        event.preventDefault();
        const first = this.#list.querySelector('button');
        if (event.key === 'Enter') {
          first?.click();
        } else {
          first?.focus();
        }
      } else if (event.key === 'Escape') {
        this.#find.value = '';
        this.#drawList();
      }
    });
    const kind = server.engine === 'postgres' ? 'Schema' : 'Database';
    this.#more = button(`${kind} actions`, () => this.#menu(this.#more), {
      icon: 'more',
      kind: 'plain',
      isBare: true,
    });
    this.element = el(
      'main',
      {
        class: 'workspace',
        with: { 'data-environment': connection.environment },
        on: { keydown: (event) => this.#key(event) },
      },
      this.#band(),
      this.#side(kind),
      el(
        'div',
        { class: 'stage' },
        el(
          'div',
          { class: 'tab-bar' },
          this.#tabs,
          button('New query', () => this.openQuery(), {
            icon: 'add',
            kind: 'plain',
            isBare: true,
            keys: keys('T'),
          }),
        ),
        this.#stage,
      ),
    );
  }

  /** Where this is, and how it is protected. */
  #band(): HTMLElement {
    const { connection, server, zone } = this.#opened;
    const isSafe =
      server.tunnel || server.local || !['none', 'unverified'].includes(server.protection.state);
    return el(
      'header',
      { class: 'band' },
      el('h1', {}, titleOf(connection)),
      this.#isDump ? this.#ahead : undefined,
      connection.environment === 'none'
        ? undefined
        : el('span', {}, environmentNames[connection.environment]),
      connection.read_only ? el('span', {}, 'Read only') : undefined,
      el('span', { class: 'gap' }),
      ...(this.#isDump
        ? this.#fileParts()
        : [el('span', {}, `${engines[server.engine]} ${server.version}`)]),
      zone ? el('span', { with: { title: 'Time zone' } }, zone) : undefined,
      this.#isDump
        ? undefined
        : el(
            'span',
            { class: 'protection', with: { 'data-safe': String(isSafe) } },
            icon(isSafe ? 'lock' : 'unlock'),
            protectionText(server),
          ),
      button(this.#isDump ? 'Close' : 'Disconnect', () => void this.#leave(), { kind: 'plain' }),
    );
  }

  async #save(): Promise<void> {
    const { connection, workspace } = this.#opened;
    await saveDump(workspace, titleOf(connection), this.#open.filter(loses).map(loss));
    await this.#look();
  }

  /** What a file has in place of a server. */
  #fileParts(): readonly HTMLElement[] {
    const { connection, remarks } = this.#opened;
    const notes = remarks ?? [];
    const name = titleOf(connection);
    const save = (): void => void this.#save().catch(this.#failed);
    return [
      el('span', {}, `${engines[connection.engine]} file, SQLite copy`),
      ...(notes.length > 0
        ? [
            button(`Notes ${notes.length}`, () => void showNotes(name, notes), {
              kind: 'plain',
            }),
          ]
        : []),
      button('Save as', save, { kind: 'plain', keys: keys('S') }),
    ];
  }

  get #isDump(): boolean {
    return this.#opened.remarks !== null;
  }

  /** Finds out whether the file is behind what is shown. */
  async #look(): Promise<void> {
    if (this.#isDump) {
      this.#isAhead = await isUnsaved(this.#opened.workspace);
      this.#ahead.textContent = this.#isAhead ? 'Not saved' : '';
    }
    this.#tell();
  }

  #side(kind: string): HTMLElement {
    const { schemas } = this.#opened;
    return el(
      'nav',
      { class: 'side', with: { 'aria-label': 'Tables' } },
      el(
        'div',
        { class: 'side-tools' },
        el(
          'div',
          { class: 'side-schema' },
          choose(
            this.#schema,
            schemas.map((name) => [name, name] as const),
            (name) => {
              this.#schema = name;
              void this.load();
            },
            kind,
          ),
          this.#more,
        ),
        this.#find,
      ),
      this.#list,
    );
  }

  get title(): string {
    const { connection } = this.#opened;
    return `${titleOf(connection)}, ${this.#schema}`;
  }

  async start(): Promise<void> {
    await this.load();
    const drafts = this.#isDump
      ? []
      : await call('drafts', { id: this.#draftId }, z.array(z.string())).catch(() => []);
    // Somebody quick has opened something by now, and that stays in front.
    const chosen = this.#now;
    for (const draft of drafts.filter((one) => one.trim() !== '')) {
      this.openQuery(draft);
    }
    if (chosen) {
      this.#show(chosen);
      return;
    }
    if (this.#open.length === 0) {
      this.openQuery();
    }
    this.#find.focus();
  }

  get #draftId(): string {
    return this.#opened.connection.id || 'unsaved';
  }

  async load(): Promise<void> {
    const { workspace } = this.#opened;
    try {
      this.#tables = await call('tables', { workspace, schema: this.#schema }, entries);
      this.#drawList();
      const names = await call(
        'names',
        { workspace, schema: this.#schema },
        z.array(z.tuple([z.string(), z.array(z.string())])),
      );
      this.#names = Object.fromEntries(names);
      for (const tab of this.#open) {
        tab.query?.know(this.#names);
      }
    } catch (error) {
      fill(this.#list, el('li', { class: 'trouble' }, words(error)));
    }
  }

  #drawList(): void {
    const wanted = this.#find.value.trim().toLowerCase();
    const parts = wanted.split(/\s+/);
    const fits = this.#tables.filter(({ name }) =>
      parts.every((part) => name.toLowerCase().includes(part)),
    );
    const now = this.#now?.key;
    fill(
      this.#list,
      ...fits.map((entry) =>
        el(
          'li',
          {},
          el(
            'button',
            {
              class: 'side-item',
              with: {
                type: 'button',
                title: entry.name,
                'aria-current': now === `${this.#schema}.${entry.name}` ? 'true' : undefined,
              },
              on: {
                click: () => this.openTable(this.#schema, entry.name),
                keydown: (event) => this.#walk(event),
                contextmenu: (event) => {
                  event.preventDefault();
                  this.#tableMenu(entry, event);
                },
              },
            },
            icon(entry.kind === 'view' ? 'view' : 'table'),
            el('span', { class: 'side-name' }, entry.name),
            entry.rows === null
              ? undefined
              : el(
                  'span',
                  { class: 'side-size', with: { title: 'Rows, about' } },
                  size(entry.rows),
                ),
          ),
        ),
      ),
      fits.length === 0
        ? el('li', { class: 'muted' }, wanted === '' ? 'No tables' : 'No match')
        : undefined,
    );
  }

  get #place(): Place {
    const { workspace, connection, server } = this.#opened;
    return {
      workspace,
      schema: this.#schema,
      connection,
      hasRoutines: server.engine !== 'sqlite',
    };
  }

  #menu(under: HTMLElement): void {
    const { left, bottom } = under.getBoundingClientRect();
    menu({ x: left, y: bottom }, [
      ...(this.#isDump
        ? []
        : [
            {
              name: 'Export',
              isOff: this.#tables.length === 0,
              choose: () => void exportTables(this.#place, this.#tables).catch(this.#failed),
            },
            this.#importChoice(),
          ]),
      { name: 'Reload', choose: () => void this.load() },
    ]);
  }

  #tableMenu(entry: TableEntry, { clientX, clientY }: MouseEvent): void {
    const { name } = entry;
    menu({ x: clientX, y: clientY }, [
      { name: 'Open', choose: () => this.openTable(this.#schema, name) },
      ...(this.#isDump
        ? []
        : [
            {
              name: 'Export',
              choose: () => void exportTables(this.#place, [entry], name).catch(this.#failed),
            },
          ]),
      ...(entry.kind === 'view' ? [] : [this.#importChoice(name)]),
      ...(this.#isDump
        ? [{ name: 'Drop', choose: () => void this.#drop(name).catch(this.#failed) }]
        : []),
    ]);
  }

  async #drop(name: string): Promise<void> {
    if (await dropTable(this.#opened.workspace, this.#schema, name)) {
      const open = this.#open.filter((tab) => tab.key.startsWith(`${this.#schema}.${name}`));
      for (const tab of open) {
        await this.#remove(tab);
      }
      await this.load();
      await this.#look();
    }
  }

  #importChoice(name?: string): Choice {
    return {
      name: name === undefined ? 'Import' : 'Import CSV',
      isOff: this.#opened.connection.read_only,
      choose: () => {
        importFile(this.#place, this.#tables, name)
          .then(async (isDone) => {
            if (isDone) {
              await this.load();
              await this.#look();
            }
          })
          .catch(this.#failed);
      },
    };
  }

  readonly #failed = (error: unknown): void => {
    void tell('Not done', el('p', {}, words(error)));
  };

  #walk(event: KeyboardEvent): void {
    if (event.key !== 'ArrowDown' && event.key !== 'ArrowUp') {
      return;
    }
    event.preventDefault();
    const items = [...this.#list.querySelectorAll('button')];
    const at = items.findIndex((item) => item.matches(':focus'));
    const next = at + (event.key === 'ArrowDown' ? 1 : -1);
    (next < 0 ? this.#find : items[next])?.focus();
  }

  openTable(schema: string, name: string, filters: readonly Filter[] = []): void {
    const key =
      filters.length === 0 ? `${schema}.${name}` : `${schema}.${name} ${JSON.stringify(filters)}`;
    const known = this.#open.find((tab) => tab.key === key);
    if (known) {
      this.#show(known);
      return;
    }
    const { workspace, connection } = this.#opened;
    const rows = new RowsView(
      {
        workspace,
        schema,
        table: name,
        environment: connection.environment,
        isCopy: this.#isDump,
        touched: () => this.#tellUnsaved(),
        follow: (other, target, wanted) => this.openTable(other, target, wanted),
      },
      filters,
    );
    const structure = new StructureView((other, target) => this.openTable(other, target));
    structure.element.hidden = true;
    const load = async (): Promise<void> => {
      try {
        structure.show(await call('structure', { workspace, schema, table: name }, table));
      } catch (error) {
        structure.fail(words(error));
      }
    };
    const element = el(
      'div',
      { class: 'table-tab' },
      el(
        'div',
        { class: 'toolbar' },
        segments(
          'View',
          'rows',
          [
            ['rows', 'Rows'],
            ['structure', 'Structure'],
          ],
          (which) => {
            rows.element.hidden = which !== 'rows';
            structure.element.hidden = which === 'rows';
            if (which === 'structure') {
              void load();
            }
          },
        ),
      ),
      rows.element,
      structure.element,
    );
    this.#add({
      key,
      name,
      element,
      rows,
      reopen: () => this.openTable(schema, name, filters),
      focus: () => rows.grid.focus(),
      close: () => rows.close(),
    });
    void rows.open();
  }

  openQuery(content = ''): void {
    const { workspace, connection, server } = this.#opened;
    const query = new QueryView(
      {
        workspace,
        schema: this.#schema,
        engine: server.engine,
        environment: connection.environment,
        changed: (hasRun) => {
          this.#keepDrafts();
          if (hasRun) {
            this.#tellUnsaved();
          } else {
            this.#tell();
          }
          // A statement can add a table to a file or drop one.
          if (hasRun && this.#isDump) {
            void this.load();
          }
        },
      },
      content,
    );
    query.know(this.#names);
    this.#add({
      key: `query ${this.#next}`,
      name: `Query ${this.#next}`,
      element: query.element,
      query,
      focus: () => query.editor.focus(),
      close: () => query.close(),
    });
    this.#next += 1;
  }

  /** Writes the texts away a moment after the last key, so that a crash loses at most that moment. */
  #keepDrafts(): void {
    clearTimeout(this.#saving);
    this.#isTyped = !this.#isDump;
    this.#tell();
    this.#saving = window.setTimeout(() => void this.#writeDrafts(), 1000);
  }

  async #writeDrafts(): Promise<void> {
    clearTimeout(this.#saving);
    // Nothing of a file stays behind.
    if (this.#isDump) {
      return;
    }
    const texts = this.#open.flatMap((tab) => tab.query?.editor.text ?? []);
    await call('drafts', { id: this.#draftId, texts }, nothing).catch(() => undefined);
    this.#isTyped = false;
    this.#tell();
  }

  #add(tab: Tab): void {
    this.#open = [...this.#open, tab];
    this.#stage.append(tab.element);
    this.#show(tab);
  }

  #show(tab: Tab): void {
    this.#now = tab;
    for (const one of this.#open) {
      one.element.hidden = one !== tab;
    }
    this.#drawTabs();
    this.#drawList();
    tab.focus();
  }

  #drawTabs(): void {
    fill(
      this.#tabs,
      ...this.#open.map((tab) =>
        el(
          'li',
          { class: 'tab', with: { 'data-active': String(tab === this.#now) } },
          el(
            'button',
            {
              class: 'tab-name',
              with: {
                type: 'button',
                'aria-current': tab === this.#now ? 'page' : undefined,
                title: tab.key,
              },
              on: {
                click: () => this.#show(tab),
                auxclick: (event) => {
                  if (event.button === 1) {
                    void this.#close(tab);
                  }
                },
              },
            },
            tab.name,
          ),
          button(`Close ${tab.name}`, () => void this.#close(tab), {
            icon: 'close',
            kind: 'plain',
            isBare: true,
          }),
        ),
      ),
    );
    this.#tabs
      .querySelector('[data-active="true"]')
      ?.scrollIntoView({ block: 'nearest', inline: 'nearest' });
  }

  /** The window asks before it closes when something would be lost. */
  #tellUnsaved(): void {
    void this.#look().catch(() => undefined);
  }

  #tell(): void {
    const isUnsaved = this.#isAhead || this.#isTyped || hasTyped() || this.#open.some(loses);
    if (isUnsaved !== this.#isUnsaved) {
      this.#isUnsaved = isUnsaved;
      void call('unsaved', { unsaved: isUnsaved }, nothing);
    }
  }

  /** Something chosen in the menu of the system. */
  async choose(item: string): Promise<void> {
    if (item === 'new-query') {
      this.openQuery();
    } else if (item === 'reopen-tab') {
      this.#reopen();
    } else if (item === 'close-tab' && this.#now) {
      await this.#close(this.#now);
    } else if (item === 'close') {
      await call('asking', {}, nothing);
      if (this.#isClosing) {
        return;
      }
      this.#isClosing = true;
      try {
        if (await this.#mayClose(this.#open, this.#isAhead)) {
          await this.#writeDrafts();
          await call('close-window', {}, nothing);
        }
      } finally {
        this.#isClosing = false;
      }
    }
  }

  async #mayClose(tabs: readonly Tab[], isAhead = false): Promise<boolean> {
    const lost = tabs.filter(loses);
    const isTyping = hasTyped();
    if (lost.length === 0 && !isAhead && !isTyping) {
      return true;
    }
    const answer = await ask({
      title: 'Discard what is not saved?',
      body: [
        ...lost.map((tab) =>
          el('p', {}, tab.rows ? loss(tab) : `${loss(tab)}, will be rolled back`),
        ),
        isAhead
          ? el('p', {}, `${titleOf(this.#opened.connection)}: changes that are in no file`)
          : undefined,
        isTyping ? el('p', {}, 'A value that is being typed') : undefined,
      ],
      action: 'Discard',
      kind: 'danger',
      accept: () => true,
    });
    return answer === true;
  }

  #reopen(): void {
    this.#closed.pop()?.();
  }

  async #close(tab: Tab): Promise<void> {
    if (await this.#mayClose([tab])) {
      await this.#remove(tab);
    }
  }

  async #remove(tab: Tab): Promise<void> {
    const at = this.#open.indexOf(tab);
    const text = tab.query?.editor.text ?? '';
    if (tab.reopen) {
      this.#closed.push(tab.reopen);
    } else if (text.trim() !== '') {
      this.#closed.push(() => this.openQuery(text));
    }
    this.#open = this.#open.filter((one) => one !== tab);
    tab.element.remove();
    const next = this.#open[Math.min(at, this.#open.length - 1)];
    if (tab === this.#now && next) {
      this.#show(next);
    } else {
      this.#drawTabs();
    }
    if (this.#open.length === 0) {
      this.openQuery();
    }
    this.#keepDrafts();
    this.#tellUnsaved();
    await tab.close().catch(() => undefined);
  }

  async #leave(): Promise<void> {
    await this.#look().catch(() => undefined);
    if (!(await this.#mayClose(this.#open, this.#isAhead))) {
      return;
    }
    await this.#writeDrafts();
    await Promise.allSettled(this.#open.map((tab) => tab.close()));
    try {
      await disconnect(this.#opened.workspace);
    } catch (error) {
      await tell('Not closed cleanly', el('p', {}, words(error)));
    }
    this.#isAhead = false;
    this.#open = [];
    this.#tell();
    this.#left();
  }

  #key(event: KeyboardEvent): void {
    if (!command(event) || event.altKey) {
      return;
    }
    const acts: Readonly<Record<string, () => void>> = {
      t: () => (event.shiftKey ? this.#reopen() : this.openQuery()),
      w: () => void (this.#now && this.#close(this.#now)),
      p: () => this.#find.select(),
      // In a table with changes the same keys look through those first.
      ...(this.#isDump &&
        this.#now?.rows?.hasChanges !== true && {
          s: () => void this.#save().catch(this.#failed),
        }),
      '.': () => void this.#now?.query?.stop(),
    };
    const place = Number(event.key);
    const tab = this.#open[place - 1];
    const act =
      acts[event.key.toLowerCase()] ?? (tab && place > 0 ? () => this.#show(tab) : undefined);
    if (act) {
      event.preventDefault();
      act();
    }
  }
}
