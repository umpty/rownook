import { Connections } from './connections.ts';
import { call, nothing } from './core.ts';
import { ask, tell } from './dialog.ts';
import { el, fill } from './dom.ts';
import { field, text } from './fields.ts';
import { notice, type Opened } from './model.ts';
import { Workspace } from './workspace.ts';

const app = document.querySelector('#app') ?? document.body;

const name = 'rownook';
const connections = new Connections((opened) => void enter(opened));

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

async function listen(): Promise<void> {
  for (;;) {
    const next = await call('notice', {}, notice);
    if (next === null) {
      return;
    }
    if (next.event === 'question') {
      void question(next.id, next.text, next.secret);
    } else if (workspace) {
      void workspace.choose(next.item);
    } else if (next.item === 'close') {
      await call('close-window', {}, nothing);
    }
  }
}

addEventListener('unhandledrejection', (event) => {
  event.preventDefault();
  void tell('Something went wrong', el('p', {}, String(event.reason)));
});

void listen();
void leave();
