import { existsSync, readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import type { Page } from '@playwright/test';
import { cells, connect, expect, expectAccessible, openTable, test, write } from './app.ts';

const shop = `
  CREATE TABLE a (id INTEGER PRIMARY KEY, n TEXT);
  INSERT INTO a VALUES (1, 'one;'), (2, NULL), (3, '');
  CREATE TABLE "<img src=x>" (id INTEGER PRIMARY KEY);
  CREATE VIEW v AS SELECT n FROM a;
`;

/** What a person would choose in the dialog of the system. */
async function chooses(page: Page, path: string): Promise<void> {
  await page.route(/\/call\/choose-(im|ex)port$/, (route) =>
    route.continue({ postData: JSON.stringify({ path }) }),
  );
}

async function fromMenu(page: Page, choice: string): Promise<void> {
  await page.getByRole('button', { name: 'Database actions' }).click();
  await page.getByRole('menuitem', { name: choice }).click();
}

test('a database goes into a file and into another database', async ({ page, app }) => {
  const path = join(app.directory, 'out.sql');
  await connect(page, app.database(shop));
  await chooses(page, path);
  await fromMenu(page, 'Export');
  const dialog = page.getByRole('dialog');
  await expect(dialog.getByRole('checkbox', { name: '<img src=x>' })).toBeChecked();
  await expectAccessible(page);
  await dialog.getByRole('button', { name: 'Export' }).click();
  await expect(dialog.getByText('2 tables, 1 view, 3 rows')).toBeVisible();
  await dialog.getByRole('button', { name: 'OK' }).click();
  expect(readFileSync(path, 'utf8')).toContain("(1, 'one;')");

  await page.getByRole('button', { name: 'Disconnect' }).click();
  await page.getByRole('button', { name: 'New connection' }).click();
  await connect(page, app.database('CREATE TABLE other (id INTEGER PRIMARY KEY)'), 'Production');
  await fromMenu(page, 'Import');
  await expect(dialog.getByText('Production')).toBeVisible();
  await dialog.getByRole('button', { name: 'Import' }).click();
  await expect(dialog.getByText(/statements/)).toBeVisible();
  await dialog.getByRole('button', { name: 'OK' }).click();
  await openTable(page, 'a');
  await expect
    .poll(() => cells(page))
    .toEqual([
      ['1', 'one;'],
      ['2', 'NULL'],
      ['3', 'empty'],
    ]);
});

test('only the tables that are chosen are in the file', async ({ page, app }) => {
  const path = join(app.directory, 'some.sql');
  await connect(page, app.database(shop));
  await chooses(page, path);
  await fromMenu(page, 'Export');
  const dialog = page.getByRole('dialog');
  await dialog.getByRole('button', { name: 'None' }).click();
  await dialog.getByRole('button', { name: 'Export' }).click();
  await expect(dialog.getByRole('button', { name: 'None' })).toBeVisible();
  await dialog.getByRole('checkbox', { name: 'v' }).check();
  await dialog.getByRole('button', { name: 'Export' }).click();
  await expect(dialog.getByText('1 view')).toBeVisible();
  const text = readFileSync(path, 'utf8');
  expect(text).toContain('CREATE VIEW v');
  expect(text).not.toContain('CREATE TABLE');
});

test('rows go out with their filter and come back from CSV', async ({ page, app }) => {
  const path = join(app.directory, 'rows.csv');
  await connect(page, app.database(shop));
  await chooses(page, path);
  await openTable(page, 'a');
  await page.getByRole('gridcell', { name: 'one;' }).click({ button: 'right' });
  await page.getByRole('menuitem', { name: 'Filter by this value' }).click();
  await expect.poll(() => cells(page)).toEqual([['1', 'one;']]);
  await page.getByRole('button', { name: 'Export' }).click();
  const dialog = page.getByRole('dialog');
  await dialog.getByRole('button', { name: 'Export' }).click();
  await expect(dialog.getByText('1 row')).toBeVisible();
  await dialog.getByRole('button', { name: 'OK' }).click();
  expect(readFileSync(path, 'utf8')).toMatch(/^id,n\r?\n1,one;\r?\n$/);

  writeFileSync(path, 'N;number;more\nneu;7;<b>x</b>\n;8;\n');
  await page
    .getByRole('navigation')
    .getByRole('button', { name: 'a', exact: true })
    .click({ button: 'right' });
  await page.getByRole('menuitem', { name: 'Import CSV' }).click();
  await expect(dialog.getByLabel('Separator')).toHaveValue(';');
  await expect(dialog.getByLabel('Column for N', { exact: true })).toHaveValue('=n');
  await expect(dialog.getByLabel('Column for more')).toHaveValue('');
  await expect(dialog.getByRole('cell', { name: '<b>x</b>' })).toBeVisible();
  await dialog.getByLabel('Column for number').selectOption('id');
  await expectAccessible(page);
  await dialog.getByRole('button', { name: 'Import' }).click();
  await expect(dialog.getByText('2 rows')).toBeVisible();
  await dialog.getByRole('button', { name: 'OK' }).click();
});

test('what a query gives goes into a file, and what fails leaves none', async ({ page, app }) => {
  const path = join(app.directory, 'query.json');
  await connect(page, app.database(shop));
  await chooses(page, path);
  await write(page, 'SELECT id, n FROM a WHERE id < 3;');
  await page.keyboard.press('ControlOrMeta+Enter');
  await page.getByRole('button', { name: 'Export' }).click();
  const dialog = page.getByRole('dialog');
  await dialog.getByText('JSON').click();
  await dialog.getByRole('button', { name: 'Export' }).click();
  await expect(dialog.getByText('2 rows')).toBeVisible();
  await dialog.getByRole('button', { name: 'OK' }).click();
  expect(JSON.parse(readFileSync(path, 'utf8'))).toEqual([
    { id: 1, n: 'one;' },
    { id: 2, n: null },
  ]);

  const broken = join(app.directory, 'nowhere', 'query.csv');
  await page.unroute(/\/call\/choose-(im|ex)port$/);
  await chooses(page, broken);
  await page.getByRole('button', { name: 'Export' }).click();
  await dialog.getByRole('button', { name: 'Export' }).click();
  await expect(dialog.getByRole('heading')).toHaveText('Export query: not finished');
  expect(existsSync(broken)).toBe(false);
});

test('a long export is stopped and leaves nothing', async ({ page, app }) => {
  const path = join(app.directory, 'long.csv');
  await connect(page, app.database(shop));
  await chooses(page, path);
  await write(
    page,
    'WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c) SELECT x FROM c;',
  );
  await page.getByLabel('Most rows').selectOption('1000');
  await page.getByRole('button', { name: 'Run', exact: true }).click();
  await page.getByRole('button', { name: 'Export' }).click();
  const dialog = page.getByRole('dialog');
  await dialog.getByRole('button', { name: 'Export' }).click();
  await expect(dialog.getByText(/000 rows/)).toBeVisible();
  await dialog.getByRole('button', { name: 'Stop' }).click();
  await expect(dialog.getByText('Stopped')).toBeVisible();
  expect(existsSync(path) || existsSync(`${path}.part`)).toBe(false);
});
