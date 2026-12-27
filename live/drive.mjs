// Uses the installed program through the driver of its web view, and measures it.
import { execFileSync, spawn } from 'node:child_process';
import { mkdirSync, readdirSync, readFileSync, statSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:net';
import { homedir, tmpdir } from 'node:os';
import { join } from 'node:path';
import { makeMany } from './many.mjs';

const [program, driver, out] = process.argv.slice(2);
const isWindows = process.platform === 'win32';
const port = 4444;
const secret = 'marker-password';
const results = {};
const sleep = (time) => new Promise((done) => setTimeout(done, time));

function check(name, isRight, found = '') {
  console.log(`${isRight ? 'ok' : 'NOT OK'}  ${name} ${found}`);
  if (!isRight) {
    process.exitCode = 1;
  }
}

async function ask(method, path, body) {
  const response = await fetch(`http://127.0.0.1:${port}${path}`, {
    method,
    ...(body && { body: JSON.stringify(body) }),
  });
  const { value } = await response.json();
  if (value?.error) {
    throw new Error(`${path}: ${value.error} ${value.message}`);
  }
  return value;
}

const children = [];

class Session {
  static async open() {
    const session = new Session();
    const options = isWindows
      ? { browserName: 'webview2', 'ms:edgeOptions': { debuggerAddress: await session.start() } }
      : { 'webkitgtk:browserOptions': { binary: program, args: [] } };
    const { sessionId } = await ask('POST', '/session', { capabilities: { alwaysMatch: options } });
    session.path = `/session/${sessionId}`;
    await ask('POST', `${session.path}/timeouts`, { script: 120000 });
    return session;
  }

  /** The driver of Windows cannot start the program itself, but it can join one that listens. */
  async start() {
    const place = '127.0.0.1:9333';
    this.child = spawn(program, [], { stdio: 'ignore' });
    children.push(this.child);
    for (let turn = 0; turn < 400; turn += 1) {
      const answer = await fetch(`http://${place}/json/version`).catch(() => undefined);
      if (answer?.ok) {
        return place;
      }
      await sleep(50);
    }
    const script = "Get-CimInstance Win32_Process -Filter \"Name='msedgewebview2.exe'\" | ForEach-Object CommandLine";
    console.log(execFileSync('powershell', ['-Command', script], { encoding: 'utf8' }));
    throw new Error('the web view does not listen');
  }

  run(script, ...args) {
    return ask('POST', `${this.path}/execute/sync`, { script, args });
  }

  /** Runs a script that calls the last of its arguments when it is done. */
  wait(script, ...args) {
    return ask('POST', `${this.path}/execute/async`, { script, args });
  }

  async until(script, ...args) {
    for (let turn = 0; turn < 300; turn += 1) {
      const found = await this.run(script, ...args);
      if (found) {
        return found;
      }
      await sleep(50);
    }
    await this.picture('stuck');
    throw new Error(`never true: ${script}`);
  }

  async element(using, value) {
    for (let turn = 0; turn < 200; turn += 1) {
      const found = await ask('POST', `${this.path}/element`, { using, value }).catch(() => undefined);
      if (found) {
        return `${this.path}/element/${Object.values(found)[0]}`;
      }
      await sleep(50);
    }
    await this.picture('missing');
    throw new Error(`there is no ${value}`);
  }

  /** The page may draw itself again between finding something and pressing it. */
  async press(find) {
    for (let turn = 0; ; turn += 1) {
      try {
        await ask('POST', `${await find()}/click`, {});
        return;
      } catch (error) {
        if (turn === 20 || !String(error).includes('stale element')) {
          throw error;
        }
        await sleep(50);
      }
    }
  }

  async click(using, value) {
    await this.press(() => this.element(using, value));
  }

  /** Presses a button that can be seen. Tabs behind the open one have the same. */
  async button(name) {
    await this.press(() => this.visible(name));
  }

  async visible(name) {
    const found = await this.until(
      `return [...document.querySelectorAll('button')].find((one) =>
        one.offsetParent && (one.textContent.trim() === arguments[0] || one.getAttribute('aria-label') === arguments[0]))`,
      name,
    );
    return `${this.path}/element/${Object.values(found)[0]}`;
  }

  async type(label, text) {
    const id = await this.run(
      'return [...document.querySelectorAll("label")].find((one) => one.textContent === arguments[0])?.htmlFor',
      label,
    );
    const field = await this.element('css selector', `#${id}`);
    await ask('POST', `${field}/clear`, {});
    await ask('POST', `${field}/value`, { text });
  }

  async picture(name) {
    const picture = await ask('GET', `${this.path}/screenshot`);
    writeFileSync(join(out, `${name}.png`), Buffer.from(picture, 'base64'));
  }

  async close() {
    await ask('DELETE', this.path);
    if (this.child) {
      const ended = new Promise((done) => this.child.once('exit', done));
      // Without force, so that the window closes as if somebody had closed it.
      execFileSync('taskkill', ['/PID', String(this.child.pid)]);
      await Promise.race([ended, sleep(10000).then(() => Promise.reject(new Error('the program does not end')))]);
    }
    await sleep(1000);
  }
}

/** What all processes of the program take, in megabytes. */
function memory() {
  if (isWindows) {
    const script =
      '(Get-Process rownook,msedgewebview2 -ErrorAction SilentlyContinue | Measure-Object PrivateMemorySize64 -Sum).Sum / 1MB';
    return Math.round(Number(execFileSync('powershell', ['-Command', script], { encoding: 'utf8' })));
  }
  const list = execFileSync('ps', ['-eo', 'comm=,pid='], { encoding: 'utf8' }).split('\n');
  const mine = list.filter((line) => /^(rownook|WebKitWebPr|WebKitNetworkPr)/.test(line));
  const sizes = mine.map((line) => {
    const pid = line.trim().split(/\s+/).at(-1);
    const [, size] = /^Pss:\s+(\d+)/m.exec(readFileSync(`/proc/${pid}/smaps_rollup`, 'utf8')) ?? [];
    return Number(size) / 1024;
  });
  return Math.round(sizes.reduce((sum, size) => sum + size, 0));
}

/** Every file of the program that holds a word. */
function holding(directory, word) {
  return readdirSync(directory, { withFileTypes: true, recursive: true })
    .filter((entry) => entry.isFile())
    .map((entry) => join(entry.parentPath, entry.name))
    .filter((path) => {
      try {
        return statSync(path).size < 1 << 26 && readFileSync(path).includes(word);
      } catch {
        return false;
      }
    });
}

/** Stands where PostgreSQL would be, asks for the password, and tells what it got. */
function nosy() {
  const heard = [];
  const server = createServer((socket) => {
    socket.on('error', () => {});
    socket.on('data', (data) => {
      if (data.length === 8) {
        socket.write('N');
      } else if (data[0] === 0) {
        socket.write(Buffer.from([0x52, 0, 0, 0, 8, 0, 0, 0, 3]));
      } else {
        heard.push(data.subarray(5, -1).toString());
        const body = 'SFATAL\0C28000\0Mheard it\0\0';
        const length = Buffer.alloc(4);
        length.writeInt32BE(body.length + 4);
        socket.end(Buffer.concat([Buffer.from('E'), length, Buffer.from(body)]));
      }
    });
  });
  return new Promise((done) => server.listen(0, '127.0.0.1', () => done({ server, heard })));
}

const scroll = `
  const done = arguments[arguments.length - 1];
  const step = arguments[0];
  const grid = [...document.querySelectorAll('.grid')].find((one) => one.clientHeight > 0);
  const times = [];
  let blank = 0;
  let last = performance.now();
  const start = last;
  function next(now) {
    times.push(now - last);
    last = now;
    blank += [...grid.querySelectorAll('.grid-row:not([hidden]) .grid-cell:first-child')].filter((cell) => cell.textContent === '').length > 0;
    grid.scrollTop += step;
    if (now - start < 4000) {
      requestAnimationFrame(next);
    } else {
      times.sort((a, b) => a - b);
      done({ frames: times.length, median: times[times.length >> 1], p95: times[Math.floor(times.length * 0.95)], worst: times.at(-1), blank, top: grid.scrollTop });
    }
  }
  requestAnimationFrame(next);
`;

const seen = `
  const grid = [...document.querySelectorAll('.grid')].find((one) => one.clientHeight > 0);
  const row = [...(grid?.querySelectorAll('.grid-row:not([hidden])') ?? [])].at(arguments[0]);
  return row && [...row.children].map((cell) => cell.textContent);
`;

async function use() {
  const directory = join(tmpdir(), 'rownook-live');
  mkdirSync(directory, { recursive: true });
  const file = join(directory, 'many.sqlite');
  makeMany(file);

  const before = performance.now();
  const session = await Session.open();
  await session.until('return document.querySelector("h2")?.textContent === "New connection"');
  results.start = Math.round(performance.now() - before);
  check('starts', true, `${results.start} ms, with the driver`);
  await session.picture('connections');
  const address = await session.run('return location.href');
  check('shows only itself', /^(tauri:\/\/localhost|http:\/\/tauri\.localhost)/.test(address), address);
  results.memoryAtStart = memory();

  const refused = await session.wait(`
    const done = arguments[arguments.length - 1];
    const invoke = window.__TAURI_INTERNALS__.invoke;
    const tries = ['plugin:window|close', 'plugin:event|listen', 'plugin:path|resolve_directory', 'plugin:webview|create_webview', 'plugin:app|version'];
    Promise.all(tries.map((name) => invoke(name, {}).then(() => name, () => undefined))).then((all) => done(all.filter(Boolean)));
  `);
  check('reaches nothing but the core', refused.length === 0, refused);
  const outside = await session.wait(`
    const done = arguments[arguments.length - 1];
    fetch('https://example.com/').then(() => done('fetched'), () => done('refused'));
  `);
  check('asks nobody else', outside === 'refused');
  // A driver may run code that the policy forbids. What a timer runs later is no longer the code of the driver.
  const ran = await session.wait(`
    const done = arguments[arguments.length - 1];
    const ran = [];
    window.ran = (how) => ran.push(how);
    const attempt = (work) => { try { work(); } catch {} };
    setTimeout(() => {
      attempt(() => new Function('window.ran("text as a function")')());
      attempt(() => (0, eval)('window.ran("eval")'));
      attempt(() => {
        const image = document.createElement('img');
        document.body.append(image);
        image.outerHTML = '<img id="tried" src="x:" onerror="window.ran(\\'an attribute\\')">';
      });
      attempt(() => {
        const script = document.createElement('script');
        script.textContent = 'window.ran("a script")';
        document.body.append(script);
        script.remove();
      });
      setTimeout(() => {
        document.querySelector('#tried')?.remove();
        done(ran);
      }, 800);
    }, 50);
  `);
  check('runs no code from a text', ran.length === 0, ran);

  await session.click('xpath', '//span[.="SQLite"]');
  await session.type('File', file);
  await session.type('Name', 'live');
  await session.button('Save');
  await session.until('return document.querySelector(".side-item")?.textContent === "live"');
  await session.button('Connect');
  await session.button('many');
  let from = performance.now();
  await session.until(`return (() => { ${seen} })()?.[1] === 'Name 1'`.replace('arguments[0]', '0'));
  results.open = Math.round(performance.now() - from);
  await session.picture('rows');
  const slow = await session.wait(scroll, 24);
  const fast = await session.wait(scroll, 1200);
  Object.assign(results, { slow, fast });
  check('scrolls', slow.median < 34 && fast.median < 34, JSON.stringify({ slow, fast }));
  results.memoryAfterScrolling = memory();
  await session.picture('scrolled');

  from = performance.now();
  await session.button('Last');
  await session.until(`return (() => { ${seen} })()?.[1] === 'Name 1000000'`.replace('arguments[0]', '-1'));
  results.last = Math.round(performance.now() - from);
  check('goes to the last of a million rows', results.last < 3000, `${results.last} ms`);

  await session.button('New query');
  await session.run(`
    const select = [...document.querySelectorAll('select')].find((one) => one.offsetParent && one.getAttribute('aria-label') === 'Most rows');
    select.selectedIndex = 3;
    select.dispatchEvent(new Event('change'));
  `);
  await session.wait(`
    const done = arguments[arguments.length - 1];
    const field = [...document.querySelectorAll('.code-field')].find((one) => one.offsetParent).shadowRoot.querySelector('.cm-content');
    field.focus();
    document.execCommand('insertText', false, 'SELECT * FROM many');
    setTimeout(done, 300);
  `);
  from = performance.now();
  await session.button('Run');
  await session.until('return [...document.querySelectorAll(".result-notes")].some((one) => one.offsetParent)');
  results.million = Math.round(performance.now() - from);
  await sleep(1000);
  const all = await session.wait(scroll, 24000);
  results.memoryWithMillion = memory();
  check('holds a million rows', all.top > 1e6, JSON.stringify({ time: results.million, all, memory: results.memoryWithMillion }));
  check('stays small', results.memoryWithMillion < 1200, `${results.memoryWithMillion} MB`);
  await session.picture('million');
  await session.close();

  const again = await Session.open();
  await again.until('return document.querySelector(".side-item")?.textContent === "live"');
  await again.click('xpath', '//button[@aria-label="New connection"]');
  await again.type('Name', 'far');
  const { server: other, heard } = await nosy();
  await again.click('xpath', '//span[.="PostgreSQL"]');
  await again.type('Port', String(other.address().port));
  await again.type('Password', secret);
  await again.button('Save');
  await again.until('return [...document.querySelectorAll(".side-item")].some((one) => one.textContent === "far")');
  await sleep(500);
  const trouble = await again.run('return document.querySelector("dialog")?.textContent');
  check('has a place for passwords', trouble === null, trouble);
  await again.close();
  const places = isWindows
    ? [join(process.env.APPDATA, 'io.github.umpty.rownook'), join(process.env.LOCALAPPDATA, 'io.github.umpty.rownook')]
    : ['.local/share', '.config', '.cache'].map((name) => join(homedir(), name, 'io.github.umpty.rownook'));
  const found = places.flatMap((place) => {
    try {
      return holding(place, secret);
    } catch {
      return [];
    }
  });
  check('writes no password into a file', found.length === 0, found);

  const third = await Session.open();
  await third.click('xpath', '//button[.="far"]');
  await third.button('Connect');
  const said = await third.until('return document.querySelector("dialog")?.textContent');
  check('finds the password again', heard.length === 1 && heard[0] === secret, `${heard.length} asked for, ${said}`);
  other.close();
  await third.picture('refused');
  await third.close();
}

const server = spawn(driver, [`--port=${port}`], { stdio: 'inherit' });
try {
  await sleep(2000);
  await use();
} catch (error) {
  check('goes on to the end', false, String(error));
} finally {
  writeFileSync(join(out, 'results.json'), JSON.stringify(results, null, 2));
  console.log(results);
  server.kill();
  for (const child of children) {
    child.kill();
  }
  process.exit();
}
