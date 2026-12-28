//! Goes through a dump once, statement by statement, and tells what it finds and where. Nothing of it is run.

use super::define::{Definition, Later, Reader};
use super::tokens::{Mark, Tokens};
use super::value::{Charset, Stored, Writing};
use crate::catalog::Table;
use crate::session::{Engine, Problem, Result};
use crate::sql::lexer::Token;
use crate::sql::quote::Dialect;
use crate::sql::split::Blocks;
use crate::value::Kind;
use std::io::Read;

/// A definition is never this long, so the rest of a longer statement is not looked at.
const LONGEST_DEFINITION: usize = 1 << 24;

/// What a file can define beside tables.
pub(super) const KINDS: [&str; 5] = ["view", "trigger", "procedure", "function", "event"];

/// Where the rows of a statement stand, and how they are written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Block {
    /// The whole statement, with the line end after it.
    pub start: u64,
    pub end: u64,
    /// The columns in the order of the values.
    pub columns: Vec<usize>,
    pub writing: Writing,
    /// The rows stand one per line after a `COPY`.
    pub is_copy: bool,
}

/// Takes in what is found.
pub(super) trait Visitor {
    fn table(&mut self, definition: Definition, start: u64, end: u64) -> Result<()>;
    fn later(&mut self, schema: &str, name: &str, later: Later) -> Result<()>;
    /// A view, a trigger or a routine, which is never run.
    fn other(&mut self, kind: &str, schema: &str, name: &str) -> Result<()>;
    fn find(&self, schema: &str, name: &str) -> Option<&Table>;
    /// One row, by the block that comes with `end_of_rows`.
    fn row(
        &mut self,
        schema: &str,
        name: &str,
        columns: &[usize],
        values: Vec<Stored>,
        at: (u64, u64),
    ) -> Result<()>;
    fn end_of_rows(&mut self, schema: &str, name: &str, block: Block) -> Result<()>;
    /// A statement that makes no sense without the table.
    fn concerns(&mut self, schema: &str, name: &str, start: u64, end: u64) -> Result<()>;
    fn dropped(&mut self, schema: &str, name: &str) -> Result<()>;
    /// The place of the number that a sequence goes on from.
    fn counter(&mut self, sequence: String, start: u64, end: u64) -> Result<()>;
    /// Something that is not understood and stays as it is.
    fn remark(&mut self, text: String) -> Result<()>;
    /// How far the reading is. An error stops it.
    fn progress(&mut self, place: u64) -> Result<()>;
}

pub(super) struct Script<R> {
    tokens: Tokens<R>,
    engine: Engine,
    schema: String,
    writing: Writing,
    /// What `writing.escapes` was before the file changed it.
    escapes_before: bool,
    /// What ends a statement of `MySQL` now.
    delimiter: Vec<u8>,
}

/// Words that one kind of server has and the others do not, and how much they say.
const SIGNS: [(Engine, &[(&str, u32)]); 3] = [
    (
        Engine::MySql,
        &[
            ("engine=", 8),
            ("auto_increment", 8),
            ("/*!", 8),
            ("unlock tables", 8),
            ("sql_mode", 6),
            ("set names", 5),
            ("`", 5),
        ],
    ),
    (
        Engine::Postgres,
        &[
            ("\ncopy ", 8),
            ("set client_encoding", 8),
            ("language plpgsql", 8),
            ("\n\\restrict ", 8),
            ("\n\\c ", 6),
            ("search_path", 6),
            ("pg_catalog.", 6),
            ("character varying", 5),
            ("timestamp with", 5),
            ("bytea", 5),
            (" serial", 4),
            ("::", 1),
        ],
    ),
    (
        Engine::Sqlite,
        &[
            ("pragma foreign_keys", 8),
            ("sqlite_sequence", 8),
            ("autoincrement", 8),
            ("without rowid", 6),
            ("create table [", 5),
            ("begin transaction;", 3),
        ],
    ),
];

