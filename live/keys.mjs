// Uses the installed application on macOS, where web views have no driver: with keys, and a look at what they did.
import { execFileSync } from 'node:child_process';
import { existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { homedir, tmpdir } from 'node:os';
import { join } from 'node:path';
import { DatabaseSync } from 'node:sqlite';
import { makeMany } from './many.mjs';
import { nosy } from './nosy.mjs';

const [out] = process.argv.slice(2);
const store = join(homedir(), 'Library/Application Support/io.github.umpty.rownook');
const results = {};
const sleep = (time) => new Promise((done) => setTimeout(done, time));
const run = (program, ...args) => execFileSync(program, args, { encoding: 'utf8' }).trim();

function check(name, isRight, found = '') {
  console.log(`${isRight ? 'ok' : 'NOT OK'}  ${name} ${found}`);
  if (!isRight) {
    process.exitCode = 1;
  }
}

/** Presses keys the way a keyboard does. */
const keys = join(tmpdir(), 'keys');
writeFileSync(
  `${keys}.swift`,
  `import CoreGraphics
import Foundation
func press(_ code: CGKeyCode, _ flags: CGEventFlags, _ text: String?) {
  for down in [true, false] {
    guard let event = CGEvent(keyboardEventSource: nil, virtualKey: code, keyDown: down) else { continue }
    event.flags = flags
    if let text {
      let letters = Array(text.utf16)
      event.keyboardSetUnicodeString(stringLength: letters.count, unicodeString: letters)
    }
    event.post(tap: .cghidEventTap)
    usleep(15_000)
  }
}
let named: [String: CGKeyCode] = ["return": 36, "tab": 48, "escape": 53, "down": 125, "right": 124, "space": 49, "pagedown": 121, "end": 119, "home": 115, "t": 17, "w": 13, "p": 35, "q": 12]
if !CGPreflightPostEventAccess() {
  print("nobody may press keys here")
  exit(3)
}
for argument in CommandLine.arguments.dropFirst() {
  if argument.hasPrefix("cmd+") {
    press(named[String(argument.dropFirst(4))] ?? 0, .maskCommand, nil)
  } else if let code = named[argument] {
    press(code, [], nil)
  } else {
    for letter in argument { press(0, [], String(letter)) }
  }
  usleep(60_000)
}
`,
);
run('swiftc', '-suppress-warnings', `${keys}.swift`, '-o', keys);

// The first one makes the system ask a question that takes the keyboard away, so it comes last.
const picture = (name) => run('screencapture', '-x', join(out, `${name}.png`));

/** What the application and its web views take, in megabytes. */
function memory() {
  const list = run('ps', '-axo', 'rss=,comm=').split('\n');
  const mine = list.filter((line) => /rownook\.app|com\.apple\.WebKit/.test(line));
  return Math.round(mine.reduce((sum, line) => sum + Number.parseInt(line, 10), 0) / 1024);
}

/** The same for each kind of process, to see which one grows. */
function parts() {
  const parts = {};
  for (const line of run('ps', '-axo', 'rss=,comm=').split('\n')) {
    const [, size, name] = /^\s*(\d+) .*\/((?:rownook|com\.apple\.WebKit)[^/]*)$/.exec(line) ?? [];
    if (name) {
      parts[name.replace('com.apple.WebKit.', '')] = Math.round(size / 1024);
    }
  }
  return parts;
}

async function until(what, look) {
  for (let turn = 0; turn < 150; turn += 1) {
    if (look()) {
      return true;
    }
    await sleep(100);
  }
  picture('stuck');
  check(what, false);
  return false;
}

const file = join(tmpdir(), 'many.sqlite');
makeMany(file);
mkdirSync(store, { recursive: true });
const connect = (connection) =>
  writeFileSync(
    join(store, 'connections.json'),
    JSON.stringify({ version: 1, content: [connection] }),
  );
connect({ id: 'a1', name: 'live', engine: 'sqlite', environment: 'production', file });

run('open', '/Applications/rownook.app');
await sleep(6000);
const front = run('bash', '-c', 'lsappinfo info -only name "$(lsappinfo front)"');
check('is in front', front.includes('rownook'), front);
results.memoryAtStart = memory();
run(keys, 'return');
await sleep(2500);
run(keys, 'many', 'return');
await sleep(2500);
run(keys, 'cmd+t');
await sleep(800);
run(keys, "UPDATE many SET name = 'by keys' WHERE id = 1");
await sleep(300);
run(keys, 'escape', 'cmd+return');
await sleep(1500);
run(keys, 'tab', 'return');
const history = join(store, 'history.jsonl');
const isUsed = await until(
  'runs a statement',
  () => existsSync(history) && readFileSync(history, 'utf8').includes('by keys'),
);
if (!isUsed) {
  // Everything after this would only measure a window that nobody uses.
  process.exit(1);
}
const database = new DatabaseSync(file, { readOnly: true });
check(
  'changes one row',
  database.prepare("SELECT count(*) AS n FROM many WHERE name = 'by keys'").get().n === 1,
);
database.close();
results.memoryAfterUse = memory();

const pid = run('pgrep', '-x', 'rownook');

/** Seconds of processor that the application and its web views have used. */
function work() {
  const list = run('ps', '-axo', 'time=,comm=').split('\n');
  return list
    .filter((line) => /rownook\.app|com\.apple\.WebKit/.test(line))
    .map((line) => line.trim().split(' ')[0].split(':').map(Number))
    .reduce((sum, [minutes, seconds]) => sum + minutes * 60 + seconds, 0);
}

/** Goes through tables, a million rows and queries again and again, and looks whether that leaves something behind. */
const minutes = Number(process.env.ROWNOOK_MINUTES ?? 0);
if (minutes > 0) {
  results.long = [];
  const start = Date.now();
  let turns = 0;
  let next = 0;
  const ran = () => readFileSync(history, 'utf8').split('\n').length - 1;
  const before = ran();
  while (Date.now() - start < minutes * 60_000) {
    turns += 1;
    run(keys, 'cmd+t');
    run(
      keys,
      turns % 5 === 0 ? 'SELECT * FROM many' : 'SELECT * FROM many WHERE id > 5000 LIMIT 5000',
    );
    run(keys, 'escape', 'cmd+return');
    await sleep(3000);
    run(keys, 'cmd+p', 'many', 'return');
    await sleep(700);
    run(keys, ...Array(20).fill('pagedown'), 'end', 'home', ...Array(20).fill('pagedown'));
    await sleep(500);
    run(keys, 'cmd+w');
    await sleep(300);
    run(keys, 'cmd+w');
    await sleep(300);
    if (Date.now() - start > next * 60_000) {
      const now = {
        minute: next,
        turns,
        statements: ran() - before,
        memory: memory(),
        work: Math.round(work()),
        parts: parts(),
      };
      results.long.push(now);
      console.log(JSON.stringify(now));
      next += 1;
    }
  }
  check('did all of it', ran() - before >= turns, `${ran() - before} of ${turns}`);
  const middle = results.long[Math.floor(results.long.length / 3)].memory;
  check('leaves nothing behind', results.long.at(-1).memory < middle * 1.3 + 50);
}

const time = () => run('ps', '-o', 'time=', '-p', pid);
const before = time();
await sleep(20000);
results.idle = `${before} to ${time()} in 20 s`;
check('opens no connection', !run('bash', '-c', `lsof -nP -a -i -p ${pid} || true`));
const isGone = () => run('bash', '-c', 'pgrep -x rownook || true') === '';
// What is not saved is never lost by quitting, however often or in whatever way it is asked.
run(keys, 'cmd+p', 'many', 'return');
await sleep(1500);
run(keys, 'right', 'z', 'return');
await sleep(800);
const pressQuit = () => run(keys, 'cmd+q');
const quitEvent = () => {
  try {
    run('osascript', '-e', 'tell application "rownook" to quit');
  } catch {
    // The program answers that it was cancelled.
  }
};
for (const [how, quit] of [
  ['first cmd+q', pressQuit],
  ['second cmd+q', pressQuit],
  ['quit event', quitEvent],
  ['third cmd+q', pressQuit],
]) {
  quit();
  await sleep(2000);
  check(`${how} asks and does not quit`, !isGone());
  run(keys, 'escape');
  await sleep(800);
  check(`${how} cancelled keeps the program`, !isGone());
}
// Asking twice before answering, and asking again long after the answer, as Dock and logging out do.
for (const [how, first, second] of [
  ['two cmd+q', pressQuit, pressQuit],
  ['cmd+q and the quit event', pressQuit, quitEvent],
  ['two quit events', quitEvent, quitEvent],
]) {
  first();
  await sleep(500);
  second();
  await sleep(1500);
  run(keys, 'escape');
  await sleep(12000);
  pressQuit();
  await sleep(2000);
  check(`${how}, Cancel, 12 s, asks again`, !isGone());
  run(keys, 'escape');
  await sleep(800);
}
run(keys, 'cmd+q');
await sleep(1500);
run(keys, 'tab', 'return');
await until('quits after discarding', isGone);
const kept = new DatabaseSync(file, { readOnly: true });
check(
  'discarding saved nothing',
  kept.prepare("SELECT count(*) AS n FROM many WHERE name = 'z' OR id = 'z'").get().n === 0,
);
kept.close();

// What is still being typed counts as unsaved: in the form of a connection, in a cell and in the value window.
run('open', '/Applications/rownook.app');
await sleep(5000);
run(keys, 'x');
for (const [place, wait] of [['the form of a connection', 500]]) {
  run(keys, 'cmd+q');
  await sleep(2000 + wait);
  check(`quitting asks while ${place} is typed in`, !isGone());
  run(keys, 'escape');
  await sleep(800);
  check(`Cancel keeps the program while ${place} is typed in`, !isGone());
}
run(keys, 'return');
await sleep(2500);
run(keys, 'cmd+p', 'many', 'return');
await sleep(2000);
run(keys, 'right', 'halfway');
run(keys, 'cmd+q');
await sleep(2000);
check('quitting asks while a cell is typed in', !isGone());
run(keys, 'escape');
await sleep(800);
check('Cancel keeps the program while a cell is typed in', !isGone());
run(keys, '!', 'return');
await sleep(600);
run(keys, ' ');
await sleep(1500);
run(keys, 'cmd+a', 'a long text');
await sleep(500);
picture('typed-value-window');
run(keys, 'cmd+q');
await sleep(2000);
check('quitting asks while the value window is typed in', !isGone());
picture('value-window-quit-asked');
run(keys, 'escape');
await sleep(800);
check('Cancel keeps the program while the value window is typed in', !isGone());
picture('value-window-after-cancel');
run(keys, '!');
await sleep(500);
picture('value-window-after-bang');
run(keys, 'tab', 'tab', 'tab', 'return');
await sleep(1000);
picture('after-value-window');
run(keys, 'cmd+s');
await sleep(1500);
run(keys, 'return');
await sleep(2500);
const typedIn = new DatabaseSync(file, { readOnly: true });
const names = typedIn
  .prepare("SELECT name FROM many WHERE name LIKE '%!'")
  .all()
  .map((row) => row.name);
typedIn.close();
check(
  'Cancel left the text of the cell where it was',
  names.includes('halfway!'),
  JSON.stringify(names),
);
check(
  'Cancel left the text of the value window where it was',
  names.includes('a long text!'),
  JSON.stringify(names),
);
run(keys, 'cmd+q');
await until('quits after the typed values were kept', isGone);

// What was typed in the last second is written before the program ends.
run('open', '/Applications/rownook.app');
await sleep(5000);
run(keys, 'return');
await sleep(2500);
run(keys, 'cmd+t');
await sleep(800);
run(keys, 'SELECT 111 -- last words');
run(keys, 'cmd+q');
await until('quits after typing', isGone);
const draft = join(store, 'draft-a1.json');
check(
  'saves what was typed in the last second',
  existsSync(draft) && readFileSync(draft, 'utf8').includes('last words'),
);

// A password is typed and saved. The next start has to find it by itself.
const secret = 'marker-password';
const { server, heard } = await nosy();
connect({
  id: 'a2',
  name: 'far',
  engine: 'postgres',
  user: 'someone',
  port: server.address().port,
});
run('open', '/Applications/rownook.app');
await sleep(4000);
// From the name over environment, road, host, port and user to the password, and on to Save.
run(keys, ...Array(6).fill('tab'), secret, ...Array(4).fill('tab'), 'return');
await sleep(2000);
run(keys, 'cmd+q');
await until('quits again', isGone);
check('has signed in to nobody yet', heard.length === 0, heard.length);
const holds = run('bash', '-c', `grep -rl ${secret} '${store}' || true`);
check('writes no password into a file', holds === '', holds);
run('open', '/Applications/rownook.app');
await sleep(4000);
run(keys, 'return');
await until('finds the password again', () => heard.length > 0);
check('it is the one that was typed', heard[0] === secret);
run(keys, 'return', 'cmd+q');
await until('quits at the end', isGone);
server.close();
check('used by keys', process.exitCode === undefined, JSON.stringify(results));
writeFileSync(join(out, 'results.json'), JSON.stringify(results, null, 2));
process.exit();
