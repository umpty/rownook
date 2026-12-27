//! Files into a database: statements one after the other, or the rows of a CSV file into a table.

use crate::catalog::{Table, TableColumn};
use crate::csv::{Field, Reader, Record, separator};
use crate::edit::{Input, literal};
use crate::job::Job;
use crate::session::{Engine, Event, Limit, Outcome, Problem, Result, Session, Transaction};
use crate::sql::split::Splitter;
use crate::value::{Kind, Tag};
use flate2::read::MultiGzDecoder;
use serde::{Deserialize, Serialize};
use std::io::Read;
use std::path::{Path, PathBuf};
use tokio::sync::mpsc;

const PIECE: usize = 1 << 20;
const LARGEST_STATEMENT: usize = 1 << 30;
const LARGEST_INSERT: usize = 1 << 20;
const MOST_IN_INSERT: usize = 1000;
/// The server found nothing but comments in a statement.
const EMPTY: &str = "1065";

fn trouble(path: &Path, error: impl std::fmt::Display) -> Problem {
    Problem::refused(format!("{}: {error}", path.display()))
}

/// Counts what is read from the disk, also when it is unpacked afterwards.
struct Counted<'a, R> {
    inner: R,
    job: &'a Job,
}

impl<R: Read> Read for Counted<'_, R> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let count = self.inner.read(buffer)?;
        self.job.add_bytes(count as u64);
        Ok(count)
    }
}

fn read(path: &Path, job: &Job, pieces: &mpsc::Sender<Result<Vec<u8>>>) -> Result<()> {
    let mut file = std::fs::File::open(path).map_err(|error| trouble(path, error))?;
    job.expect(file.metadata().map_or(0, |about| about.len()));
    let mut start = Vec::new();
    (&mut file)
        .take(3)
        .read_to_end(&mut start)
        .map_err(|error| trouble(path, error))?;
    if start.starts_with(&[0xFF, 0xFE]) || start.starts_with(&[0xFE, 0xFF]) {
        return Err(trouble(
            path,
            "the text is in UTF-16. Save it as UTF-8 first",
        ));
    }
    let is_packed = start.starts_with(&[0x1F, 0x8B]);
    if start == [0xEF, 0xBB, 0xBF] {
        start.clear();
    }
    let whole = std::io::Cursor::new(start).chain(Counted { inner: file, job });
    let mut source: Box<dyn Read> = if is_packed {
        Box::new(MultiGzDecoder::new(whole))
    } else {
        Box::new(whole)
    };
    loop {
        let mut piece = Vec::with_capacity(PIECE);
        let count = (&mut source)
            .take(PIECE as u64)
            .read_to_end(&mut piece)
            .map_err(|error| trouble(path, error))?;
        if count == 0 || pieces.blocking_send(Ok(piece)).is_err() {
            return Ok(());
        }
    }
}

