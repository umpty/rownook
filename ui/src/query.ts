import { copyRows, type Format } from './clipboard.ts';
import { call, nothing, words } from './core.ts';
import { ask, menu, tell } from './dialog.ts';
import { button, el, fill, keys, pause } from './dom.ts';
import { Editor, type Names } from './editor.ts';
import { exportRows } from './export.ts';
import { choose, field, text } from './fields.ts';
import { Grid } from './grid.ts';
import { openLibrary } from './library.ts';
import {
  type Engine,
  type Environment,
  favourites,
  type Ran,
  ran,
  type Statement,
  statements,
} from './model.ts';
import { rows } from './review.ts';
import { readCells } from './rows.ts';
import { z } from './shape.ts';
import { openValue } from './value.ts';

type Where = {
  readonly workspace: number;
  readonly schema: string;
  readonly engine: Engine;
  readonly environment: Environment;
  /** The text changed, or something ran. */
  readonly changed: (hasRun: boolean) => void;
};

type Result = {
  readonly statement: string;
  readonly answer: Ran;
  readonly part: Ran['parts'][number] | undefined;
};

/** What stands in a statement of the history where a password was. */
const hidden = "'***'";

const dangers: Readonly<Record<'update' | 'delete' | 'truncate' | 'drop', string>> = {
  update: 'Change every row of',
  delete: 'Delete every row of',
  truncate: 'Empty',
  drop: 'Drop',
};

/** How long to wait before an order to stop is given again. */
const repeat = 200;

function duration(milliseconds: number): string {
  return milliseconds < 1000 ? `${milliseconds} ms` : `${(milliseconds / 1000).toFixed(1)} s`;
}