/// Which server a file is for. Most programs write their name into the first lines.
pub(super) fn engine_of(start: &[u8]) -> Engine {
    let text = String::from_utf8_lossy(&start[..start.len().min(1 << 16)]).to_lowercase();
    // A name in the data says nothing.
    let head = ["create table", "insert into"]
        .iter()
        .filter_map(|word| text.find(word))
        .min()
        .unwrap_or(text.len());
    let first = &text[..head];
    let mut best = (Engine::MySql, 0);
    for (engine, signs) in SIGNS {
        let name = match engine {
            Engine::Postgres => "postgres",
            Engine::Sqlite => "sqlite",
            _ => "mysql",
        };
        let named = if first.contains(name) { 6 } else { 0 };
        let found = signs.iter().filter(|(sign, _)| text.contains(sign));
        let score = named + found.map(|(_, weight)| weight).sum::<u32>();
        if score > best.1 {
            best = (engine, score);
        }
    }
    let is_mariadb = first.contains("mariadb") || first.contains("enable the sandbox mode");
    if best.0 == Engine::MySql && is_mariadb {
        return Engine::MariaDb;
    }
    best.0
}

/// The schema that names without one belong to, as far as the first lines say it.
pub(super) fn schema_of(engine: Engine, start: &[u8]) -> String {
    let text = String::from_utf8_lossy(start);
    let named = text
        .lines()
        .take(40)
        .filter(|line| line.starts_with(['-', '#']))
        .find_map(|line| line.split_once("Database:"))
        .map(|(_, name)| name.trim().trim_matches('`'));
    match (engine, named) {
        (Engine::Postgres, _) => "public",
        (Engine::MySql | Engine::MariaDb, Some(name)) if !name.is_empty() => name,
        _ => "main",
    }
    .to_owned()
}

impl<R: Read> Script<R> {
    pub(super) fn new(input: R, engine: Engine, schema: &str) -> Self {
        let writing = Writing {
            engine,
            escapes: engine.is_mysql(),
            charset: Charset::Utf8,
        };
        Self {
            tokens: Tokens::new(input, dialect(writing)),
            engine,
            schema: schema.to_owned(),
            writing,
            escapes_before: writing.escapes,
            delimiter: b";".to_vec(),
        }
    }

    pub(super) fn read(&mut self, to: &mut impl Visitor) -> Result<()> {
        self.tokens.skip_mark()?;
        while let Some(mut first) = self.tokens.next()? {
            let start = first.start;
            to.progress(start)?;
            self.tokens.keep(start);
            while first.token == Token::Executed {
                let Some(next) = self.tokens.next()? else {
                    return Ok(());
                };
                first = next;
            }
            self.statement(start, first, to)?;
            self.tokens.let_go();
        }
        Ok(())
    }

    /// How texts are written at the end of the file, and the schema that names belong to there.
    pub(super) fn end(&self) -> (Writing, String) {
        (self.writing, self.schema.clone())
    }

    /// The next piece that means something to a server.
    fn next(&mut self) -> Result<Option<Mark>> {
        loop {
            match self.tokens.next()? {
                Some(mark) if mark.token == Token::Executed => {}
                found => return Ok(found),
            }
        }
    }

    /// Whether the statement ends with this piece, and how much of the piece is before the end.
    fn ends(&mut self, mark: Mark) -> Result<Option<usize>> {
        if self.delimiter == b";" {
            return Ok(self.tokens.is_symbol(mark, b';').then_some(0));
        }
        if matches!(mark.token, Token::Text | Token::Name | Token::Executed) {
            return Ok(None);
        }
        if self.delimiter.starts_with(self.tokens.bytes(mark))
            && self.tokens.starts_with(mark.start, &self.delimiter)?
        {
            return Ok(Some(0));
        }
        // A mark such as $$ can stick to the word before it.
        let bytes = self.tokens.bytes(mark);
        Ok(bytes
            .windows(self.delimiter.len())
            .position(|window| window == self.delimiter))
    }