/// The content of a file in pieces, unpacked when it was packed.
fn pieces(path: PathBuf, job: std::sync::Arc<Job>) -> mpsc::Receiver<Result<Vec<u8>>> {
    let (sender, receiver) = mpsc::channel(2);
    tokio::task::spawn_blocking(move || {
        if let Err(problem) = read(&path, &job, &sender) {
            let _ = sender.blocking_send(Err(problem));
        }
    });
    receiver
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Imported {
    pub statements: u64,
    pub rows: u64,
}

#[expect(clippy::naive_bytecount, reason = "the server takes longer than this")]
fn lines(text: &[u8]) -> u64 {
    text.iter().filter(|byte| **byte == b'\n').count() as u64
}

async fn run(session: &Session, statement: &[u8]) -> Result<Outcome> {
    let (sender, mut events) = mpsc::channel(4);
    let last = async {
        let mut last = Outcome::default();
        while let Some(event) = events.recv().await {
            if let Event::Done(outcome) = event {
                last = outcome;
            }
        }
        last
    };
    let (ran, last) = tokio::join!(session.run(statement, Limit::EVERYTHING, sender), last);
    match ran {
        Err(Problem::Server { code, .. }) if code.starts_with(EMPTY) => Ok(Outcome::default()),
        ran => ran.map(|()| last),
    }
}

/// Where the line is that ends the rows of a `COPY`, and where it ends itself.
fn end_of_rows(lines: &[u8]) -> Option<(usize, usize)> {
    let mut at = 0;
    for line in lines.split_inclusive(|byte| *byte == b'\n') {
        if line.trim_ascii_end() == b"\\." {
            return Some((at, at + line.len()));
        }
        at += line.len();
    }
    None
}

/// Hands over the rows that follow a `COPY`, and leaves what comes after them in `held`.
async fn supply(
    held: &mut Vec<u8>,
    pieces: &mut mpsc::Receiver<Result<Vec<u8>>>,
    server: &mpsc::Sender<Result<Vec<u8>, ()>>,
    line: &mut u64,
    job: &Job,
) -> Result<()> {
    let mut is_last = false;
    loop {
        let whole = if is_last {
            held.len()
        } else {
            held.iter()
                .rposition(|byte| *byte == b'\n')
                .map_or(0, |at| at + 1)
        };
        let end = end_of_rows(&held[..whole]);
        let rows = end.map_or(whole, |(start, _)| start);
        job.check()?;
        *line += lines(&held[..end.map_or(whole, |(_, after)| after)]);
        if rows > 0 && server.send(Ok(held[..rows].to_vec())).await.is_err() {
            // The server refused a row and says why.
            return Ok(());
        }
        held.drain(..end.map_or(whole, |(_, after)| after));
        if end.is_some() {
            return Ok(());
        }
        if is_last {
            return Err(Problem::refused("The file ends in the middle of the rows"));
        }
        match pieces.recv().await {
            Some(piece) => held.extend(piece?),
            None => is_last = true,
        }
    }
}

/// Runs a `COPY` with the rows that follow it in the file.
async fn copy(
    session: &Session,
    statement: &[u8],
    held: &mut Vec<u8>,
    pieces: &mut mpsc::Receiver<Result<Vec<u8>>>,
    line: &mut u64,
    job: &Job,
) -> Result<Outcome> {
    let Session::Postgres(session) = session else {
        return Err(Problem::refused("Only PostgreSQL copies rows this way"));
    };
    let (sender, mut events) = mpsc::channel(4);
    let (sink, rows) = mpsc::channel(2);
    let feed = async {
        let supplied = supply(held, pieces, &sink, line, job).await;
        if supplied.is_err() {
            let _ = sink.send(Err(())).await;
        }
        drop(sink);
        supplied
    };
    let last = async {
        let mut last = Outcome::default();
        while let Some(event) = events.recv().await {
            if let Event::Done(outcome) = event {
                last = outcome;
            }
        }
        last
    };
    let run = session.run(statement, Limit::EVERYTHING, sender, Some(rows));
    let (ran, supplied, last) = tokio::join!(run, feed, last);
    supplied?;
    ran.map(|()| last)
}

/// Runs a statement of a file, or leaves out what only means something to the program that wrote the file.
async fn step(session: &Session, statement: &[u8]) -> Result<Outcome> {
    /// The server has no such setting, because it is older than the program.
    const UNKNOWN: &str = "42704";
    if session.dialect().engine != Engine::Postgres {
        return run(session, statement).await;
    }
    if let Some(command) = statement.strip_prefix(b"\\") {
        return if command.starts_with(b"restrict ") || command.starts_with(b"unrestrict ") {
            Ok(Outcome::default())
        } else {
            Err(Problem::refused(
                "this is a command for psql, not for the server",
            ))
        };
    }
    let is_free = session.transaction() == Transaction::None;
    match run(session, statement).await {
        Err(Problem::Server { code, .. })
            if code == UNKNOWN && is_free && statement.starts_with(b"SET ") =>
        {
            Ok(Outcome::default())
        }
        ran => ran,
    }
}

/// Runs every statement of a file and stops at the first one that fails.
pub async fn sql(session: &Session, path: PathBuf, job: std::sync::Arc<Job>) -> Result<Imported> {
    let mut pieces = pieces(path, std::sync::Arc::clone(&job));
    let mut splitter = Splitter::new(session.dialect());
    splitter.follows_rows = session.dialect().engine == Engine::Postgres;
    let mut held: Vec<u8> = Vec::new();
    let mut done = Imported::default();
    let mut line = 1;
    let mut wanted = 0;
    let mut is_last = false;
    let mut has_more = false;
    loop {
        // What follows the rows of a COPY may be all there is, so it is looked at before anything else is read.
        if !std::mem::take(&mut has_more) {
            match pieces.recv().await {
                Some(piece) => held.extend(piece?),
                None => is_last = true,
            }
        }
        // A long statement is not looked through again for every piece of it.
        if held.len() < wanted && !is_last {
            continue;
        }
        let (spans, finished) = splitter.take(&held, is_last);
        let mut rest = held.split_off(finished);
        let copies = std::mem::take(&mut splitter.has_rows);
        let mut counted = 0;
        for (at, span) in spans.iter().enumerate() {
            job.check()?;
            line += lines(&held[counted..span.start]);
            counted = span.start;
            let statement = &held[span.start..span.end];
            let mut after = line + lines(&held[counted..]);
            let is_copy = copies && at + 1 == spans.len();
            let ran = if is_copy {
                copy(session, statement, &mut rest, &mut pieces, &mut after, &job).await
            } else {
                step(session, statement).await
            };
            let outcome = ran.map_err(|problem| {
                if problem == Problem::Stopped {
                    return problem;
                }
                Problem::refused(format!(
                    "Line {line}: {problem}. {} statements before it were run",
                    done.statements
                ))
            })?;
            if is_copy {
                line = after;
                counted = held.len();
            }
            done.statements += 1;
            let affected = outcome.affected.unwrap_or(0);
            done.rows += affected;
            job.add_rows(affected);
            splitter.dialect = session.dialect();
        }
        line += lines(&held[counted..]);
        held = rest;
        if held.len() > LARGEST_STATEMENT {
            return Err(Problem::refused(format!(
                "Line {line}: a statement of more than 1 GB"
            )));
        }
        if copies {
            wanted = 0;
            has_more = true;
            continue;
        }
        if is_last {
            break;
        }
        wanted = held.len() * 2;
    }
    if session.transaction() == Transaction::Open {
        session.execute("ROLLBACK").await?;
        return Err(Problem::refused(
            "The file begins a transaction and does not end it, so that part was not kept",
        ));
    }
    Ok(done)
}

/// What stands for nothing in a CSV file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Nothing {
    /// A field without anything and without quotes.
    Empty,
    /// The word `NULL` without quotes.
    Word,
    /// `\N`, as `MySQL` writes it.
    Backslash,
    Never,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Plan {
    pub separator: char,
    /// The first record holds names.
    pub header: bool,
    pub nothing: Nothing,
    /// For each field the column it goes to, or `None` to leave it out.
    pub columns: Vec<Option<String>>,
}

/// The start of a file, to choose from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Look {
    pub separator: char,
    pub records: Vec<Vec<String>>,
}

