import { cells, connect, expect, expectAccessible, openTable, test, write } from './app.ts';

const shop = `
  CREATE TABLE a (id INTEGER PRIMARY KEY, n TEXT);
  INSERT INTO a VALUES (1, 'one'), (2, 'two');
`;

test('runs one statement or all of them', async ({ page, app }) => {
  await connect(page, app.database(shop));
  await write(page, "SELECT * FROM a; SELECT ';' AS x;");
  await page.getByRole('button', { name: 'Run all' }).click();
  await expect(page.getByRole('tab', { name: '1: 2 rows' })).toBeVisible();
  await expect.poll(() => cells(page)).toEqual([[';']]);
  await page.getByRole('tab', { name: '1: 2 rows' }).click();
  await expect
    .poll(() => cells(page))
    .toEqual([
      ['1', 'one'],
      ['2', 'two'],
    ]);
  await expectAccessible(page);
  await page.locator('.cm-content:visible').click();
  await page.keyboard.press('ControlOrMeta+Home');
  await page.keyboard.press('ControlOrMeta+Enter');
  await expect
    .poll(() => cells(page))
    .toEqual([
      ['1', 'one'],
      ['2', 'two'],
    ]);
  await expect(page.getByRole('tab', { name: '1: 2 rows' })).toBeHidden();
});

test('every row at once needs a second look', async ({ page, app }) => {
  await connect(page, app.database(shop));
  await write(page, 'DELETE FROM a;');
  await page.keyboard.press('ControlOrMeta+Enter');
  const dialog = page.getByRole('dialog');
  await expect(dialog.getByRole('heading')).toHaveText('Delete every row of a?');
  await expect(dialog.getByText('2 rows')).toBeVisible();
  await page.keyboard.press('Enter');
  await expect(page.getByText('Not run')).toBeVisible();
  await write(page, 'SELECT COUNT(*) FROM a;');
  await page.keyboard.press('ControlOrMeta+Enter');
  await expect.poll(() => cells(page)).toEqual([['2']]);
});

test('a statement with a hidden text is never run without a question', async ({ page, app }) => {
  await connect(page, app.database(shop));
  await write(page, "SELECT '***' AS x;");
  await page.keyboard.press('ControlOrMeta+Enter');
  const dialog = page.getByRole('dialog');
  await expect(dialog.getByRole('heading')).toHaveText('Run with a hidden text?');
  await page.keyboard.press('Enter');
  await expect(page.getByText('Not run')).toBeVisible();
});

test('an error keeps what came before and names what did not run', async ({ page, app }) => {
  await connect(page, app.database(shop));
  await write(page, 'SELECT 1; SELECT nope; SELECT 3;');
  await page.keyboard.press('ControlOrMeta+Shift+Enter');
  await expect(page.getByRole('alert')).toContainText('no such column: nope');
  await expect(page.getByText('Stopped here, 1 not run')).toBeVisible();
  await expect(page.getByRole('tab', { name: '1: 1 row' })).toBeVisible();
});

test('a statement without an end is stopped', async ({ page, app }) => {
  await connect(page, app.database(shop));
  await write(
    page,
    'WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c) SELECT COUNT(*) FROM c;',
  );
  const sent = page.waitForRequest(/\/call\/run$/);
  await page.keyboard.press('ControlOrMeta+Enter');
  await sent;
  await page.getByRole('button', { name: 'Stop' }).click();
  await expect(page.getByRole('alert')).toContainText('Stopped');
  await write(page, 'SELECT 5;');
  await page.keyboard.press('ControlOrMeta+Enter');
  await expect.poll(() => cells(page)).toEqual([['5']]);
});

test('an open transaction is seen and asked about', async ({ page, app }) => {
  await connect(page, app.database(shop));
  await write(page, "BEGIN; UPDATE a SET n = 'x' WHERE id = 1;");
  await page.keyboard.press('ControlOrMeta+Shift+Enter');
  await expect(page.getByText('Transaction open')).toBeVisible();
  await page.getByRole('button', { name: 'Close Query 1' }).click();
  await expect(page.getByRole('dialog')).toContainText('open transaction, will be rolled back');
  await page.getByRole('button', { name: 'Cancel' }).click();
  await page.getByRole('button', { name: 'Roll back' }).click();
  await expect(page.getByText('Transaction open')).toBeHidden();
});