    /// Goes to the end of the statement. Returns where it ends without the mark, and with it and the end of the line.
    fn finish(&mut self, mark: Option<Mark>) -> Result<(u64, u64)> {
        let mut blocks = Blocks::default();
        let mut last = self.tokens.place();
        let mut mark = mark;
        let mut is_short = true;
        while let Some(now) = mark {
            let ends = self.ends(now)?;
            if let Some(before) = ends.filter(|_| blocks.depth == 0 || self.engine.is_mysql()) {
                let end = now.start + before as u64;
                self.tokens.go_to(end + self.delimiter.len() as u64);
                self.tokens.skip_line_end()?;
                return Ok((if before > 0 { end } else { last }, self.tokens.place()));
            }
            if now.token == Token::Word && !self.engine.is_mysql() {
                let word = String::from_utf8_lossy(self.tokens.bytes(now)).to_ascii_uppercase();
                blocks.word(&word, self.engine);
            } else {
                blocks.after_end = false;
            }
            last = now.end;
            if is_short && self.tokens.kept().len() > LONGEST_DEFINITION {
                is_short = false;
                self.tokens.let_go();
            }
            mark = self.tokens.next()?;
        }
        Ok((last, self.tokens.place()))
    }

    /// The text of the statement that began at `first`, to its end.
    fn whole(&mut self, first: Mark) -> Result<(String, u64)> {
        let (end, after) = self.finish(Some(first))?;
        Ok((self.tokens.text(first.start, end), after))
    }

    fn statement(&mut self, start: u64, first: Mark, to: &mut impl Visitor) -> Result<()> {
        if self.engine.is_mysql() && self.tokens.is(first, "delimiter") {
            let line = self.tokens.line()?;
            self.delimiter = line.trim_ascii().to_vec();
            if self.delimiter.is_empty() {
                self.delimiter.push(b';');
            }
            return Ok(());
        }
        if self.engine == Engine::Postgres && self.tokens.is_symbol(first, b'\\') {
            return self.tokens.line().map(drop);
        }
        let word = self
            .tokens
            .text(first.start, first.end)
            .to_ascii_uppercase();
        match word.as_str() {
            "INSERT" | "REPLACE" => self.insert(start, to),
            "COPY" => self.copy(first, to),
            "CREATE" | "ALTER" | "COMMENT" | "USE" | "SET" | "DROP" | "LOCK" | "GRANT"
            | "REVOKE" | "SELECT" | "UPDATE" | "DELETE" | "TRUNCATE" | "LOAD" => {
                let (text, after) = self.whole(first)?;
                if text.is_empty() {
                    return to.remark(format!("A {word} that is too long to look at"));
                }
                self.meaning(&word, &text, (start, first.start, after), to)
            }
            _ => self.finish(Some(first)).map(drop),
        }
    }

    fn placed(&self, name: (Option<String>, String)) -> (String, String) {
        (name.0.unwrap_or_else(|| self.schema.clone()), name.1)
    }

    /// What a statement says. It begins at the first place, its first word at the second, and it ends at the third.
    fn meaning(
        &mut self,
        word: &str,
        text: &str,
        (start, inner, end): (u64, u64, u64),
        to: &mut impl Visitor,
    ) -> Result<()> {
        let mut reader = Reader::new(self.tokens.dialect, text);
        match word {
            "USE" => {
                reader.take("use");
                if let Some((_, name)) = reader.table_name() {
                    self.schema = name;
                }
                return Ok(());
            }
            "SET" => {
                self.set(text);
                return Ok(());
            }
            "SELECT" => return counter(text, inner, to),
            "UPDATE" | "DELETE" | "TRUNCATE" | "LOAD" if !text.contains("sqlite_sequence") => {
                return to.remark(format!("{word} in the file is not carried out here"));
            }
            "CREATE" => self.create(text, (start, end), to)?,
            "ALTER" if reader.take("alter table") => {
                if let Some((name, all)) = reader.alter(&self.schema) {
                    let (schema, name) = self.placed(name);
                    for later in all {
                        let later = match later {
                            Later::Counts(column, _) => {
                                let mut reader = Reader::new(self.tokens.dialect, text);
                                Later::Counts(column, reader.sequence())
                            }
                            later => later,
                        };
                        to.later(&schema, &name, later)?;
                    }
                }
            }
            "COMMENT" if reader.take("comment on") => {
                if let Some((name, later)) = reader.comment() {
                    let (schema, name) = self.placed(name);
                    to.later(&schema, &name, later)?;
                }
            }
            "DROP" if reader.take("drop table") => {
                reader.take("if exists");
                if let Some(name) = reader.table_name() {
                    let (schema, name) = self.placed(name);
                    to.dropped(&schema, &name)?;
                }
            }
            _ => {}
        }
        if let Some(name) = target(word, Reader::new(self.tokens.dialect, text)) {
            let (schema, name) = self.placed(name);
            to.concerns(&schema, &name, start, end)?;
        }
        Ok(())
    }