/** A text with statements, and what came back. */
export class QueryView {
  readonly element: HTMLElement;
  readonly editor: Editor;
  readonly #where: Where;
  readonly #tabs = el('div', {
    class: 'result-tabs',
    with: { role: 'tablist', 'aria-label': 'Results' },
  });
  readonly #output = el('div', { class: 'output' });
  readonly #tools = el('div', { class: 'row' });
  readonly #status = el('span', { class: 'status-text', with: { role: 'status' } });
  #query = 0;
  #results: readonly Result[] = [];
  #isRunning = false;
  #isStopped = false;
  #most = 10_000;
  #transaction = false;

  constructor(where: Where, content: string) {
    this.#where = where;
    this.editor = new Editor({
      text: content,
      engine: where.engine,
      change: () => where.changed(false),
      run: (all) => void this.run(all),
    });
    this.element = el(
      'section',
      { class: 'query', with: { 'aria-label': 'Query' } },
      el('div', { class: 'query-top' }, this.editor.element),
      el('div', { class: 'toolbar' }, this.#tools),
      el('div', { class: 'results' }, this.#tabs, this.#output),
      el('footer', { class: 'status' }, this.#status),
    );
    this.#draw();
  }

  get hasTransaction(): boolean {
    return this.#transaction;
  }

  know(names: Names): void {
    this.editor.know(names);
  }

  #draw(): void {
    fill(
      this.#tools,
      this.#isRunning
        ? button('Stop', () => void this.stop(), { icon: 'stop', kind: 'danger', keys: keys('.') })
        : button('Run', () => void this.run(false), {
            icon: 'play',
            kind: 'primary',
            keys: keys('\u21b5'),
          }),
      this.#isRunning
        ? undefined
        : button('Run all', () => void this.run(true), { keys: keys('\u21b5', true) }),
      choose(
        String(this.#most),
        [
          ['1000', '1,000 rows'],
          ['10000', '10,000 rows'],
          ['100000', '100,000 rows'],
          ['1000000', '1,000,000 rows'],
        ],
        (most) => {
          this.#most = Number(most);
        },
        'Most rows',
      ),
      this.#transaction
        ? el(
            'span',
            { class: 'transaction' },
            'Transaction open',
            button('Commit', () => void this.#finish('COMMIT')),
            button('Roll back', () => void this.#finish('ROLLBACK')),
          )
        : undefined,
      el('span', { class: 'gap' }),
      button('Keep', () => void this.#keep(), { kind: 'plain' }),
      button('Library', () => void openLibrary((statement) => this.editor.append(statement)), {
        kind: 'plain',
      }),
    );
  }

  async #open(): Promise<number> {
    if (this.#query === 0) {
      const { workspace, schema } = this.#where;
      this.#query = await call('open-query', { workspace, schema }, z.number());
    }
    return this.#query;
  }

  /** Those that are selected, the one at the cursor, or all of them. */
  async #chosen(all: boolean): Promise<readonly Statement[]> {
    const query = await this.#open();
    const { from, to } = this.editor.selection;
    if (!all && from !== to) {
      return call('statements', { query, text: this.editor.text.slice(from, to) }, statements);
    }
    const found = await call('statements', { query, text: this.editor.text }, statements);
    if (all) {
      return found;
    }
    const at = found.find(({ end }) => from <= end + 1) ?? found.at(-1);
    return at ? [at] : [];
  }

  async #confirm(statement: Statement): Promise<boolean> {
    const isProduction = this.#where.environment === 'production';
    const isHidden = statement.text.includes(hidden);
    if (statement.danger === null && !isHidden && !(isProduction && statement.effect === 'write')) {
      return true;
    }
    const { danger, target } = statement;
    let count: number | null = null;
    if (danger !== null && danger !== 'drop' && danger !== 'unsure' && target !== null) {
      const input = { query: this.#query, target };
      count = await call('reach', input, z.number().nullable()).catch(() => null);
    }
    const what =
      danger === null
        ? isHidden
          ? 'Run with a hidden text?'
          : 'Change production?'
        : danger === 'unsure'
          ? 'Run what cannot be read?'
          : `${dangers[danger]} ${target ?? 'the database'}?`;
    const answer = await ask({
      title: what,
      isWide: true,
      body: [
        isProduction ? el('p', { class: 'warning' }, 'Production') : undefined,
        danger === null || danger === 'drop' || danger === 'unsure'
          ? undefined
          : el('p', { class: 'warning' }, count === null ? 'All rows, not counted' : rows(count)),
        el('pre', { class: 'create' }, statement.text),
      ],
      action: 'Run',
      kind: 'danger',
      accept: () => true,
    });
    return answer === true;
  }

  async run(all: boolean): Promise<void> {
    if (this.#isRunning) {
      return;
    }
    this.#isRunning = true;
    this.#isStopped = false;
    this.#draw();
    await this.#clear();
    this.#status.textContent = 'Running';
    try {
      const chosen = await this.#chosen(all);
      if (chosen.length === 0) {
        this.#status.textContent = 'Nothing to run';
      }
      for (const [at, statement] of chosen.entries()) {
        if (chosen.length > 1) {
          this.#status.textContent = `Running ${at + 1} of ${chosen.length}`;
        }
        const before = this.#status.textContent;
        this.#status.textContent = '';
        const isWanted = await this.#confirm(statement);
        this.#status.textContent = before;
        if (!isWanted) {
          this.#status.textContent = at === 0 ? 'Not run' : `${at} of ${chosen.length} run`;
          break;
        }
        if (this.#isStopped) {
          this.#status.textContent = 'Not run';
          break;
        }
        const answer = await this.#send(statement.text);
        const left = chosen.length - at - 1;
        if (answer.problem !== null || this.#isStopped) {
          this.#status.textContent = left > 0 ? `Stopped here, ${left} not run` : 'Stopped here';
          break;
        }
        this.#status.textContent = `${at + 1} ${at === 0 ? 'statement' : 'statements'} run`;
      }
    } catch (error) {
      this.#status.textContent = '';
      await tell('Not run', el('p', {}, words(error)));
    } finally {
      this.#isRunning = false;
      this.#draw();
      this.#where.changed(true);
    }
  }

  async #send(statement: string): Promise<Ran> {
    const query = await this.#open();
    const answer = await call('run', { query, statement, rows: this.#most }, ran);
    this.#transaction = answer.transaction === 'open';
    const parts = answer.parts.length === 0 ? [undefined] : answer.parts;
    this.#results = [...this.#results, ...parts.map((part) => ({ statement, answer, part }))];
    this.#show(this.#results.length - 1);
    return answer;
  }

  async #finish(statement: 'COMMIT' | 'ROLLBACK'): Promise<void> {
    if (this.#isRunning) {
      return;
    }
    try {
      await this.#send(statement);
    } catch (error) {
      await tell('Not finished', el('p', {}, words(error)));
    }
    this.#draw();
  }

  /** Stops what runs. What has not reached the server yet cannot be stopped there, so the order is repeated. */
  async stop(): Promise<void> {
    if (this.#isStopped || !this.#isRunning || this.#query === 0) {
      return;
    }
    this.#isStopped = true;
    this.#status.textContent = 'Stopping';
    while (this.#isRunning) {
      await call('stop', { query: this.#query }, nothing);
      await pause(repeat);
    }
  }

  async #clear(): Promise<void> {
    const before = this.#results;
    this.#results = [];
    fill(this.#tabs);
    fill(this.#output);
    for (const { part } of before) {
      if (part?.sheet) {
        await call('close-sheet', { sheet: part.sheet }, nothing);
      }
    }
  }

  #summary({ part, answer }: Result): string {
    if (answer.problem !== null && part === undefined) {
      return 'Error';
    }
    if (part?.sheet) {
      return `${rows(part.count)}${part.outcome.cut ? '+' : ''}`;
    }
    return part?.outcome.affected ? rows(part.outcome.affected) : 'Done';
  }

  #show(at: number): void {
    this.#tabs.hidden = this.#results.length < 2;
    fill(
      this.#tabs,
      ...this.#results.map((result, place) =>
        el(
          'button',
          {
            class: 'result-tab',
            with: {
              type: 'button',
              role: 'tab',
              'aria-selected': String(place === at),
              title: result.statement.slice(0, 200),
              'data-trouble': result.answer.problem !== null,
            },
            on: { click: () => this.#show(place) },
          },
          `${place + 1}: ${this.#summary(result)}`,
        ),
      ),
    );
    const result = this.#results[at];
    if (result) {
      this.#drawResult(result);
    }
  }

  #drawResult({ part, answer, statement }: Result): void {
    const notes = [
      part?.outcome.cut ? `First ${rows(part.count)}, there are more` : undefined,
      part?.sheet && !part.outcome.cut ? rows(part.count) : undefined,
      part?.outcome.affected === null || part === undefined
        ? undefined
        : `${rows(part.outcome.affected)} affected`,
      part?.outcome.last_id ? `Last id ${part.outcome.last_id}` : undefined,
      part?.outcome.note || undefined,
      part && part.outcome.warnings > 0 ? `${part.outcome.warnings} warnings` : undefined,
      duration(answer.milliseconds),
      answer.remarks.length > 0 ? `As SQLite does it: ${answer.remarks.join(', ')}` : undefined,
      answer.reconnected ? 'New connection: variables and temporary tables are gone' : undefined,
      answer.history === null ? undefined : `Not in the history: ${answer.history}`,
    ];
    const line = el(
      'p',
      { class: 'result-notes' },
      ...notes.filter((note) => note !== undefined).map((note) => el('span', {}, note)),
      el('span', { class: 'gap' }),
      part?.sheet
        ? button('Export', () => void exportRows('query', { query: this.#query, statement }), {
            kind: 'plain',
          })
        : undefined,
    );
    const trouble =
      answer.problem === null
        ? undefined
        : el(
            'div',
            { class: 'result-trouble', with: { role: 'alert' } },
            el('p', {}, answer.problem.text),
            el('pre', {}, statement),
          );
    fill(this.#output, trouble, line, part?.sheet ? this.#grid(part.sheet, part) : undefined);
  }

  #grid(sheet: number, part: Ran['parts'][number]): HTMLElement {
    const copyAs = async (format?: Format): Promise<void> => {
      const [from, to] = grid.range;
      const isCell = format === undefined && from === to;
      try {
        await copyRows({
          sheet,
          from,
          to,
          ...(isCell && { column: grid.place.column }),
          format: format ?? (isCell ? 'plain' : 'tsv'),
        });
      } catch (error) {
        await tell('Not copied', el('p', {}, words(error)));
      }
    };
    const open = async (row: number, column: number): Promise<void> => {
      const about = part.columns[column];
      if (about && part.count > 0) {
        const { name, type } = about;
        await openValue({ sheet, row, column, name, type, nullable: false, isLocked: true });
        grid.focus();
      }
    };
    const grid = new Grid('Result', {
      columns: part.columns.map(({ name, type, kind }) => ({
        name,
        type,
        isNumber: ['integer', 'decimal', 'float', 'double', 'year'].includes(kind),
      })),
      count: () => part.count,
      read: (from, count) => readCells(sheet, from, count),
      open: (row, column) => void open(row, column),
      copy: () => void copyAs(),
      menu: (event) =>
        menu({ x: event.clientX, y: event.clientY }, [
          {
            name: 'Open value',
            keys: 'Space',
            choose: () => void open(grid.place.row, grid.place.column),
          },
          { name: 'Copy', keys: keys('C'), choose: () => void copyAs() },
          { name: 'Copy as CSV', choose: () => void copyAs('csv') },
          { name: 'Copy as JSON', choose: () => void copyAs('json') },
        ]),
    });
    return el('div', { class: 'grid-holder' }, grid.element);
  }

  /** Puts what is selected, or everything, among the favourites. */
  async #keep(): Promise<void> {
    const { from, to } = this.editor.selection;
    const statement = (from === to ? this.editor.text : this.editor.text.slice(from, to)).trim();
    if (statement === '') {
      return;
    }
    const name = text('');
    const chosen = await ask({
      title: 'Keep this query',
      body: [field('Name', name), el('pre', { class: 'create' }, statement)],
      action: 'Keep',
      accept: () => name.value.trim() || undefined,
    });
    if (chosen) {
      const known = await call('favourites', {}, favourites);
      const old = known.find((one) => one.name === chosen);
      if (
        old &&
        !(await ask({
          title: `Replace ${chosen}?`,
          body: [el('pre', { class: 'create' }, old.statement)],
          action: 'Replace',
          kind: 'danger',
          accept: () => true,
        }))
      ) {
        return;
      }
      const others = known.filter((one) => one.name !== chosen);
      await call(
        'save-favourites',
        { favourites: [...others, { name: chosen, statement }] },
        nothing,
      );
    }
  }

  async close(): Promise<void> {
    await this.#clear();
    if (this.#query !== 0) {
      await call('close-query', { query: this.#query, text: '' }, nothing);
    }
    this.editor.close();
  }
}
