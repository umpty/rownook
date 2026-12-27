# 2. A core in Rust and an interface in the web view of the system

Status: accepted

## Context

The program runs on macOS, Linux and Windows. It shows tables with millions of rows and texts of strangers, and holds passwords. The desktop blueprint offers an interface drawn by Rust, or a web view with a core in Rust.

An interface drawn by Rust needs its own text input, input methods and accessibility. This program is made of text, fields and tables. A web view brings those, but draws slowly when a page is large, and runs whatever gets into it as code.

## Decision

The core is a Rust library that knows nothing of a window. It keeps all rows. The interface is TypeScript without a framework in the web view of the system, through Tauri. It holds elements only for the cells that can be seen, and asks for them in pieces of 200 rows.

The page has one command, `call`, and no other permission of Tauri. The names behind it are those in `commands.rs` and the few of the window in `main.rs`. The policy of the page allows no code but its own files, no other address, and no HTML from a text.

The question that decides it is the grid with a million rows. The live tests measure it on each system, and `docs/architecture.md` has the numbers.

## Consequences

- Three web views have to be tested. CI starts the package on each system.
- Every value crosses from the core to the page as JSON, so the page never gets more than it shows, and long values only in part.
- The page can be tested in an ordinary browser with the real core behind it.
