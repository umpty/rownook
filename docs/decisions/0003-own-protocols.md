# 3. The protocols of the servers are written here

Status: accepted

## Context

Large problems are imported and not written. For MySQL there are `mysql_async` and `sqlx`, and the libraries in C, which are under the GPL and the LGPL.

What this program promises depends on what these hide:

- the bytes that the server sent for a value, without a conversion;
- the state after each statement: an open transaction, whether a backslash escapes, more results;
- stopping a statement on the server in a way that never hits the next one;
- trust in one certificate by its fingerprint, which needs a verifier of our own;
- signing in to MariaDB with `parsec`.

## Decision

The core speaks the text protocol itself, in about 900 lines in `wire/`. Cryptography is not written: TLS is `rustls`, and hashes, keys and signatures come from maintained libraries. SQLite is the library of SQLite.

Values are written into the statement and not sent beside it as parameters. With parameters, MySQL answers in a binary format, and then the program and not the server decides how a decimal, a date or a zero date looks. `sql/quote.rs` is the only place that writes values. A property test shows that no text gets out of its quotes, and tests with servers write every value back and compare.

## Consequences

- Each server version has to be tested. CI does it with four generations of both.
- Compression, client certificates and `mysql_old_password` are missing.