    fn create(&mut self, text: &str, place: (u64, u64), to: &mut impl Visitor) -> Result<()> {
        let mut reader = Reader::new(self.tokens.dialect, text);
        reader.take("create");
        reader.take("or replace");
        for word in ["temporary", "temp", "unlogged", "global", "local"] {
            reader.take(word);
        }
        if reader.take("table") {
            return match reader.table(&self.schema) {
                // Its own notes, which it makes by itself.
                Some(definition)
                    if self.engine == Engine::Sqlite
                        && definition.table.name.starts_with("sqlite_") =>
                {
                    Ok(())
                }
                Some(definition) => to.table(definition, place.0, place.1),
                None => {
                    let start: String = text.chars().take(60).collect();
                    to.remark(format!("A table that was not understood: {start}"))
                }
            };
        }
        let unique = reader.take("unique");
        if reader.take("index") {
            if let Some((name, later)) = reader.index(unique) {
                let (schema, name) = self.placed(name);
                to.later(&schema, &name, later)?;
            }
            return Ok(());
        }
        if let Some(kind) = reader.first_of(&KINDS) {
            reader.take("if not exists");
            if let Some(name) = reader.table_name() {
                let (schema, name) = self.placed(name);
                to.other(kind, &schema, &name)?;
            }
        }
        Ok(())
    }

    /// Follows the settings that change how the texts after them are written.
    fn set(&mut self, text: &str) {
        let lower = text.to_lowercase();
        if self.engine.is_mysql() {
            if let Some((_, rest)) = lower.split_once("set names ") {
                let name: String = rest
                    .trim_start_matches([' ', '\'', '"'])
                    .chars()
                    .take_while(|letter| letter.is_ascii_alphanumeric() || *letter == '_')
                    .collect();
                // A variable brings back what was there before the file.
                if !name.is_empty() {
                    self.writing.charset = Charset::named(&name);
                }
            }
            if let Some((_, mode)) = lower
                .rsplit_once("sql_mode")
                .filter(|(_, rest)| rest.trim_start().starts_with(['=', ':']))
            {
                self.escapes_before = self.writing.escapes;
                self.writing.escapes = !mode.contains("no_backslash_escapes");
            } else if lower.replace(' ', "").contains("sql_mode=@") && !lower.contains("@@") {
                self.writing.escapes = self.escapes_before;
            }
        } else if self.engine == Engine::Postgres {
            if let Some((_, value)) = lower.split_once("client_encoding") {
                let name = value.trim_matches([' ', '=', '\'', ';']);
                let name = if name == "latin1" { "iso" } else { name };
                self.writing.charset = Charset::named(name);
            }
            if let Some((_, value)) = lower.split_once("standard_conforming_strings") {
                self.writing.escapes = value.contains("off");
            }
            if let Some((_, value)) = lower.split_once("search_path") {
                let name = value.trim_matches([' ', '=', '\'', ';']);
                let name = name
                    .split(',')
                    .next()
                    .unwrap_or_default()
                    .trim_matches(['"', ' ']);
                if !name.is_empty() {
                    name.clone_into(&mut self.schema);
                }
            }
        }
        self.tokens.dialect = dialect(self.writing);
    }

