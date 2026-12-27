import { connect, expect, expectAccessible, openTable, test } from './app.ts';

const many = `
  CREATE TABLE long_enough (id INTEGER PRIMARY KEY, n TEXT);
  WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < 5000)
  INSERT INTO long_enough SELECT x, 'n' || x FROM c;
`;

test('a file that is none opens nothing', async ({ page, app }) => {
  await page.getByText('SQLite', { exact: true }).click();
  await page
    .getByRole('textbox', { name: 'File', exact: true })
    .fill(`${app.directory}/missing.sqlite`);
  await page.getByRole('button', { name: 'Connect', exact: true }).click();
  await expect(page.getByRole('dialog')).toContainText('missing.sqlite');
  await page.keyboard.press('Escape');
  await expect(page.getByRole('heading', { name: 'New connection' })).toBeVisible();
});

test('what nobody typed follows the engine', async ({ page }) => {
  await page.getByText('PostgreSQL', { exact: true }).click();
  await expect(page.getByLabel('Port')).toHaveValue('5432');
  await expect(page.getByLabel('User')).toHaveValue('postgres');
  await page.getByLabel('User').fill('someone');
  await page.getByText('MySQL, MariaDB', { exact: true }).click();
  await expect(page.getByLabel('Port')).toHaveValue('3306');
  await expect(page.getByLabel('User')).toHaveValue('someone');
});

test('saves, finds and deletes a connection', async ({ page, app }) => {
  await expectAccessible(page);
  await page.getByLabel('Name').fill('far away');
  await page.getByText('SSH', { exact: true }).click();
  await page.getByLabel('SSH host').fill('bastion');
  await page.getByLabel('Password').fill('marker');
  await page.getByText('Staging', { exact: true }).click();
  await page.getByText('More').click();
  await expectAccessible(page);
  await page.getByRole('button', { name: 'Save' }).click();
  await expect(page.getByRole('button', { name: 'far away Staging' })).toBeVisible();
  await page.goto(app.origin);
  await expect(page.getByLabel('SSH host')).toHaveValue('bastion');
  await expect(page.getByLabel('Password')).toHaveValue('');
  await page.getByRole('button', { name: 'Delete' }).click();
  await page.getByRole('dialog').getByRole('button', { name: 'Delete' }).click();
  await expect(page.getByRole('button', { name: 'far away Staging' })).toBeHidden();
});

for (const [width, height] of [
  [720, 480],
  [1024, 768],
  [1440, 900],
] as const) {
  test(`nothing sticks out at ${width} by ${height}`, async ({ page, app }) => {
    await page.setViewportSize({ width, height });
    const fits = () =>
      page.evaluate(() => {
        const { scrollWidth, scrollHeight } = document.documentElement;
        return scrollWidth <= innerWidth && scrollHeight <= innerHeight;
      });
    expect(await fits()).toBe(true);
    await connect(page, app.database('CREATE TABLE a (id INTEGER PRIMARY KEY);'));
    expect(await fits()).toBe(true);
    await expectAccessible(page);
  });
}

test('every action of a table can be reached in a narrow window', async ({ page, app }) => {
  await page.setViewportSize({ width: 720, height: 480 });
  await connect(page, app.database(many));
  await openTable(page, 'long_enough');
  for (const name of ['Count', 'First', 'Last', 'Add row', 'Export', 'Filter', 'Reload']) {
    const button = page.locator('.status:visible').getByRole('button', { name, exact: true });
    await expect(button).toBeInViewport({ ratio: 1 });
  }
});
