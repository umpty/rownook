import { call, nothing, words } from './core.ts';
import { ask, tell } from './dialog.ts';
import { el } from './dom.ts';
import { type ChosenFile, chosenFile, dumpChanges, type Opened, opened } from './model.ts';
import { rows, steps } from './review.ts';
import { z } from './shape.ts';
import { begin, follow } from './work.ts';

/** Asks for a file of statements. */
export function chooseDump(): Promise<ChosenFile | null> {
  return call('choose-dump', {}, chosenFile);
}

/** Reads a file of statements, so that it can be used as a database. */
export async function openDump({ file, name }: ChosenFile): Promise<Opened | undefined> {
  try {
    const job = await call('open-dump', { file }, z.number());
    const done = await follow(`Open ${name}`, job, 'bytes');
    return done === undefined ? undefined : opened.parse(done);
  } catch (error) {
    await tell('Not opened', el('p', {}, words(error)));
    return undefined;
  }
}

/** What the file has that is not used here. */
export async function showNotes(name: string, notes: readonly string[]): Promise<void> {
  await tell(name, el('ul', { class: 'notes' }, ...notes.map((note) => el('li', {}, note))));
}

export async function isUnsaved(workspace: number): Promise<boolean> {
  return call('dump-unsaved', { workspace }, z.boolean());
}

function newName(name: string): string {
  return `${name.replace(/(\.sql)?(\.gz|\.zip)?$/i, '')}-changed.sql`;
}

/** Shows everything that differs, and writes it to a new file. */
export async function saveDump(
  workspace: number,
  name: string,
  open: readonly string[],
): Promise<void> {
  let summary: z.infer<typeof dumpChanges>;
  try {
    summary = await call('dump-changes', { workspace }, dumpChanges);
  } catch (error) {
    await tell('Not saved', el('p', {}, words(error)));
    return;
  }
  const parts = (one: (typeof summary.tables)[number]): string =>
    [
      one.is_new ? 'new table' : undefined,
      one.is_dropped ? 'dropped' : undefined,
      one.changed > 0 ? `${rows(one.changed)} changed` : undefined,
      one.added > 0 ? `${rows(one.added)} added` : undefined,
      one.removed > 0 ? `${rows(one.removed)} deleted` : undefined,
    ]
      .filter((part) => part !== undefined)
      .join(', ');
  const isEmpty = summary.tables.length === 0;
  const agreed = await ask({
    title: `Changes in ${name}`,
    isWide: !isEmpty,
    body: [
      isEmpty ? el('p', {}, 'None') : undefined,
      ...open.map((one) => el('p', { class: 'warning' }, `${one}, left out`)),
      ...summary.tables.map((one) => el('p', {}, `${one.table}: ${parts(one)}`)),
      summary.changes.length === 0 ? undefined : steps(summary.changes),
      summary.is_cut ? el('p', { class: 'muted' }, `First ${summary.changes.length}`) : undefined,
    ],
    action: 'Save as',
    accept: () => true,
  });
  if (!agreed) {
    return;
  }
  const chosen = await call('choose-export', { name: newName(name) }, chosenFile);
  if (chosen) {
    await begin(`Save ${chosen.name}`, 'save-dump', { workspace, file: chosen.file });
  }
}

export async function dropTable(
  workspace: number,
  schema: string,
  table: string,
): Promise<boolean> {
  const isSure = await ask({
    title: `Drop ${table}?`,
    body: [],
    action: 'Drop',
    kind: 'danger',
    accept: () => true,
  });
  if (!isSure) {
    return false;
  }
  await call('drop-table', { workspace, schema, table }, nothing);
  return true;
}