/// Reads the first records of a file.
pub async fn look(path: PathBuf, chosen: Option<char>) -> Result<Look> {
    const RECORDS: usize = 6;
    let mut pieces = pieces(path, std::sync::Arc::default());
    let start = pieces.recv().await.transpose()?.unwrap_or_default();
    let used = chosen
        .and_then(|chosen| u8::try_from(chosen).ok())
        .unwrap_or_else(|| separator(&start));
    let mut reader = Reader::new(used);
    let mut records = reader.feed(&start);
    if records.len() < RECORDS {
        records.extend(reader.finish().ok().flatten());
    }
    records.truncate(RECORDS);
    Ok(Look {
        separator: char::from(used),
        records: records
            .into_iter()
            .map(|record| {
                record
                    .fields
                    .into_iter()
                    .map(|field| {
                        String::from_utf8_lossy(&field.text)
                            .chars()
                            .take(200)
                            .collect()
                    })
                    .collect()
            })
            .collect(),
    })
}

fn input(column: &TableColumn, field: Field, nothing: Nothing) -> Result<Input> {
    let is_nothing = !field.quoted
        && match nothing {
            Nothing::Empty => field.text.is_empty(),
            Nothing::Word => field.text == b"NULL",
            Nothing::Backslash => field.text == b"\\N",
            Nothing::Never => false,
        };
    if is_nothing {
        return Ok(Input::Null);
    }
    let text = String::from_utf8(field.text)
        .map_err(|_| Problem::refused(format!("{}: the text is not UTF-8", column.name)))?;
    Ok(match text.strip_prefix("0x") {
        Some(digits) if column.kind == Kind::Binary => Input::Hex(digits.to_owned()),
        _ => Input::Text(text),
    })
}

