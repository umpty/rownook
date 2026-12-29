import { Connections } from './connections.ts';
import { call, nothing } from './core.ts';
import { ask, tell } from './dialog.ts';
import { command, el, fill } from './dom.ts';
import { chooseDump, openDump } from './dump.ts';
import { field, text } from './fields.ts';
import { type ChosenFile, notice, type Opened } from './model.ts';
import { hasTyped, onTyping } from './typing.ts';
import { Workspace } from './workspace.ts';

const app = document.querySelector('#app') ?? document.body;

const name = 'rownook';
const connections = new Connections(
  (opened) => void enter(opened),
  () => void open(),
);

let workspace: Workspace | undefined;

async function show(title: string): Promise<void> {
  document.title = title;
  await call('title', { title }, nothing);
}

async function leave(): Promise<void> {
  workspace = undefined;
  fill(app, connections.element);
  await connections.load();
  await show(name);
}

async function enter(opened: Opened): Promise<void> {
  workspace = new Workspace(opened, () => void leave());
  fill(app, workspace.element);
  await show(workspace.title);
  await workspace.start();
}

/** Opens a file of statements, here or in a window of its own when this one is in use. */
async function openFile(chosen: ChosenFile): Promise<void> {
  if (workspace) {
    await call('open-window', { file: chosen.file, name: chosen.name }, nothing);
    return;
  }
  const opened = await openDump(chosen);
  if (opened) {
    await enter(opened);
  }
}

async function open(): Promise<void> {
  const chosen = await chooseDump();
  if (chosen) {
    await openFile(chosen);
  }
}

/** SSH asks for a password, or whether it knows the right server. */
async function question(id: number, words: string, secret: boolean): Promise<void> {
  const input = text('', { type: secret ? 'password' : 'text' });
  const answer = await ask({
    title: 'SSH',
    body: [el('p', { class: 'question' }, words), field('Answer', input)],
    action: 'Send',
    accept: () => input.value,
  });
  await call('answer', { id, answer: answer ?? null }, nothing);
}

let isLeaving = false;

/** The window shows the connections: what was typed there and not kept is not lost without a question. */
async function leaveForm(): Promise<void> {
  if (isLeaving) {
    return;
  }
  isLeaving = true;
  try {
    const answer = hasTyped()
      ? await ask({
          title: 'Discard what is not saved?',
          body: [el('p', {}, 'A connection that is being typed')],
          action: 'Discard',
          kind: 'danger',
          accept: () => true,
        })
      : true;
    if (answer === true) {
      await call('close-window', {}, nothing);
    }
  } finally {
    isLeaving = false;
  }
}

let isTold = false;
onTyping(() => {
  if (!workspace && hasTyped() !== isTold) {
    isTold = hasTyped();
    void call('unsaved', { unsaved: isTold }, nothing);
  }
});

async function listen(): Promise<void> {
  for (;;) {
    const next = await call('notice', {}, notice);
    if (next === null) {
      return;
    }
    if (next.event === 'question') {
      void question(next.id, next.text, next.secret);
    } else if (next.event === 'file') {
      app.classList.remove('dropping');
      void openFile(next);
    } else if (next.event === 'drag') {
      app.classList.toggle('dropping', next.over);
    } else if (next.item === 'open-file') {
      void open();
    } else if (workspace) {
      void workspace.choose(next.item);
    } else if (next.item === 'close') {
      await call('asking', {}, nothing);
      await leaveForm();
    }
  }
}

addEventListener('unhandledrejection', (event) => {
  event.preventDefault();
  void tell('Something went wrong', el('p', {}, String(event.reason)));
});

addEventListener('keydown', (event) => {
  const isBusy = document.querySelector('dialog[open]') !== null;
  if (command(event) && event.key.toLowerCase() === 'o' && !isBusy) {
    event.preventDefault();
    void open();
  }
});

void listen();
void leave();
