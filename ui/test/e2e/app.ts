import { type ChildProcess, spawn } from 'node:child_process';
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { createInterface } from 'node:readline';
import { DatabaseSync } from 'node:sqlite';
import { AxeBuilder } from '@axe-core/playwright';
import { test as base, expect, type Page } from '@playwright/test';

const ending = process.platform === 'win32' ? '.exe' : '';
const program = process.env['ROWNOOK_SERVE'] ?? resolve(`../target/debug/examples/serve${ending}`);

/** Stands where the program puts its door, and leads to the same core. */
function door(): void {
  const invoke = async (_: string, { name, input }: { name: string; input: unknown }) => {
    const request = { method: 'POST', body: JSON.stringify(input) };
    const answer: unknown = await (await fetch(`/call/${name}`, request)).json();
    const { problem, value } = Object(answer);
    if (problem) {
      throw problem;
    }
    return value;
  };
  Object.assign(window, { __TAURI_INTERNALS__: { invoke } });
}

async function start(
  directory: string,
): Promise<{ readonly origin: string; readonly core: ChildProcess }> {
  const core = spawn(program, ['dist', join(directory, 'store')], {
    stdio: ['ignore', 'pipe', 'inherit'],
  });
  const [origin] = await new Promise<string[]>((done, fail) => {
    createInterface({ input: core.stdout }).once('line', (line) => done([line]));
    core.once('error', fail);
    core.once('exit', () => fail(new Error(`${program} ended`)));
  });
  return { origin: origin ?? '', core };
}

type App = {
  readonly directory: string;
  /** Makes a file with a database and gives its path. */
  readonly database: (statements: string) => string;
  readonly origin: string;
};

/** A test of the built interface with the real core. It fails when the page logs an error or asks anybody else for anything. */
export const test = base.extend<{ app: App }>({
  app: async ({ browserName: _ }, use) => {
    const directory = mkdtempSync(join(tmpdir(), 'rownook-'));
    const { origin, core } = await start(directory);
    let count = 0;
    const database = (statements: string): string => {
      count += 1;
      const path = join(directory, `shop-${count}.sqlite`);
      writeFileSync(path, '');
      const file = new DatabaseSync(path);
      file.exec(statements);
      file.close();
      return path;
    };
    await use({ directory, database, origin });
    core.kill('SIGKILL');
    await new Promise((done) => core.once('exit', done));
    rmSync(directory, { recursive: true, maxRetries: 5 });
  },
  page: async ({ page, app }, use, info) => {
    const problems: string[] = [];
    page.on('request', (request) => {
      if (!request.url().startsWith(`${app.origin}/`)) {
        problems.push(`request to ${request.url()}`);
      }
    });
    page.on('console', (message) => {
      if (message.type() === 'error' || message.type() === 'warning') {
        problems.push(message.text());
      }
    });
    page.on('pageerror', (error) => problems.push(error.message));
    page.on('dialog', (dialog) => problems.push(`dialog: ${dialog.message()}`));
    await page.addInitScript(door);
    await page.goto(app.origin);
    await use(page);
    if (info.status !== info.expectedStatus) {
      // A worker keeps no pictures, so this is what was seen.
      console.log(await page.locator('body').ariaSnapshot());
    }
    expect(problems).toEqual([]);
  },
});

/** Opens a file through the form. */
export async function connect(page: Page, file: string, environment = 'None'): Promise<void> {
  await page.getByText('SQLite', { exact: true }).click();
  await page.getByRole('textbox', { name: 'File', exact: true }).fill(file);
  await page.getByText(environment, { exact: true }).click();
  await page.getByRole('button', { name: 'Connect', exact: true }).click();
  // The first tab comes when the tables are there.
  await expect(
    page.getByRole('list', { name: 'Open' }).getByRole('listitem').first(),
  ).toBeVisible();
}

export async function openTable(page: Page, name: string): Promise<void> {
  await page.getByRole('navigation').getByTitle(name, { exact: true }).click();
  await expect(
    page.getByRole('grid', { name, exact: true }).getByRole('gridcell').first(),
  ).not.toBeEmpty();
}

/** The texts of the rows that can be seen. */
export function cells(page: Page): Promise<string[][]> {
  return page
    .locator('.grid:visible .grid-row:visible')
    .evaluateAll((rows) =>
      rows.map((row) => [...row.children].map((cell) => cell.textContent ?? '')),
    );
}

/** Writes statements in place of what is there and runs them. */
export async function write(page: Page, text: string): Promise<void> {
  const field = page.locator('.cm-content:visible');
  await field.click();
  await page.keyboard.press('ControlOrMeta+a');
  await page.keyboard.press('Delete');
  await page.evaluate(() => undefined);
  await field.pressSequentially(text);
  await page.keyboard.press('Escape');
}

/** Checks what is on the page now with axe, in light and in dark. */
export async function expectAccessible(page: Page): Promise<void> {
  for (const colorScheme of ['light', 'dark'] as const) {
    await page.emulateMedia({ colorScheme });
    const { violations } = await new AxeBuilder({ page }).setLegacyMode().analyze();
    const found = violations.map(({ id, nodes }) => `${id}: ${nodes.map((node) => node.html)}`);
    expect(found, colorScheme).toEqual([]);
  }
}

export { expect };
