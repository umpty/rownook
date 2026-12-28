# Roadmap

Each milestone is a program someone can use. Milestones are finished in order.

## 0.1

Status: in progress

Adds:

- MySQL, MariaDB, PostgreSQL and SQLite: connections, browsing, filters, sorting, changes with a review, structure, queries, history, favourites.
- Export and import as SQL and CSV.
- SQL files that open as if they were a database, and are saved with only what was changed.

Leaves out:

- Changing the structure of tables other than with a query.
- Users and rights of a server.
- Changing the structure of a table in a SQL file.
- Certificates that prove who somebody is, Kerberos and LDAP.

Done when:

- The statements under Done in the [brief](brief.md) hold.

## 0.2

Status: not started

Adds:

- Changing columns, indexes and relations, with the statement shown before it runs.
- A look at what the server is doing, and at how it would run a query.
- Queries on a SQL file in a server that is there already, for its exact words.

Leaves out:

- Diagrams, synchronising two databases.

Done when:

- A column can be added, changed and removed on each engine, and the tests compare the table before and after.
