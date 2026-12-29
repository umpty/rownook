<img src=".github/logo.svg" width="72" height="72" alt="">

# rownook

Browses, edits and queries MySQL, MariaDB, SQLite and PostgreSQL databases.

See the [roadmap](docs/roadmap.md).

## Install and update

| System | Package | |
|---|---|---|
| macOS 13 or newer | `.dmg` | Drag rownook to Applications |
| Windows 10 or newer | `-setup.exe` | For your account only, no administrator needed |
| Linux | `.deb` or `.AppImage` | `sudo apt install ./rownook-*.deb` |

An update is the next package, installed the same way. Connections, history and texts stay.

The packages are not signed by Apple or Microsoft. macOS refuses the first start of a file from a browser: open System Settings, Privacy & Security, and click Open Anyway. Windows shows a warning: click More info, then Run anyway.

## Usage

Fill in a connection and press return.

- **Address, socket or SSH.** SSH runs the `ssh` of your system, so its keys, agent, configuration and known hosts work as they do in a terminal. No port is opened on your machine. The passphrase of a key and the password of SSH are asked for once, and forgotten when you disconnect.
- **Encryption** is required, unless the server is on your own machine or behind SSH. A certificate that nobody vouches for is shown with its fingerprint, and you can trust that one. Without encryption, a server that nobody vouches for gets the password neither in plain text nor sealed with a key that it sends. The bar at the top always says how the connection is protected.
- **PostgreSQL** shows one database at a time, with its schemas in the list. Without a name it is the database of the user.
- **Read only** refuses every statement that could change something, and the tables cannot be changed. The bar says so.
- **Environment** colours the bar: red for production. There, every change asks once more.
- **Passwords** go to the Keychain, the Credential Manager or the Secret Service. When there is none, rownook asks each time. They are never in a file.

### Tables

| Keys | |
|---|---|
| Arrows, Page, Home, End | Move. With shift, choose rows |
| Return, or typing | Change a cell. Return keeps it, Tab goes on, Escape leaves it |
| Space | Open the whole value |
| Ctrl F | Filter by columns, or by a condition in SQL |
| Ctrl I | Add a row |
| Ctrl Backspace | Delete rows |
| Ctrl Z, Ctrl Shift Z | Undo, redo |
| Ctrl S | Look at the changes and save them |
| Ctrl C | Copy. The menu has INSERT, CSV and JSON |

A Mac has ⌘ in place of Ctrl.

A click on a column sorts by it, with shift by several. The menu of a cell goes to the rows it refers to, and to those that refer to it.

What you change stays yours until you save. Then you see every statement, the key of each row, and what goes along: rows that a foreign key deletes in other tables, followed from table to table, and triggers. What cannot be counted is named. MySQL and MariaDB show no table that the user may not read, so rows there are not named. Each statement goes by a unique key, is refused when somebody else changed the row in the meantime, and has to change exactly one row. If one fails, none is kept. Quitting or closing a window asks every time while something is not saved, also a value that is still being typed. A table without a unique key can only be read. So is a row that a `TIMESTAMP` in its key cannot name, because the hour comes twice in the time zone of MySQL or MariaDB.

Values are shown as the server has them, with every digit. `NULL`, an empty text and the text NULL look different, and characters that cannot be seen get a sign.

### Queries

| Keys | |
|---|---|
| Ctrl Return | Run what is selected, or the statement at the cursor |
| Ctrl Shift Return | Run all statements |
| Ctrl . | Stop, on the server too |
| Ctrl T, Ctrl W | New tab, close tab |
| Ctrl Shift T | Bring back the last closed tab |
| Ctrl P | Find a table |

