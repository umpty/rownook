import { cells, connect, expect, expectAccessible, openTable, test } from './app.ts';

const shop = `
  CREATE TABLE customers (id INTEGER PRIMARY KEY, name TEXT NOT NULL, note TEXT, total NUMERIC);
  INSERT INTO customers VALUES (1, 'Ada', NULL, 12.5), (2, 'Bo', '', 9007199254740993), (3, 'Chris', 'NULL', -1);
  CREATE TABLE orders (id INTEGER PRIMARY KEY, customer INTEGER REFERENCES customers ON DELETE CASCADE);
  INSERT INTO orders VALUES (10, 1), (11, 1), (12, 3);
`;

test('NULL, an empty text and the word are three things', async ({ page, app }) => {
  await connect(page, app.database(shop));
  await openTable(page, 'customers');
  const note = page.locator('.grid-cell[data-column="2"]:visible');
  await expect(note.nth(0)).toHaveAttribute('data-look', 'null');
  await expect(note.nth(1)).toHaveAttribute('data-look', 'empty');
  await expect(note.nth(2)).toHaveAttribute('data-look', 'plain');
  await expect(note.nth(2)).toHaveText('NULL');
  await expect(page.locator('.grid-cell[data-column="3"]:visible').nth(1)).toHaveText(
    '9007199254740993',
  );
});

test('a cell is changed only after somebody saw which row', async ({ page, app }) => {
  await connect(page, app.database(shop), 'Production');
  await expect(page.getByRole('main')).toHaveAttribute('data-environment', 'production');
  await openTable(page, 'customers');
  const grid = page.getByRole('grid', { name: 'customers' });
  await grid.focus();
  await page.keyboard.press('ArrowRight');
  await page.keyboard.press('Enter');
  await page.keyboard.type("Ada's");
  await page.keyboard.press('Enter');
  await expect(page.getByText('1 row changed, not saved')).toBeVisible();
  await page.keyboard.press('ControlOrMeta+s');
  const dialog = page.getByRole('dialog');
  await expect(dialog.getByRole('heading')).toHaveText('1 row in main.customers');
  await expect(dialog.getByText('Production')).toBeVisible();
  await expect(
    dialog.getByText(`UPDATE "main"."customers" SET "name" = 'Ada''s' WHERE "id" = 1`),
  ).toBeVisible();
  await expectAccessible(page);
  await dialog.getByRole('button', { name: 'Cancel' }).click();
  await expect(page.getByText('1 row changed, not saved')).toBeVisible();
  await page.keyboard.press('ControlOrMeta+s');
  await dialog.getByRole('button', { name: 'Save' }).click();
  await expect(page.getByText('1 row saved')).toBeVisible();
  await page.getByRole('button', { name: 'Reload' }).click();
  await expect.poll(async () => (await cells(page))[0]?.[1]).toBe("Ada's");
});

test('deleting names what goes along, and undo takes it back', async ({ page, app }) => {
  await connect(page, app.database(shop));
  await openTable(page, 'customers');
  const grid = page.getByRole('grid', { name: 'customers' });
  await grid.focus();
  await page.keyboard.press('Shift+ArrowDown');
  await page.keyboard.press('ControlOrMeta+Backspace');
  await expect(page.locator('.grid-row[data-state="deleted"]:visible')).toHaveCount(2);
  await page.keyboard.press('ControlOrMeta+z');
  await expect(page.locator('.grid-row[data-state="deleted"]:visible')).toHaveCount(0);
  await page.keyboard.press('ControlOrMeta+Shift+z');
  await page.keyboard.press('ControlOrMeta+s');
  const dialog = page.getByRole('dialog');
  await expect(dialog.getByText('CASCADE: 2 rows in main.orders')).toBeVisible();
  await expect(dialog.getByRole('button', { name: 'Cancel' })).toBeFocused();
  await dialog.getByRole('button', { name: 'Delete 2 rows' }).click();
  await expect(page.getByText('2 rows saved')).toBeVisible();
  await expect.poll(() => cells(page)).toEqual([['3', 'Chris', 'NULL', '-1']]);
  await openTable(page, 'orders');
  await expect.poll(() => cells(page)).toEqual([['12', '3']]);
});

test('a new row is filled in and kept', async ({ page, app }) => {
  await connect(page, app.database(shop));
  await openTable(page, 'customers');
  await page.getByRole('button', { name: 'Add row' }).click();
  await expect
    .poll(async () => (await cells(page))[0])
    .toEqual(['DEFAULT', 'DEFAULT', 'DEFAULT', 'DEFAULT']);
  await expect(page.locator('.grid-cell[data-typed="true"]:visible')).toHaveCount(0);
  await page.keyboard.type('Dana');
  await page.keyboard.press('Tab');
  await page.keyboard.type('new');
  await page.keyboard.press('Enter');
  await page.keyboard.press('ControlOrMeta+s');
  await page.getByRole('dialog').getByRole('button', { name: 'Save' }).click();
  await expect.poll(async () => (await cells(page)).at(-1)).toEqual(['4', 'Dana', 'new', 'NULL']);
});