    fn insert(&mut self, begin: u64, to: &mut impl Visitor) -> Result<()> {
        let mut mark = self.next()?;
        while mark.is_some_and(|mark| {
            [
                "into",
                "ignore",
                "low_priority",
                "delayed",
                "high_priority",
                "or",
                "replace",
            ]
            .iter()
            .any(|word| self.tokens.is(mark, word))
        }) {
            mark = self.next()?;
        }
        // The head is short, so it is read once more as a whole.
        let start = mark.map_or(begin, |mark| mark.start);
        let mut end = start;
        while let Some(now) = mark {
            if self.tokens.is(now, "values") || self.tokens.is(now, "value") {
                break;
            }
            if self.ends(now)?.is_some() || self.tokens.kept().len() > LONGEST_DEFINITION {
                // It takes its rows from somewhere else.
                to.remark("An INSERT that names no values".to_owned())?;
                return self.finish(Some(now)).map(drop);
            }
            end = now.end;
            mark = self.next()?;
        }
        let head = self.tokens.text(start, end);
        let mut reader = Reader::new(self.tokens.dialect, &head);
        let Some((schema, name)) = reader.table_name() else {
            return self.finish(mark).map(drop);
        };
        let (schema, name) = self.placed((schema, name));
        let (named, _) = reader.list();
        let known = to.find(&schema, &name).map(|table| shape(table, &named));
        let (columns, kinds) = match known {
            Some(Ok(found)) => found,
            Some(Err(problem)) => {
                to.remark(format!("{name}: {problem}"))?;
                return self.finish(mark).map(drop);
            }
            None => {
                if self.engine == Engine::Sqlite && name.starts_with("sqlite_") {
                    if name != "sqlite_sequence" {
                        to.remark(
                            "A virtual table in the file, kept and not used here".to_owned(),
                        )?;
                    }
                } else {
                    to.remark(format!(
                        "Rows for {name}, which has no definition in the file"
                    ))?;
                }
                return self.finish(mark).map(drop);
            }
        };
        let last = self.rows((&schema, &name), &columns, &kinds, to)?;
        let (_, after) = self.finish(last)?;
        let block = Block {
            start: begin,
            end: after,
            columns,
            writing: self.writing,
            is_copy: false,
        };
        to.end_of_rows(&schema, &name, block)
    }

    /// Reads `(…),(…)` and returns the piece after them.
    fn rows(
        &mut self,
        name: (&str, &str),
        columns: &[usize],
        kinds: &[(Kind, usize)],
        to: &mut impl Visitor,
    ) -> Result<Option<Mark>> {
        let mut count = 0u32;
        loop {
            self.tokens.let_go();
            let Some(open) = self.next()? else {
                return Ok(None);
            };
            if self.tokens.is_symbol(open, b',') {
                continue;
            }
            if !self.tokens.is_symbol(open, b'(') {
                return Ok(Some(open));
            }
            self.tokens.keep(open.start);
            let mut values = Vec::with_capacity(columns.len());
            let end = loop {
                let (value, _, close) = self.value(kinds.get(values.len()).copied())?;
                values.push(value);
                if self.tokens.is_symbol(close, b')') {
                    break close.end;
                }
            };
            if values.len() != columns.len() {
                return Err(Problem::refused(format!(
                    "A row of {} has {} values for {} columns",
                    name.1,
                    values.len(),
                    columns.len()
                )));
            }
            to.row(name.0, name.1, columns, values, (open.start, end))?;
            count = count.wrapping_add(1);
            if count.is_multiple_of(1000) {
                to.progress(end)?;
            }
        }
    }