`UPDATE` and `DELETE` without a condition and `TRUNCATE` ask first and say how many rows it is about. `DROP` asks first too. The same holds inside `EXPLAIN ANALYZE`, `ANALYZE`, `SET STATEMENT` and `WITH`, and for an `EXPLAIN ANALYZE` that cannot be read. `DO`, `MERGE`, `COPY (DELETE ...)` and compound blocks are not looked into. **Keep** saves a query, and **Library** lists those you kept and those you ran. A tab has a connection of its own, and shows when a transaction is open. Texts are saved while you write, exactly as written, in a file that only you can read: a password in an open tab is in that file. In the history, the password itself is kept as `'***'`, and nothing else: only where a statement that sets a password puts it, such as after `IDENTIFIED BY` or `PASSWORD` in `CREATE USER`, `ALTER USER`, `CREATE ROLE`, `SET PASSWORD` and `GRANT`, in the options of a server or user mapping, after `MASTER_PASSWORD`, in the address of a subscription or a federated table, and in the brackets of `PASSWORD()` and `dblink_connect()`. A problem of such a statement is kept only by its code. A statement with a typing error is kept as written. The first start of a version that hides more cleans an older history once, sets the lines that changed aside in a file that only you can read, and the Library says so, with Undo and Remove the copy. A statement from the history with a hidden text asks before it runs.

### SQL files

Drop a `.sql` file on the window, or press Ctrl O. It opens as if it were a database, without a server: tables, structure, relations, filters, sorting, changes and queries. Files of MySQL, MariaDB, PostgreSQL and SQLite work, also packed as `.sql.gz` or `.zip`.

- **The file stays as it is.** Changes are kept beside it, and **Save as** writes a new file, after you saw all of them. Every byte you did not change is the same there: comments, settings, views, triggers, routines and their order.
- **Values stay exact**, and one that the server would refuse is refused here. So are rows that break a unique key or a relation.
- **Queries run on a copy in SQLite.** Not every function of a server is there. When a statement uses something that can answer in another way than the server would, the result names it. Text is in the order that the file names. A dump of PostgreSQL names none, so there it is in the order of letters.
- **Nothing in the file runs.** Views, triggers and routines are kept and not used. **Notes** says what the file has of that kind.
- `CREATE TABLE` in a query adds a table, and the menu of a table drops it. The structure of a table that is there cannot be changed.

The copy needs about as much room on the disk as the file, is readable by you only, and is gone when you close it. A file with a character set other than UTF-8 and latin1 shows such texts as bytes.

### Export and import

The menu beside the name of the database exports and imports. A right click on a table does it for that table.

- **A database** goes out as SQL with tables, rows, indexes, relations, triggers, views, procedures and functions. `mysql`, `mariadb`, `psql` and `sqlite3` read it too. The rows are those of one moment. What cannot be in the file is named at the end. Users and rights never are.
- **Rows** of a table with its filters, or of a query, go out as CSV, TSV, JSON or SQL, all of them and not only those that were loaded.
- **SQL files** come in statement by statement, also those of `mysqldump`, `mariadb-dump` and `pg_dump`. When one fails, you see its line, and what ran before it stays unless the file has a transaction around it.
- **CSV files** come in all or nothing. You choose the column for each field.

A name that ends in `.gz` is packed, and packed files are read. A file has its name only once it is complete.

## Files

Connections, history and texts are readable by you only, in `~/Library/Application Support/io.github.umpty.rownook`, `%APPDATA%\io.github.umpty.rownook` or `~/.local/share/io.github.umpty.rownook`.

rownook connects to your databases and to nothing else.

## Servers

| | Tested with | |
|---|---|---|
| MySQL | 5.7 to 9 | 5.7 is not encrypted, because it only knows ways to encrypt that are no longer safe |
| MariaDB | 10.6 to 12 | |
| PostgreSQL | 13 to 18 | Older ones are refused |
| SQLite | 3 | Files without a password |

Certificates that prove who you are, Kerberos and LDAP are not supported.

## Development

```sh
make check
```

See [CONTRIBUTING.md](CONTRIBUTING.md).

## License

[MIT](LICENSE)
