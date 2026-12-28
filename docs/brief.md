# Brief

| Field | Value |
|---|---|
| Size | product |
| Blueprint | [desktop-app.md](https://github.com/umpty/handbook/blob/main/blueprints/desktop-app.md) |
| Stack | rust, with web for the interface |
| Owner | ssl |

## Problem

Whoever develops software looks into its database many times a day: to look something up, to change a row, to run a query. The programs for it are paid, slow to start, or run on one system. And they make mistakes that cost data: a change that hits more rows than were shown, a number that loses digits on the way to the screen, a query on production that nobody can stop.

## Users

Developers who know SQL. They have a handful of databases, on their own machine, behind SSH and in production, and keep the program open all day.

## Prior art

Those that were used ran in a container with MySQL 8.4 and one table of awkward values: a `FLOAT` of 3.4028234e38, the largest `BIGINT UNSIGNED`, a number of twenty digits in JSON, an empty text beside `NULL` beside the text NULL, a zero date, and a text with a character that turns the reading direction around.

| Tool | Used or read | Gets right | Gets wrong | We take |
|---|---|---|---|---|
| DbGate, current image | Used | Many engines, on every system. Shows large integers in full | The float loses two digits. The number in JSON comes back as a text with quotes. The turned text looks like another file name. Asks for analytics at the first start | Names and sizes in the list of tables |
| Adminer 5 | Used | One small page, everything within reach, edits by key | The float loses two digits. The turned text is not marked. A page in a browser, with the password in its session | Going from a row to those that refer to it |
| Sequel Ace 6.1 | Read: its manual and its sixty most wanted issues | Fast and native. SSH, structure, one window for all | One system and one engine. Its users ask for: stopping a query, reading only, colours per connection, several results, a connection that survives sleep, a place for the text of a query after a restart | That list |
| TablePlus | Read: its public pages | Changes are collected and saved together, with the statements to look at | Paid, two tabs without a license | Collecting changes |
| DBeaver | Read: its public pages | Nearly every database | Java, slow to start and large | |

## What makes this one worth using

1. **A change hits the rows you see, and only those.** Each goes by a unique key, is compared with what was shown, and has to change exactly one row. Before that you see the statement, the rows of other tables that go along, and the triggers.
2. **A value is what the server has.** Every digit, every byte, and a difference between nothing, empty and the word NULL. The tests write each value back and let the server compare.
3. **Nothing hangs.** Every query runs on a connection of its own, stops on the server, and a result is read no further than you asked for.

## Stack

See [decisions/0002](decisions/0002-rust-core-and-web-view.md) and [decisions/0003](decisions/0003-own-protocols.md).

## Scope

In [roadmap.md](roadmap.md).

## Non goals

- Other databases than the four, and those that need a driver of their own.
- Diagrams, charts, reports, accounts, sharing.
- Backups. An export is one, but nobody should have to press a key for it.

## The worst faults

| Fault | Rule | Test |
|---|---|---|
| A change hits more rows than shown | By key only, compared, counted, in a transaction, with `sql_safe_updates` as a second guard | `a_change_hits_one_cell` in `tables.rs` and `postgres.rs`, `refuses_what_was_changed_by_somebody_else`, `names_everything_that_goes_along` |
| A change in a table without a key | Reading only. SQLite has a number for each row, which is shown and used | `a_table_without_a_key_is_only_read` |
| Showing a value changes it | Bytes as they came. A long one is read in full before it can be changed | `every_value_comes_back_exactly`, `a long value is read in full before it is changed` |
| A page loses or repeats rows | Pages go on from the last key, or count where a value cannot be compared | `pages_neither_lose_nor_repeat_rows`, for every type in both directions |
| A query cannot be stopped, or the order hits the next one | `KILL QUERY` on a second connection, and a late one is caught | `stops_a_statement_on_the_server`, `a_late_stop_hits_nobody`, `stops_a_statement_and_nothing_else` |
| A statement changes a whole table | It asks, with the number of rows | `finds_changes_of_every_row`, `every row at once needs a second look` |
| A password in a file | The store of the system, or asking | `a_password_is_in_no_file`, and the live tests on each system |
| A connection that is not encrypted, unseen | Refused, unless it was chosen. The bar says it in words | `says_whom_it_talks_to`, `signs_in_and_says_whom_it_talks_to` |
| A value runs as code | Text nodes only, a strict policy, one command | `text of a stranger stays text`, and the live tests on each system |
| Saving a SQL file loses or changes something nobody touched | What was not changed is copied byte for byte, changed cells are read back, and the new file is read and counted before it gets its name | `real_dumps_keep_every_byte`, `only_what_changed_differs`, `a_changed_file_is_what_a_server_makes_of_it`, `a_changed_file_is_what_postgres_makes_of_it` |
| A SQL file runs something | Nothing in it is run, and a query can only read and change rows of the copy | `nothing_in_a_file_is_carried_out`, `nothing_reaches_beyond_the_copy` |
| A query on a SQL file answers in another way than the server | The bar says that it is a copy, and the result names what differs | `names_what_works_in_another_way` |
| An export is not complete | One moment for all tables, a file gets its name when everything is in it, and what is left out is named | `a_database_comes_back_equal`, `a_schema_comes_back_equal`, `works_with_the_programs_of_the_servers`, `an_export_names_what_it_leaves_out`, `an_export_of_something_else_leaves_no_file` |

## Updates

By the next package, see the README. The files have a version. One from a newer program is left alone.

## Budgets

In [architecture.md](architecture.md#constraints).

## Entry points

In [architecture.md](architecture.md#threats).

## Deviations

- Packages are signed ad hoc or not at all, as the blueprint says for the time before there is an identity. On macOS a new version is a new program for the Keychain, which then asks once for each password.

## Done

- A person used it for a day in place of another program, on MySQL and on MariaDB, directly and through SSH.
- Every test under the worst faults passes with each generation of server in CI, and fails when the rule is taken out.
- The live tests pass on macOS, Linux and Windows with the packages.
- A database that was exported and imported again is equal to the first one, table by table.
- The budgets hold.