    /// Reads one value, up to the comma or bracket after it.
    fn value(&mut self, kind: Option<(Kind, usize)>) -> Result<(Stored, Mark, Mark)> {
        let mut pieces: Vec<Mark> = Vec::with_capacity(2);
        let mut depth = 0usize;
        loop {
            let mark = self
                .next()?
                .ok_or_else(|| Problem::refused("The file ends in the middle of a row"))?;
            if depth == 0
                && (self.tokens.is_symbol(mark, b',') || self.tokens.is_symbol(mark, b')'))
            {
                let (kind, width) = kind.unwrap_or((Kind::Other, 0));
                let (Some(first), Some(last)) = (pieces.first(), pieces.last()) else {
                    return Err(Problem::refused(
                        "A row of the file has a place without a value",
                    ));
                };
                let raw = Mark {
                    end: last.end,
                    ..*first
                };
                let read: Vec<(Token, &[u8])> = pieces
                    .iter()
                    .map(|mark| (mark.token, self.tokens.bytes(*mark)))
                    .collect();
                let value = self
                    .writing
                    .read(kind, width, self.tokens.bytes(raw), &read);
                return Ok((value, raw, mark));
            }
            if self.tokens.is_symbol(mark, b'(') {
                depth += 1;
            } else if self.tokens.is_symbol(mark, b')') {
                depth -= 1;
            } else if depth == 0 && self.tokens.is_symbol(mark, b';') {
                return Err(Problem::refused(
                    "A statement of the file ends in the middle of a row",
                ));
            }
            pieces.push(mark);
        }
    }

    /// Reads `COPY … FROM stdin;` and the lines after it.
    fn copy(&mut self, first: Mark, to: &mut impl Visitor) -> Result<()> {
        let (text, _) = self.whole(first)?;
        let mut reader = Reader::new(self.tokens.dialect, &text);
        reader.take("copy");
        let table = reader.table_name();
        let (named, _) = reader.list();
        if !reader.take("from stdin") {
            return Ok(());
        }
        let is_plain = reader.is_done();
        let Some((schema, name)) = table else {
            return Ok(());
        };
        let (schema, name) = self.placed((schema, name));
        let known = to.find(&schema, &name).map(|table| shape(table, &named));
        let found = match known {
            Some(Ok(found)) if is_plain => Some(found),
            _ => {
                to.remark(format!("Rows for {name} that were not understood"))?;
                None
            }
        };
        let mut start = self.tokens.place();
        self.tokens.let_go();
        loop {
            let line = self.tokens.line()?;
            if line.is_empty() {
                return Err(Problem::refused("The file ends in the middle of the rows"));
            }
            let end = self.tokens.place();
            let bare = line.strip_suffix(b"\n").unwrap_or(&line);
            let bare = bare.strip_suffix(b"\r").unwrap_or(bare);
            if bare == b"\\." {
                if let Some((columns, _)) = found {
                    let block = Block {
                        start: first.start,
                        end: start,
                        columns,
                        writing: self.writing,
                        is_copy: true,
                    };
                    to.end_of_rows(&schema, &name, block)?;
                }
                return Ok(());
            }
            if let Some((columns, kinds)) = &found {
                let fields: Vec<&[u8]> = if columns.is_empty() {
                    Vec::new()
                } else {
                    bare.split(|byte| *byte == b'\t').collect()
                };
                if fields.len() != columns.len() {
                    return Err(Problem::refused(format!(
                        "A row of {name} has {} values for {} columns",
                        fields.len(),
                        columns.len()
                    )));
                }
                let values = fields
                    .iter()
                    .zip(kinds)
                    .map(|(field, (kind, _))| self.writing.read_field(*kind, field))
                    .collect();
                to.row(&schema, &name, columns, values, (start, end))?;
            }
            to.progress(end)?;
            start = end;
        }
    }
}

type Shape = (Vec<usize>, Vec<(Kind, usize)>);

/// The places of the columns that a statement names, or of all that can be filled.
fn shape(table: &Table, named: &[Option<String>]) -> Result<Shape> {
    let columns: Vec<usize> = if named.is_empty() {
        (0..table.columns.len()).collect()
    } else {
        named
            .iter()
            .map(|name| {
                let name = name.as_deref().unwrap_or_default();
                let found = table
                    .columns
                    .iter()
                    .position(|column| column.name.eq_ignore_ascii_case(name));
                found.ok_or_else(|| Problem::refused(format!("there is no column {name}")))
            })
            .collect::<Result<_>>()?
    };
    let kinds = columns
        .iter()
        .map(|place| {
            let column = &table.columns[*place];
            (column.kind, column.width())
        })
        .collect();
    Ok((columns, kinds))
}

