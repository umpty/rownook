# Architecture

## Context

rownook is a program with windows. It talks to:

- database servers, directly over TCP, a socket or a named pipe, or through the `ssh` program of the system;
- files of SQLite;
- the store for passwords of the system;
- the clipboard, and its own directory for the user.

It connects to nothing that was not asked for.

## Components

| Component | Responsible for | May depend on |
|---|---|---|
| `crates/rownook-core` | Everything but windows. `commands` is its only door for a window | The databases, `ssh` |
| `wire/` | The protocols, encryption and signing in | `tunnel` |
| `sql/` | Writing values into SQL, splitting a text, and what a statement would do | Nothing |
| `catalog/`, `browse`, `edit` | Tables, pages of rows, and changes | `session`, `sql/` |
| `export`, `import`, `csv`, `job` | Files out of a database and into one, how far they are, and stopping them | `session`, `catalog/`, `sql/` |
| `store` | The files of the user | Nothing |
| `crates/rownook` | Windows, menu, dialogs, clipboard, passwords, and the questions of `ssh` | The core, Tauri |
| `ui/` | What is seen. It reaches the core through `core.ts` | The core, by its commands |

`Session` is one connection of whatever kind. A new engine is a session, a catalogue and a few lines where the dialects differ. The compiler names these places.

## Concurrency

The core is asynchronous, on Tokio. A session does one statement at a time, and others wait for it. Rows go through a channel that holds a few blocks, so a slow reader slows the server down and not the memory up. SQLite blocks, so each file has a thread.

When somebody no longer waits for a statement, its connection is closed. The rest of the answer would otherwise be read as the answer to the next one.

## Data

In the directory of the user, readable by its owner only. Each file has a version, and one from a newer version is an error and stays as it is. Files are replaced in one step.

| File | Holds |
|---|---|
| `connections.json` | Connections without passwords |
| `favourites.json` | Queries that were kept |
| `history.jsonl` | The last 5,000 statements, one per line. In those that mention a password, texts are replaced |
| `draft-<connection>.json` | The texts in open tabs |

Passwords are in the store of the system under `io.github.umpty.rownook` and the number of the connection.

## Flows

**Looking.** `browse` reads what the table is made of and chooses how pages are found: from the last key on, or by counting where a value is not compared the way it is sorted, such as an `ENUM`. Rows get a number that stays the same while pages are added at both ends. Beyond 200,000 rows the far end is let go. Long values come with their first 1,000 characters and the answer to whether there is more.

**Changing.** The page collects changes and sends them for a plan: the statements, the rows that go along, the triggers. When somebody agrees, the core opens a transaction, reads each row again with a lock, compares it with the bytes that were shown, runs the statement, checks that it changed one row, and reads the result. Then it commits. A value that the server stored differently is reported.

**Running.** A text is split where the programs of the databases split it, with `DELIMITER` and the bodies of procedures. Each statement is looked at first: what it does decides whether it asks, and whether a result may be cut off by stopping it. A statement that could change something is read to its end, because stopping would undo it.

**Looking in a transaction.** PostgreSQL throws a whole transaction away when one of its statements fails or is stopped. A statement that only reads gets a savepoint there, so that a typing mistake costs nothing that was changed before.

**Exporting and importing.** Both have a connection of their own. An export reads everything in one transaction with a consistent snapshot, writes beside the final place and renames at the end. The result of a query is the exception: it runs again in its tab, because variables and an open transaction are only there. An import reads the file in pieces, so its size does not matter.

**Stopping.** A second connection says `KILL QUERY`, or sends the order of the protocol to PostgreSQL. If the server does not end the statement in five seconds, the connection is closed. In MySQL the order can arrive after the end of its statement, so the next one first sends a statement that does nothing and catches it.

**After a sleep.** A connection that was quiet for twenty seconds is asked for a sign of life before it is used, and replaced when there is none. For a query tab the result then says that variables and temporary tables are gone. An open transaction that was lost is an error and never silent.

**SSH.** `ssh -W` carries the connection over its input and output, so no port is open that others could use. Its questions come back through `SSH_ASKPASS`: `ssh` starts rownook once more, and that process hands the question over a socket that only the user can reach.

## Threats

| Asset | Entry point | Trust boundary | Threat | Defence |
|---|---|---|---|---|
| Data in the database | The program itself | What is shown and what is sent | More changes than were seen | See Changing |
| Passwords | The road to the server | A network | Somebody in between | TLS with a certificate that is verified or trusted by fingerprint. Never without it unless it was chosen. A password in plain text only to a server that is known |
| Passwords | Files of the user | Other programs | Reading them | Only in the store of the system. The history holds no texts of such statements |
| This machine | A server | The answers of a stranger | Asking for a file (`LOAD DATA LOCAL`), endless or broken packets | The file is refused. Lengths and counts are limited and checked before they are used |
| This machine | Names and values | The page | Running as code | Text nodes, trusted types, a policy without inline code, no other address. One command, and no navigation |
| The eye of the user | Names and values | The page | Looking like something else | Signs for characters that cannot be seen or that turn the direction |
| Files of the user | The page | One command | Reading or replacing a file that nobody chose | The page never names a file. The dialog gives it a word that stands for one |
| This machine | A connection somebody else made | The arguments of `ssh` | An option in place of a host | Names that start with a dash are refused, and arguments are a list |
| The answers for SSH | The socket for questions | Other users | Asking the user for a password | A directory for the user only, and a random token |

Out of scope: a program that already runs as the same user, and the server itself, which sees everything that is sent to it.

## Constraints

macOS 13 and newer, Windows 10 and newer, Linux with WebKitGTK 4.1.

| Budget | Target | Measured by |
|---|---|---|
| From start to a usable window | under 1 s | `live/drive.mjs` |
| Opening a table of a million rows | under 500 ms | `live/drive.mjs` |
| A frame while scrolling, median | under 17 ms | `live/drive.mjs` |
| Going to the last of a million rows | under 1 s | `live/drive.mjs` |
| Memory at the start | under 200 MB with the web view | `live/drive.mjs` |
| Memory with a result of a million rows of twelve columns | under 600 MB | `live/drive.mjs` |
| Processor when idle for 20 s | under 0.2 s | `live/keys.mjs` |
| Package | under 15 MB | `make bundle` |

## Design tokens

`ui/src/tokens.css`. Controls are those of the browser, coloured by the tokens. One height for controls, one for rows, one for bars.
