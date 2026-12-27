import { rmSync, writeFileSync } from 'node:fs';
import { DatabaseSync } from 'node:sqlite';

/** A file with a table of a million rows, twelve columns wide. */
export function makeMany(path) {
  rmSync(path, { force: true });
  writeFileSync(path, '');
  const file = new DatabaseSync(path);
  file.exec(`
    CREATE TABLE many (id INTEGER PRIMARY KEY, name TEXT, city TEXT, amount NUMERIC, note TEXT, a INTEGER, b INTEGER,
      c TEXT, d REAL, e TEXT, f BLOB, g TEXT);
    WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < 1000000)
    INSERT INTO many SELECT x, 'Name ' || x, 'City ' || x % 977, x / 100.0, 'A note about row ' || x, x * 7, x % 13,
      hex(x * 7919), x / 3.0, NULL, zeroblob(8), 'end of ' || x FROM c;
  `);
  file.close();
}