struct Loader<'a> {
    session: &'a Session,
    head: String,
    columns: Vec<(usize, &'a TableColumn)>,
    width: usize,
    nothing: Nothing,
    values: Vec<String>,
    size: usize,
    first: u64,
    rows: u64,
}

impl Loader<'_> {
    async fn send(&mut self, job: &Job) -> Result<()> {
        if self.values.is_empty() {
            return Ok(());
        }
        job.check()?;
        let count = self.values.len() as u64;
        let statement = format!("{}{}", self.head, self.values.join(",\n"));
        let outcome = self
            .session
            .execute(&statement)
            .await
            .map_err(|problem| match problem {
                Problem::Server { message, .. } => {
                    Problem::refused(format!("From line {} on: {message}", self.first))
                }
                other => other,
            })?;
        if outcome.affected != Some(count) {
            return Err(Problem::refused(format!(
                "From line {} on: {count} rows were sent and {} were stored",
                self.first,
                outcome.affected.unwrap_or(0)
            )));
        }
        self.rows += count;
        job.add_rows(count);
        self.values.clear();
        self.size = 0;
        Ok(())
    }

    async fn add(&mut self, record: Record, job: &Job) -> Result<()> {
        if record.fields.len() != self.width {
            return Err(Problem::refused(format!(
                "Line {}: {} fields in place of {}",
                record.line,
                record.fields.len(),
                self.width
            )));
        }
        let mut fields: Vec<Option<Field>> = record.fields.into_iter().map(Some).collect();
        let mut row = Vec::with_capacity(self.columns.len());
        for (place, column) in &self.columns {
            let field = fields[*place].take().unwrap_or_default();
            let value = input(column, field, self.nothing)
                .and_then(|input| literal(self.session.dialect(), column, &input, Tag::Integer))
                .map_err(|problem| Problem::refused(format!("Line {}: {problem}", record.line)))?;
            row.push(value);
        }
        if self.values.is_empty() {
            self.first = record.line;
        }
        let row = format!("({})", row.join(", "));
        self.size += row.len();
        self.values.push(row);
        if self.size > LARGEST_INSERT || self.values.len() >= MOST_IN_INSERT {
            self.send(job).await?;
        }
        Ok(())
    }
}

async fn load(
    loader: &mut Loader<'_>,
    path: PathBuf,
    plan: &Plan,
    job: std::sync::Arc<Job>,
) -> Result<()> {
    let separator = u8::try_from(plan.separator).map_err(Problem::refused)?;
    let mut pieces = pieces(path, std::sync::Arc::clone(&job));
    let mut reader = Reader::new(separator);
    let mut skip = usize::from(plan.header);
    while let Some(piece) = pieces.recv().await {
        for record in reader.feed(&piece?) {
            if skip > 0 {
                skip -= 1;
                continue;
            }
            loader.add(record, &job).await?;
        }
    }
    let last = reader
        .finish()
        .map_err(|line| Problem::refused(format!("Line {line}: a quote that never closes")))?;
    if let Some(record) = last.filter(|_| skip == 0) {
        loader.add(record, &job).await?;
    }
    loader.send(&job).await
}