fn dialect(writing: Writing) -> Dialect {
    Dialect {
        engine: writing.engine,
        plain_backslash: !writing.escapes,
        copy_of: None,
    }
}

/// Reads one row again, by its place in the file, with where each of its values stands.
pub(super) fn row_again(
    raw: &[u8],
    writing: Writing,
    kinds: &[(Kind, usize)],
    is_copy: bool,
) -> Result<Vec<(Stored, std::ops::Range<usize>)>> {
    if is_copy {
        let bare = raw.strip_suffix(b"\n").unwrap_or(raw);
        let bare = bare.strip_suffix(b"\r").unwrap_or(bare);
        let mut at = 0;
        return Ok(bare
            .split(|byte| *byte == b'\t')
            .zip(kinds)
            .map(|(field, (kind, _))| {
                let range = at..at + field.len();
                at = range.end + 1;
                (writing.read_field(*kind, field), range)
            })
            .collect());
    }
    let mut script = Script {
        tokens: Tokens::new(raw, dialect(writing)),
        engine: writing.engine,
        schema: String::new(),
        writing,
        escapes_before: writing.escapes,
        delimiter: b";".to_vec(),
    };
    script.tokens.keep(0);
    script.next()?;
    let place = |at: u64| usize::try_from(at).unwrap_or(usize::MAX);
    kinds
        .iter()
        .map(|kind| {
            let (value, at, _) = script.value(Some(*kind))?;
            Ok((value, place(at.start)..place(at.end)))
        })
        .collect()
}

/// The table that a statement is about.
fn target(word: &str, mut reader: Reader<'_>) -> Option<(Option<String>, String)> {
    let is_table = if word == "LOCK" {
        reader.take("lock tables") || reader.take("lock table")
    } else {
        reader.word();
        for word in ["temporary", "unlogged"] {
            reader.take(word);
        }
        reader.take("table")
    };
    if is_table {
        for words in ["if exists", "if not exists", "only"] {
            reader.take(words);
        }
        return reader.table_name();
    }
    if reader.take("sequence") {
        if !reader.go_behind("owned by") {
            return None;
        }
        let mut names = reader.names();
        names.pop();
        let name = names.pop()?;
        return Some((names.pop(), name));
    }
    let is_bound = ["index", "trigger", "policy", "rule", "statistics"]
        .iter()
        .any(|kind| reader.take(kind) || reader.take(&format!("unique {kind}")));
    // Of a definer in front of a trigger the name can hold anything.
    let is_bound = is_bound
        || matches!(word, "COMMENT" | "GRANT" | "REVOKE")
        || (word == "CREATE" && reader.go_behind("trigger"));
    if !is_bound || !reader.go_behind("on") {
        return None;
    }
    if word == "COMMENT" {
        if reader.take("column") {
            let mut names = reader.names();
            names.pop();
            let name = names.pop()?;
            return Some((names.pop(), name));
        }
        if !reader.take("table") && !reader.go_behind("on") {
            return None;
        }
    }
    if matches!(word, "GRANT" | "REVOKE") && !reader.take("table") {
        return None;
    }
    reader.take("only");
    reader.table_name()
}

/// Finds the number in `SELECT setval('…', 41, true)`.
fn counter(text: &str, start: u64, to: &mut impl Visitor) -> Result<()> {
    let Some((_, rest)) = text.split_once("setval('") else {
        return Ok(());
    };
    let Some((name, rest)) = rest.split_once("',") else {
        return Ok(());
    };
    let digits = rest.trim_start();
    let count = digits.bytes().take_while(u8::is_ascii_digit).count();
    let at = start + (text.len() - digits.len()) as u64;
    if count == 0 {
        return Ok(());
    }
    to.counter(name.replace(['"', '\\'], ""), at, at + count as u64)
}