test('filters, sorting and relations', async ({ page, app }) => {
  await connect(page, app.database(shop));
  await openTable(page, 'customers');
  await page.getByRole('columnheader', { name: 'name' }).click();
  await page.getByRole('columnheader', { name: 'name' }).click();
  await expect
    .poll(async () => (await cells(page)).map((row) => row[1]))
    .toEqual(['Chris', 'Bo', 'Ada']);
  await page.getByRole('grid').focus();
  await page.keyboard.press('ControlOrMeta+f');
  await page.keyboard.type('hri');
  await page.keyboard.press('Enter');
  await expect.poll(async () => (await cells(page)).map((row) => row[1])).toEqual(['Chris']);
  await page.getByLabel('Condition in SQL').fill('id > 100');
  await page.keyboard.press('Enter');
  await expect(page.getByText('No matching rows')).toBeVisible();
  await page.getByLabel('Condition in SQL').fill('nope >');
  await page.keyboard.press('Enter');
  await expect(page.locator('.status-text[data-trouble="true"]:visible')).toContainText(
    'syntax error',
  );
  await page.keyboard.press('Escape');
  await expect.poll(async () => (await cells(page)).length).toBe(3);
  await page.locator('.grid-cell[data-column="0"]:visible').first().click({ button: 'right' });
  await page.getByRole('menuitem', { name: 'Rows in orders (customer)' }).click();
  await expect.poll(() => cells(page)).toEqual([['12', '3']]);
});

test('text of a stranger stays text', async ({ page, app }) => {
  const bad = '<img src=x onerror=alert(1)><script>alert(2)</script>';
  const statements = `
    CREATE TABLE "${bad}" (id INTEGER PRIMARY KEY, "${bad}" TEXT DEFAULT '${bad}');
    INSERT INTO "${bad}" VALUES (1, '${bad}'), (2, char(8238) || 'gnp.exe'), (3, 'a' || char(10, 9, 0, 27) || 'b');
  `;
  await connect(page, app.database(statements));
  await openTable(page, bad);
  const shown = page.locator('.grid-cell[data-column="1"]:visible');
  await expect(shown.nth(0)).toHaveText(bad);
  await expect(shown.nth(1)).toHaveText('\u27e8U+202E\u27e9gnp.exe');
  await expect(shown.nth(2)).toHaveText('a\u21b5\u2409\u2400\u241bb');
  await shown.nth(0).click();
  await page.keyboard.press('Space');
  await expect(page.getByRole('dialog').getByRole('textbox')).toHaveValue(bad);
  await page.keyboard.press('Escape');
  await page.getByText('Structure', { exact: true }).click();
  await expect(page.getByRole('cell', { name: bad }).first()).toBeVisible();
  await expectAccessible(page);
  await expect(page.locator('img, script:not([type="module"])')).toHaveCount(0);
});

test('a long value is read in full before it is changed', async ({ page, app }) => {
  const statements = `
    CREATE TABLE long (id INTEGER PRIMARY KEY, t TEXT);
    INSERT INTO long VALUES (1, 'start' || replace(hex(zeroblob(5000)), '00', 'x') || char(13, 10) || 'end');
  `;
  await connect(page, app.database(statements));
  await openTable(page, 'long');
  await page.locator('.grid-cell[data-column="1"]:visible').dblclick();
  const area = page.getByRole('dialog').getByRole('textbox');
  await expect(area).toHaveValue(/^startx{5000}\nend$/);
  await page.getByRole('button', { name: 'Keep' }).click();
  await expect(page.getByText('not saved')).toBeHidden();
  await page.locator('.grid-cell[data-column="1"]:visible').dblclick();
  await area.evaluate((field) => {
    if (field instanceof HTMLTextAreaElement) {
      field.setSelectionRange(field.value.length, field.value.length);
    }
  });
  await area.pressSequentially('!');
  await page.getByRole('button', { name: 'Keep' }).click();
  await expect(page.getByText('not saved')).toBeVisible();
  await page.keyboard.press('ControlOrMeta+s');
  await page.getByRole('dialog').getByRole('button', { name: 'Save' }).click();
  await expect(page.getByText('1 row saved')).toBeVisible();
  await page.getByRole('button', { name: 'Query 1', exact: true }).click();
  await page
    .locator('.cm-content:visible')
    .pressSequentially('SELECT length(t), instr(t, char(13, 10)), substr(t, -4) FROM long');
  await page.keyboard.press('Escape');
  await page.keyboard.press('ControlOrMeta+Enter');
  await expect.poll(() => cells(page)).toEqual([['5011', '5006', 'end!']]);
});

test('goes through many rows and to the last one', async ({ page, app }) => {
  const statements = `
    CREATE TABLE many (id INTEGER PRIMARY KEY, t TEXT);
    WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < 50000)
    INSERT INTO many SELECT x, 'row ' || x FROM c;
  `;
  await connect(page, app.database(statements));
  let asked = 0;
  page.on('request', (request) => {
    asked += request.url().endsWith('/turn') ? 1 : 0;
  });
  await openTable(page, 'many');
  await page.waitForTimeout(500);
  expect(asked, 'only what can be seen is read').toBe(1);
  await page.getByRole('button', { name: 'Last' }).click();
  await expect.poll(async () => (await cells(page)).at(-1)?.[0]).toBe('50000');
  const grid = page.getByRole('grid', { name: 'many' });
  for (const start of [0, 0, 0]) {
    await grid.evaluate((element, top) => element.scrollTo(0, top), start);
    await page.waitForTimeout(150);
  }
  await expect
    .poll(async () => {
      const seen = (await cells(page)).map((row) => Number(row[0]));
      return seen.length > 5 && seen.every((id, at) => at === 0 || id === (seen[at - 1] ?? 0) + 1);
    })
    .toBe(true);
  await page.getByRole('button', { name: 'First' }).click();
  await expect.poll(async () => (await cells(page))[0]?.[0]).toBe('1');
  await page.getByRole('button', { name: 'Count' }).click();
  await expect(page.getByText('of 50,000')).toBeVisible();
});
