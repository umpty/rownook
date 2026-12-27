import {
  autocompletion,
  closeBrackets,
  closeBracketsKeymap,
  completionKeymap,
} from '@codemirror/autocomplete';
import {
  defaultKeymap,
  history,
  historyKeymap,
  indentWithTab,
  toggleComment,
} from '@codemirror/commands';
import { MariaSQL, MySQL, PostgreSQL, SQLite, sql } from '@codemirror/lang-sql';
import { bracketMatching, HighlightStyle, syntaxHighlighting } from '@codemirror/language';
import { highlightSelectionMatches, search, searchKeymap } from '@codemirror/search';
import { Compartment, EditorState, Prec } from '@codemirror/state';
import {
  drawSelection,
  EditorView,
  highlightActiveLine,
  keymap,
  lineNumbers,
} from '@codemirror/view';
import { tags } from '@lezer/highlight';
import { el } from './dom.ts';
import type { Engine } from './model.ts';

const colors = HighlightStyle.define([
  { tag: [tags.keyword, tags.operatorKeyword, tags.typeName], color: 'var(--code-keyword)' },
  { tag: [tags.string, tags.special(tags.string)], color: 'var(--code-text)' },
  { tag: [tags.number, tags.bool, tags.null], color: 'var(--code-number)' },
  { tag: tags.comment, color: 'var(--code-comment)', fontStyle: 'italic' },
]);

const look = EditorView.theme({
  '&': {
    height: '100%',
    color: 'var(--text)',
    backgroundColor: 'var(--background)',
    fontSize: 'var(--text-body)',
  },
  '&.cm-focused': { outline: 'none' },
  '.cm-scroller': { fontFamily: 'var(--font-code)', lineHeight: 'var(--line-body)' },
  '.cm-content': { caretColor: 'var(--text)', padding: 'var(--space-2) 0' },
  '.cm-cursor': { borderLeftColor: 'var(--text)' },
  '.cm-gutters': {
    backgroundColor: 'var(--background)',
    color: 'var(--text-muted)',
    border: 'none',
  },
  '.cm-activeLine': { backgroundColor: 'var(--stripe)' },
  '&.cm-focused .cm-selectionBackground, .cm-selectionBackground': {
    backgroundColor: 'var(--selected)',
  },
  '.cm-matchingBracket, &.cm-focused .cm-matchingBracket': {
    backgroundColor: 'var(--selected)',
    outline: 'var(--border-thin) solid var(--border-control)',
  },
  '.cm-panels, .cm-tooltip': {
    backgroundColor: 'var(--surface-raised)',
    color: 'var(--text)',
    border: 'var(--border-thin) solid var(--border)',
  },
  '.cm-tooltip-autocomplete > ul > li[aria-selected]': {
    backgroundColor: 'var(--accent)',
    color: 'var(--text-on-accent)',
  },
  '.cm-textfield': { backgroundColor: 'var(--background)', color: 'var(--text)' },
  '.cm-button': {
    backgroundImage: 'none',
    backgroundColor: 'var(--surface)',
    color: 'var(--text)',
  },
});

const dialects = { mysql: MySQL, mariadb: MariaSQL, postgres: PostgreSQL, sqlite: SQLite };

export type Names = Readonly<Record<string, readonly string[]>>;

type Options = {
  readonly text: string;
  readonly engine: Engine;
  readonly change: () => void;
  readonly run: (all: boolean) => void;
};

/** A field for SQL. It lives in a shadow root, where its styles need no exception from the policy of the page. */
export class Editor {
  readonly element = el('div', { class: 'code-field' });
  readonly #view: EditorView;
  readonly #language = new Compartment();
  readonly #dialect: typeof MySQL;

  constructor(options: Options) {
    this.#dialect = dialects[options.engine];
    const root = this.element.attachShadow({ mode: 'open' });
    const run = (all: boolean) => (): boolean => {
      options.run(all);
      return true;
    };
    this.#view = new EditorView({
      root,
      parent: root,
      state: EditorState.create({
        doc: options.text,
        extensions: [
          Prec.highest(
            keymap.of([
              { key: 'Mod-Enter', run: run(false) },
              { key: 'Mod-Shift-Enter', run: run(true) },
              { key: 'Mod-/', run: toggleComment },
            ]),
          ),
          lineNumbers(),
          history(),
          drawSelection(),
          EditorState.allowMultipleSelections.of(true),
          bracketMatching(),
          closeBrackets(),
          autocompletion(),
          highlightActiveLine(),
          highlightSelectionMatches(),
          search({ top: true }),
          syntaxHighlighting(colors),
          look,
          this.#language.of(sql({ dialect: this.#dialect, upperCaseKeywords: true })),
          keymap.of([
            ...closeBracketsKeymap,
            ...defaultKeymap,
            ...searchKeymap,
            ...historyKeymap,
            ...completionKeymap,
            indentWithTab,
          ]),
          EditorView.contentAttributes.of({ 'aria-label': 'SQL' }),
          EditorView.updateListener.of((update) => {
            if (update.docChanged) {
              options.change();
            }
          }),
        ],
      }),
    });
  }

  /** The tables and columns that can be completed. */
  know(names: Names): void {
    const schema = Object.fromEntries(
      Object.entries(names).map(([table, columns]) => [table.replaceAll('.', '\\.'), [...columns]]),
    );
    this.#view.dispatch({
      effects: this.#language.reconfigure(
        sql({ dialect: this.#dialect, upperCaseKeywords: true, schema }),
      ),
    });
  }

  get text(): string {
    return this.#view.state.doc.toString();
  }

  /** Where the cursor is, or what is selected. */
  get selection(): { readonly from: number; readonly to: number } {
    const { from, to } = this.#view.state.selection.main;
    return { from, to };
  }

  select(from: number, to: number): void {
    this.#view.dispatch({ selection: { anchor: from, head: to }, scrollIntoView: true });
  }

  /** Puts a text at the end, on lines of its own. */
  append(text: string): void {
    const { length } = this.#view.state.doc;
    const before = length === 0 ? '' : '\n\n';
    this.#view.dispatch({
      changes: { from: length, insert: before + text },
      selection: { anchor: length + before.length, head: length + before.length + text.length },
      scrollIntoView: true,
    });
  }

  focus(): void {
    this.#view.focus();
  }

  close(): void {
    this.#view.destroy();
  }
}
