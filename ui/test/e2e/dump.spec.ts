import { existsSync, readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import type { Page } from '@playwright/test';
import { cells, expect, expectAccessible, openTable, test, write } from './app.ts';

const shop = `-- MySQL dump 10.13
-- Host: localhost    Database: shop
/*!50503 SET NAMES utf8mb4 */;
CREATE TABLE \`people\` (
  \`id\` int NOT NULL AUTO_INCREMENT,
  \`name\` varchar(20) NOT NULL,
  \`credit\` decimal(30,10) DEFAULT NULL,
  PRIMARY KEY (\`id\`)
) ENGINE=InnoDB;
INSERT INTO \`people\` VALUES (1,'Ann',12345678901234567890.1234567890),(2,'<img src=x>',NULL);
CREATE TABLE \`orders\` (\`id\` int NOT NULL, \`person\` int NOT NULL, PRIMARY KEY (\`id\`), CONSTRAINT \`p\` FOREIGN KEY (\`person\`) REFERENCES \`people\` (\`id\`));
INSERT INTO \`orders\` VALUES (5,1);
CREATE VIEW \`v\` AS SELECT 1;
-- end
`;

async function chooses(page: Page, kind: 'dump' | 'export', path: string): Promise<void> {
  await page.route(`**/call/choose-${kind}`, (route) =>
    route.continue({ postData: JSON.stringify({ path }) }),
  );
}

async function open(page: Page, path: string): Promise<void> {
  await chooses(page, 'dump', path);
  await page.getByRole('button', { name: 'Open .sql file' }).click();
  await expect(page.getByText('MySQL file, SQLite copy')).toBeVisible();
}

test('a file is a database without a server', async ({ page, app }) => {
  const path = join(app.directory, 'shop.sql');
  const target = join(app.directory, 'new.sql');
  writeFileSync(path, shop);
  await open(page, path);
  const dialog = page.getByRole('dialog');
  await page.getByRole('button', { name: 'Notes 1' }).click();
  await expect(dialog.getByText('1 view in the file')).toBeVisible();
  await expectAccessible(page);
  await dialog.getByRole('button', { name: 'OK' }).click();

  await openTable(page, 'people');
  await expect
    .poll(() => cells(page))
    .toEqual([
      ['1', 'Ann', '12345678901234567890.1234567890'],
      ['2', '<img src=x>', 'NULL'],
    ]);
  await expect(page.getByText('Not saved', { exact: true })).toBeHidden();
  await page.getByRole('gridcell', { name: 'Ann' }).dblclick();
  await page.keyboard.press('ControlOrMeta+a');
  await page.keyboard.type("Ann's");
  await page.keyboard.press('Enter');
  await page.getByRole('button', { name: /^Review/ }).click();
  await dialog.getByRole('button', { name: 'Apply' }).click();
  await expect(page.getByText('Not saved', { exact: true })).toBeVisible();

  await chooses(page, 'export', target);
  await page.getByRole('button', { name: 'Save as' }).click();
  await expect(dialog.getByText('shop.people: 1 row changed')).toBeVisible();
  await expect(dialog.getByText("SET `name` = 'Ann''s' WHERE `id` = 1")).toBeVisible();
  await expectAccessible(page);
  await dialog.getByRole('button', { name: 'Save as' }).click();
  await expect(dialog.getByText('3 rows')).toBeVisible();
  await dialog.getByRole('button', { name: 'OK' }).click();
  await expect(page.getByText('Not saved', { exact: true })).toBeHidden();
  expect(readFileSync(target, 'utf8')).toBe(shop.replace("'Ann'", "'Ann''s'"));
  expect(readFileSync(path, 'utf8')).toBe(shop);
  await page.getByRole('button', { name: 'Close', exact: true }).click();
  await expect(page.getByRole('heading', { name: 'Connections' })).toBeVisible();
});

test('a query on a file says what works in another way', async ({ page, app }) => {
  const path = join(app.directory, 'shop.sql');
  writeFileSync(path, shop);
  await open(page, path);
  await write(page, 'SELECT SUM(credit) / 2 FROM people');
  await page.keyboard.press('ControlOrMeta+Enter');
  await expect(page.getByText('As SQLite does it: /, SUM')).toBeVisible();
  await write(page, 'CREATE TABLE more (id int PRIMARY KEY)');
  await page.keyboard.press('ControlOrMeta+Enter');
  const side = page.getByRole('navigation');
  await expect(side.getByTitle('more', { exact: true })).toBeVisible();
  await side.getByTitle('orders', { exact: true }).click({ button: 'right' });
  await page.getByRole('menuitem', { name: 'Drop' }).click();
  await page.getByRole('dialog').getByRole('button', { name: 'Drop' }).click();
  await expect(side.getByTitle('orders', { exact: true })).toBeHidden();

  // Closing asks, because all of this is only here.
  await page.getByRole('button', { name: 'Close', exact: true }).click();
  const dialog = page.getByRole('dialog');
  await expect(dialog.getByText('shop.sql: changes that are in no file')).toBeVisible();
  await dialog.getByRole('button', { name: 'Cancel' }).click();
  const target = join(app.directory, 'new.sql');
  await chooses(page, 'export', target);
  await page.getByRole('button', { name: 'Save as' }).click();
  await expect(dialog.getByText('shop.orders: dropped')).toBeVisible();
  await dialog.getByRole('button', { name: 'Save as' }).click();
  await dialog.getByRole('button', { name: 'OK' }).click();
  const saved = readFileSync(target, 'utf8');
  expect(saved).toContain('CREATE TABLE more (id int PRIMARY KEY);');
  expect(saved).not.toContain('orders');
});

test('a file that is no dump says why', async ({ page, app }) => {
  const path = join(app.directory, 'broken.sql');
  writeFileSync(path, 'CREATE TABLE a (b int); INSERT INTO a VALUES (1');
  await chooses(page, 'dump', path);
  await page.getByRole('button', { name: 'Open .sql file' }).click();
  const dialog = page.getByRole('dialog');
  await expect(dialog.getByText('The file ends in the middle of a row')).toBeVisible();
  await dialog.getByRole('button', { name: 'OK' }).click();
  await expect(page.getByRole('heading', { name: 'Connections' })).toBeVisible();
  expect(existsSync(join(app.directory, 'store', 'copies'))).toBe(true);
});

test('a file that is dropped on the window opens', async ({ page, app }) => {
  const path = join(app.directory, 'shop.sql');
  writeFileSync(path, shop);
  const answer = await page.request.post(`${app.origin}/call/choose-dump`, { data: { path } });
  const { value } = await answer.json();
  const notices = [
    { event: 'drag', over: true },
    { event: 'file', ...value },
  ];
  await page.route('**/call/notice', async (route) => {
    const next = notices.shift();
    await (next ? route.fulfill({ json: { value: next } }) : route.continue());
  });
  await page.reload();
  await expect(page.getByText('MySQL file, SQLite copy')).toBeVisible();
  await openTable(page, 'orders');
  await expect.poll(() => cells(page)).toEqual([['5', '1']]);
  await expect(page.locator('.dropping')).toHaveCount(0);
});