/// Puts all rows of a CSV file into a table, or none of them.
pub async fn csv(
    session: &Session,
    table: &Table,
    path: PathBuf,
    plan: &Plan,
    job: std::sync::Arc<Job>,
) -> Result<Imported> {
    let dialect = session.dialect();
    let mut columns = Vec::new();
    for (place, name) in plan.columns.iter().enumerate() {
        let Some(name) = name else {
            continue;
        };
        let column = table
            .column(name)
            .map(|at| &table.columns[at])
            .ok_or_else(|| Problem::refused(format!("There is no column {name}")))?;
        if columns
            .iter()
            .any(|(_, known): &(usize, &TableColumn)| known.name == column.name)
        {
            return Err(Problem::refused(format!("{name} is chosen twice")));
        }
        columns.push((place, column));
    }
    if columns.is_empty() {
        return Err(Problem::refused("No column is chosen"));
    }
    let names: Vec<String> = columns
        .iter()
        .map(|(_, column)| dialect.name(&column.name))
        .collect();
    let mut loader = Loader {
        session,
        head: format!(
            "INSERT INTO {} ({}) VALUES\n",
            table.sql_name(dialect),
            names.join(", ")
        ),
        columns,
        width: plan.columns.len(),
        nothing: plan.nothing,
        values: Vec::new(),
        size: 0,
        first: 0,
        rows: 0,
    };
    let begin = if dialect.engine == Engine::Sqlite {
        "BEGIN IMMEDIATE"
    } else {
        "START TRANSACTION"
    };
    session.execute(begin).await?;
    if let Err(problem) = load(&mut loader, path, plan, job).await {
        if session.is_alive() {
            session.execute("ROLLBACK").await?;
        }
        if !table.transactional && loader.rows > 0 {
            return Err(Problem::refused(format!(
                "{problem}. {} rows before it stay, because {} cannot take them back",
                loader.rows, table.storage
            )));
        }
        return Err(problem);
    }
    session.execute("COMMIT").await?;
    Ok(Imported {
        statements: 0,
        rows: loader.rows,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the server gets, what is left for the next statement, and the line after the rows.
    async fn supplied(pieces: &[&str]) -> (Result<String>, String, u64) {
        let (sender, mut receiver) = mpsc::channel(8);
        let (first, others) = pieces.split_first().expect("a piece");
        for piece in others {
            let sent = sender.send(Ok(piece.as_bytes().to_vec())).await;
            sent.expect("room for all of them");
        }
        drop(sender);
        let (sink, mut rows) = mpsc::channel(8);
        let mut held = first.as_bytes().to_vec();
        let mut line = 1;
        let ended = supply(&mut held, &mut receiver, &sink, &mut line, &Job::default()).await;
        drop(sink);
        let mut got = Vec::new();
        while let Some(piece) = rows.recv().await {
            got.extend(piece.expect("rows"));
        }
        let got = String::from_utf8(got).expect("a text");
        let left = String::from_utf8(held).expect("a text");
        (ended.map(|()| got), left, line)
    }

    #[tokio::test]
    async fn rows_end_at_their_mark_wherever_the_file_is_cut() {
        let text = "1\t\\.x\n2\t\\\\.\n\\.\nSELECT 1;";
        for first in 0..=text.len() {
            for second in first..=text.len() {
                let pieces = [&text[..first], &text[first..second], &text[second..]];
                let (got, left, line) = supplied(&pieces).await;
                assert_eq!(got.as_deref(), Ok("1\t\\.x\n2\t\\\\.\n"), "{pieces:?}");
                assert!("SELECT 1;".starts_with(&left), "{pieces:?}: {left}");
                assert_eq!(line, 4, "{pieces:?}");
            }
        }
        let (got, left, _) = supplied(&["\\.\r\nx"]).await;
        assert_eq!((got, left), (Ok(String::new()), "x".to_owned()));
        assert_eq!(supplied(&["1\n", "\\."]).await.0, Ok("1\n".to_owned()));
    }

    #[tokio::test]
    async fn rows_without_an_end_are_an_error() {
        for pieces in [&["1\n2\n"][..], &["1\n", "2"], &["", ""]] {
            let (ended, ..) = supplied(pieces).await;
            assert!(ended.is_err(), "{pieces:?}");
        }
    }
}