test('texts, favourites and history are there again', async ({ page, app }) => {
  const file = app.database(shop);
  await page.getByText('SQLite', { exact: true }).click();
  await page.getByRole('textbox', { name: 'File', exact: true }).fill(file);
  await page.getByLabel('Name').fill('shop');
  await page.getByRole('button', { name: 'Save' }).click();
  await expect(page.getByRole('button', { name: 'shop' })).toBeVisible();
  await page.getByRole('button', { name: 'Connect', exact: true }).click();
  await write(page, "SELECT 'mine';");
  await page.keyboard.press('ControlOrMeta+Enter');
  await expect.poll(() => cells(page)).toEqual([['mine']]);
  await page.getByRole('button', { name: 'Keep' }).click();
  await page.getByRole('dialog').getByLabel('Name').fill('my query');
  await page.keyboard.press('Enter');
  await page.getByRole('button', { name: 'Disconnect' }).click();
  await page.getByRole('button', { name: 'shop' }).click();
  await page.getByRole('button', { name: 'Connect', exact: true }).click();
  await expect(page.locator('.cm-content:visible')).toHaveText("SELECT 'mine';");
  await page.getByRole('button', { name: 'Library' }).click();
  await page.getByRole('searchbox', { name: 'Search' }).fill('my qu');
  await expect(page.locator('.library-item')).toHaveCount(1);
  await expectAccessible(page);
  await page.locator('.library-item').click();
  await expect(page.locator('.cm-content:visible')).toContainText("SELECT 'mine';SELECT 'mine';", {
    useInnerText: false,
  });
});

test('keeping a query under a name that exists asks before it replaces', async ({ page, app }) => {
  await connect(page, app.database(shop));
  const keep = async (statement: string): Promise<void> => {
    await write(page, statement);
    await page.getByRole('button', { name: 'Keep' }).click();
    await page.getByRole('dialog').getByLabel('Name').fill('report');
    await page.keyboard.press('Enter');
  };
  await keep("SELECT 'first';");
  await page.getByRole('button', { name: 'Library' }).click();
  await expect(page.locator('.library-item')).toHaveCount(1);
  await page.keyboard.press('Escape');
  await keep("SELECT 'second';");
  const dialog = page.getByRole('dialog');
  await expect(dialog.getByRole('heading')).toHaveText('Replace report?');
  await page.keyboard.press('Escape');
  await page.getByRole('button', { name: 'Library' }).click();
  await expect(page.locator('.library-item')).toHaveCount(1);
  await expect(page.locator('.library-item')).toContainText("SELECT 'first';");
});

test('a closed tab comes back with its text by one key', async ({ page, app }) => {
  await connect(page, app.database(shop));
  await write(page, 'SELECT 42 AS never_run');
  await page.keyboard.press('ControlOrMeta+t');
  await page.getByRole('button', { name: 'Query 1', exact: true }).click();
  await page.keyboard.press('ControlOrMeta+w');
  await expect(page.getByRole('button', { name: 'Query 1', exact: true })).toBeHidden();
  await expect(page.locator('.cm-content:visible')).not.toContainText('never_run');
  await page.keyboard.press('ControlOrMeta+Shift+t');
  await expect(page.locator('.cm-content:visible')).toContainText('SELECT 42 AS never_run');
});

test('names of tables and columns are completed', async ({ page, app }) => {
  await connect(
    page,
    app.database('CREATE TABLE customers (id INTEGER PRIMARY KEY, birthday TEXT);'),
  );
  await page.locator('.cm-content:visible').pressSequentially('SELECT * FROM cust');
  await page.getByRole('option', { name: 'customers' }).click();
  await expect(page.locator('.cm-content:visible')).toHaveText('SELECT * FROM customers');
  await page.locator('.cm-content:visible').pressSequentially(' WHERE customers.bir');
  await expect(page.getByRole('option', { name: 'birthday' })).toBeVisible();
});

test('texts that come back late cover nothing', async ({ page, app }) => {
  const file = app.database(shop);
  await page.getByText('SQLite', { exact: true }).click();
  await page.getByRole('textbox', { name: 'File', exact: true }).fill(file);
  await page.getByLabel('Name').fill('shop');
  await page.getByRole('button', { name: 'Save' }).click();
  await expect(page.getByRole('button', { name: 'shop' })).toBeVisible();
  await page.getByRole('button', { name: 'Connect', exact: true }).click();
  await write(page, "SELECT 'mine';");
  await page.getByRole('button', { name: 'Disconnect' }).click();
  const { promise, resolve } = Promise.withResolvers<void>();
  await page.route(/\/call\/drafts$/, async (route) => {
    await promise;
    await route.continue();
  });
  await page.getByRole('button', { name: 'Connect', exact: true }).click();
  await openTable(page, 'a');
  resolve();
  await expect(page.getByRole('button', { name: 'Query 1', exact: true })).toBeVisible();
  await expect(page.getByRole('grid', { name: 'a' })).toBeVisible();
});
