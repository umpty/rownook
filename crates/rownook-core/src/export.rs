//! A database or a table as a file. The file has its name only when it is complete.

mod postgres;

use crate::browse::expression;
use crate::catalog::{Table, TableKind};
use crate::job::Job;
use crate::session::{Engine, Event, Limit, Problem, Result, Session};
use crate::sql::quote::Dialect;
use crate::text::{Cell, Format, Writer};
use crate::wire::printable;
use flate2::Compression;
use flate2::write::GzEncoder;
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};
use tokio::io::AsyncWriteExt;
use tokio::sync::mpsc;

/// The size at which a statement ends and the next one begins. Servers refuse statements of more than 4 MB at first.
const LARGEST_INSERT: usize = 1 << 20;
const LARGEST_BUFFER: usize = 1 << 20;

fn trouble(path: &Path, error: impl std::fmt::Display) -> Problem {
    Problem::refused(format!("{}: {error}", path.display()))
}

/// A file that grows beside its final place.
#[derive(Debug)]
pub struct Output {
    path: PathBuf,
    part: PathBuf,
    file: Option<tokio::fs::File>,
    buffer: Vec<u8>,
    /// A name that ends in `.gz` is packed.
    packed: Option<GzEncoder<Vec<u8>>>,
    bytes: u64,
}

impl Output {
    pub async fn create(path: PathBuf) -> Result<Self> {
        let mut name = path.file_name().map_or_default(ToOwned::to_owned);
        name.push(".part");
        let part = path.with_file_name(name);
        let mut options = tokio::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        options.mode(0o600);
        let file = options
            .open(&part)
            .await
            .map_err(|error| trouble(&part, error))?;
        let is_packed = path
            .extension()
            .is_some_and(|ending| ending.eq_ignore_ascii_case("gz"));
        Ok(Self {
            path,
            part,
            file: Some(file),
            buffer: Vec::new(),
            packed: is_packed.then(|| GzEncoder::new(Vec::new(), Compression::default())),
            bytes: 0,
        })
    }

    async fn flush(&mut self) -> Result<()> {
        if let Some(packed) = &mut self.packed {
            self.buffer = std::mem::take(packed.get_mut());
        }
        if let Some(file) = &mut self.file {
            file.write_all(&self.buffer)
                .await
                .map_err(|error| trouble(&self.part, error))?;
        }
        self.bytes += self.buffer.len() as u64;
        self.buffer.clear();
        Ok(())
    }

    pub async fn write(&mut self, text: &[u8]) -> Result<()> {
        let waiting = if let Some(packed) = &mut self.packed {
            packed.write_all(text).map_err(Problem::refused)?;
            packed.get_ref().len()
        } else {
            self.buffer.extend_from_slice(text);
            self.buffer.len()
        };
        if waiting > LARGEST_BUFFER {
            self.flush().await?;
        }
        Ok(())
    }

    /// Gives the file its name, once all of it is on the disk.
    pub async fn finish(mut self) -> Result<u64> {
        if let Some(packed) = self.packed.take() {
            self.buffer = packed.finish().map_err(Problem::refused)?;
        }
        self.flush().await?;
        if let Some(file) = self.file.take() {
            file.sync_all()
                .await
                .map_err(|error| trouble(&self.part, error))?;
        }
        tokio::fs::rename(&self.part, &self.path)
            .await
            .map_err(|error| trouble(&self.path, error))?;
        self.part.clear();
        Ok(self.bytes)
    }
}

impl Drop for Output {
    fn drop(&mut self) {
        // Windows removes only what is closed.
        self.file = None;
        if !self.part.as_os_str().is_empty() {
            let _ = std::fs::remove_file(&self.part);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Content {
    Everything,
    Structure,
    Data,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Options {
    pub content: Content,
    /// What is there already is removed first.
    #[serde(default)]
    pub replace: bool,
    /// Procedures, functions and events, which belong to no table.
    #[serde(default)]
    pub routines: bool,
}

impl Options {
    fn has_structure(&self) -> bool {
        self.content != Content::Data
    }

    fn has_data(&self) -> bool {
        self.content != Content::Structure
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Report {
    pub tables: usize,
    pub views: usize,
    pub rows: u64,
    pub bytes: u64,
    /// What is not in the file, with the reason.
    pub left_out: Vec<String>,
}

/// Runs a statement and whoever reads its answer. When reading fails the statement is dropped, and its connection too.
async fn both<T>(
    run: impl Future<Output = Result<()>> + Send,
    read: impl Future<Output = Result<T>> + Send,
) -> Result<T> {
    let mut run = std::pin::pin!(run);
    let mut read = std::pin::pin!(read);
    tokio::select! {
        ran = &mut run => {
            let read = read.await;
            ran?;
            read
        }
        read = &mut read => {
            let read = read?;
            run.await?;
            Ok(read)
        }
    }
}

/// A table as the source of its rows. Those that inherit from it have their own.
fn source(dialect: Dialect, table: &Table) -> String {
    let name = table.sql_name(dialect);
    if dialect.engine == Engine::Postgres && table.storage != "partitioned" {
        format!("ONLY {name}")
    } else {
        name
    }
}

/// The columns that are written, and the statement that reads them.
fn reading(dialect: Dialect, table: &Table) -> (Vec<usize>, String) {
    let places: Vec<usize> = (0..table.columns.len())
        .filter(|place| !table.columns[*place].generated)
        .collect();
    let parts: Vec<String> = places
        .iter()
        .map(|place| expression(dialect, &table.columns[*place]))
        .collect();
    let list = if parts.is_empty() {
        "NULL".to_owned()
    } else {
        parts.join(", ")
    };
    (
        places,
        format!("SELECT {list} FROM {}", source(dialect, table)),
    )
}

async fn count(session: &Session, name: &str) -> Result<u64> {
    let answer = session
        .texts(&format!("SELECT COUNT(*) FROM {name}"))
        .await?;
    answer
        .first()
        .and_then(|row| row.first()?.as_deref()?.parse().ok())
        .ok_or_else(|| Problem::garbled("no count"))
}

async fn rows(session: &Session, table: &Table, out: &mut Output, job: &Job) -> Result<u64> {
    let dialect = session.dialect();
    let (places, statement) = reading(dialect, table);
    let names: Vec<String> = places
        .iter()
        .map(|place| dialect.name(&table.columns[*place].name))
        .collect();
    let is_counted = places
        .iter()
        .any(|place| table.columns[*place].extra == "always as identity");
    let own = if is_counted {
        " OVERRIDING SYSTEM VALUE"
    } else {
        ""
    };
    let head = format!(
        "INSERT INTO {} ({}){own} VALUES\n",
        dialect.name(&table.name),
        names.join(", ")
    );
    let (sender, mut events) = mpsc::channel(4);
    let read = async {
        let mut text = String::new();
        let mut written = 0;
        while let Some(event) = events.recv().await {
            let Event::Rows(rows) = event else {
                continue;
            };
            for row in 0..rows.len() {
                text.push_str(if text.is_empty() { &head } else { ",\n" });
                text.push('(');
                for (at, place) in places.iter().enumerate() {
                    let column = &table.columns[*place];
                    let width = column
                        .length
                        .and_then(|length| usize::try_from(length).ok());
                    let (tag, cell) = (rows.tag(row, at), rows.cell(row, at));
                    if at > 0 {
                        text.push_str(", ");
                    }
                    text.push_str(&dialect.cell(column.kind, width.unwrap_or(0), tag, cell)?);
                }
                text.push(')');
                if text.len() > LARGEST_INSERT {
                    text.push_str(";\n");
                    out.write(text.as_bytes()).await?;
                    text.clear();
                }
            }
            written += rows.len() as u64;
            job.add_rows(rows.len() as u64);
            job.check()?;
        }
        if !text.is_empty() {
            text.push_str(";\n");
            out.write(text.as_bytes()).await?;
        }
        Ok(written)
    };
    let run = session.run(statement.as_bytes(), Limit::EVERYTHING, sender);
    let written = both(run, read).await?;
    let there = count(session, &source(dialect, table)).await?;
    if there != written {
        return Err(Problem::refused(format!(
            "{}: {there} rows are in the table and {written} were read, because it changed in the meantime",
            table.name
        )));
    }
    Ok(written)
}

/// A mark that ends a statement and is not in it.
fn delimiter(statement: &str) -> &'static str {
    [";;", "$$", "//", "||", "@@"]
        .into_iter()
        .find(|mark| !statement.contains(mark))
        .unwrap_or("END_OF_STATEMENT")
}

/// Something with statements of its own inside.
async fn block(out: &mut Output, mode: &str, statement: &str, dialect: Dialect) -> Result<()> {
    let mark = delimiter(statement);
    let mode = dialect.text(mode)?;
    let text =
        format!("SET sql_mode = {mode};\nDELIMITER {mark}\n{statement} {mark}\nDELIMITER ;\n");
    out.write(text.as_bytes()).await
}

/// Views after those that they look at.
fn in_order(mut views: Vec<(String, String)>, dialect: Dialect) -> Vec<(String, String)> {
    let mut ordered: Vec<(String, String)> = Vec::new();
    while !views.is_empty() {
        let names: Vec<String> = views.iter().map(|(name, _)| dialect.name(name)).collect();
        let free = views.iter().position(|(name, create)| {
            names
                .iter()
                .all(|other| *other == dialect.name(name) || !create.contains(other.as_str()))
        });
        ordered.push(views.remove(free.unwrap_or(0)));
    }
    ordered
}

async fn mysql_extras(
    session: &Session,
    schema: &str,
    tables: &[Table],
    options: &Options,
    out: &mut Output,
    report: &mut Report,
) -> Result<()> {
    let dialect = session.dialect();
    let mut wanted: Vec<(&str, String, usize, usize)> = Vec::new();
    for table in tables {
        for trigger in &table.triggers {
            wanted.push(("TRIGGER", trigger.name.clone(), 1, 2));
        }
    }
    if options.routines {
        let place = dialect.text(schema)?;
        let list = session
            .texts(&format!(
                "SELECT routine_type, routine_name FROM information_schema.routines WHERE routine_schema = {place} ORDER BY routine_type, routine_name"
            ))
            .await?;
        for row in list {
            let [Some(kind), Some(name)] = &row[..] else {
                continue;
            };
            match kind.as_str() {
                "PROCEDURE" => wanted.push(("PROCEDURE", name.clone(), 1, 2)),
                "FUNCTION" => wanted.push(("FUNCTION", name.clone(), 1, 2)),
                other => report
                    .left_out
                    .push(format!("{name}: {} is not supported", other.to_lowercase())),
            }
        }
        let list = session
            .texts(&format!(
                "SELECT event_name FROM information_schema.events WHERE event_schema = {place} ORDER BY event_name"
            ))
            .await?;
        for row in list {
            wanted.extend(row.into_iter().flatten().map(|name| ("EVENT", name, 1, 3)));
        }
    }
    for (kind, name, mode, create) in wanted {
        let shown = session
            .texts(&format!(
                "SHOW CREATE {kind} {}",
                dialect.table(Some(schema), &name)
            ))
            .await?;
        let row = shown.into_iter().next().unwrap_or_default();
        let text = |at: usize| row.get(at).and_then(Option::as_deref);
        match (text(mode), text(create)) {
            (mode, Some(create)) => {
                if options.replace {
                    let name = dialect.name(&name);
                    out.write(format!("DROP {kind} IF EXISTS {name};\n").as_bytes())
                        .await?;
                }
                block(out, mode.unwrap_or_default(), create, dialect).await?;
            }
            _ => report.left_out.push(format!(
                "{name}: no right to see the {}",
                kind.to_lowercase()
            )),
        }
    }
    Ok(())
}

/// What a file of `SQLite` holds beside tables: indexes, triggers and counters.
async fn sqlite_extras(
    session: &Session,
    schema: &str,
    tables: &[Table],
    options: &Options,
    out: &mut Output,
) -> Result<()> {
    let dialect = session.dialect();
    let place = dialect.name(schema);
    for table in tables {
        let name = dialect.text(&table.name)?;
        if options.has_structure() {
            let list = session
                .texts(&format!(
                    "SELECT sql FROM {place}.sqlite_schema WHERE type IN ('index', 'trigger') AND tbl_name = {name} AND sql IS NOT NULL ORDER BY type, name"
                ))
                .await?;
            for sql in list.into_iter().flatten().flatten() {
                out.write(format!("{sql};\n").as_bytes()).await?;
            }
        }
        let has_counter = table.create.to_ascii_uppercase().contains("AUTOINCREMENT");
        if options.has_data() && has_counter {
            let list = session
                .texts(&format!(
                    "SELECT seq FROM {place}.sqlite_sequence WHERE name = {name}"
                ))
                .await?;
            for seq in list.into_iter().flatten().flatten() {
                let text = format!(
                    "DELETE FROM sqlite_sequence WHERE name = {name};\nINSERT INTO sqlite_sequence (name, seq) VALUES ({name}, {seq});\n"
                );
                out.write(text.as_bytes()).await?;
            }
        }
    }
    Ok(())
}

/// Holds the state of the database still for this session, and writes the first lines.
async fn start(session: &Session, schema: &str, out: &mut Output) -> Result<()> {
    let is_mysql = session.dialect().engine.is_mysql();
    let begin: &[&str] = if is_mysql {
        &[
            "SET SESSION time_zone = '+00:00'",
            "SET SESSION TRANSACTION ISOLATION LEVEL REPEATABLE READ",
            "START TRANSACTION WITH CONSISTENT SNAPSHOT",
        ]
    } else {
        &["BEGIN"]
    };
    for statement in begin {
        session.execute(statement).await?;
    }
    let server = session.server();
    let head = format!(
        "-- rownook, {} {}, {}\n",
        server.engine.name(),
        server.version,
        printable(schema)
    );
    out.write(head.as_bytes()).await?;
    let start = if is_mysql {
        "SET NAMES utf8mb4;\nSET time_zone = '+00:00';\nSET foreign_key_checks = 0;\nSET unique_checks = 0;\nSET sql_mode = 'NO_AUTO_VALUE_ON_ZERO';\n"
    } else {
        "PRAGMA foreign_keys = OFF;\nBEGIN;\n"
    };
    out.write(start.as_bytes()).await?;
    Ok(())
}

/// Writes tables and views, as statements that make them again. The session is used for this alone.
pub async fn sql(
    session: &Session,
    schema: &str,
    names: &[String],
    options: &Options,
    mut out: Output,
    job: &Job,
) -> Result<Report> {
    let dialect = session.dialect();
    if dialect.engine == Engine::Postgres {
        return postgres::sql(session, schema, names, options, out, job).await;
    }
    let is_mysql = dialect.engine.is_mysql();
    start(session, schema, &mut out).await?;
    let mut report = Report::default();
    let mut tables = Vec::new();
    let mut views = Vec::new();
    for name in names {
        job.check()?;
        let table = session.table(schema, name).await?;
        if table.create.is_empty() {
            report
                .left_out
                .push(format!("{name}: no right to see how it is made"));
        } else if table
            .create
            .to_ascii_uppercase()
            .starts_with("CREATE VIRTUAL")
        {
            report.left_out.push(format!("{name}: a virtual table"));
        } else if table
            .create
            .to_ascii_uppercase()
            .starts_with("CREATE SEQUENCE")
        {
            report.left_out.push(format!("{name}: a sequence"));
        } else if table.kind == TableKind::View {
            views.push((table.name, table.create));
        } else {
            tables.push(table);
        }
    }
    job.expect(tables.iter().filter_map(|table| table.rows).sum());
    for table in &tables {
        let name = dialect.name(&table.name);
        out.write(b"\n").await?;
        if options.has_structure() {
            if options.replace {
                out.write(format!("DROP TABLE IF EXISTS {name};\n").as_bytes())
                    .await?;
            }
            out.write(format!("{};\n", table.create).as_bytes()).await?;
        }
        if options.has_data() {
            report.rows += rows(session, table, &mut out, job).await?;
        }
        report.tables += 1;
    }
    if is_mysql && options.has_structure() {
        out.write(b"\n").await?;
        mysql_extras(session, schema, &tables, options, &mut out, &mut report).await?;
    }
    if dialect.engine == Engine::Sqlite {
        sqlite_extras(session, schema, &tables, options, &mut out).await?;
    }
    if options.has_structure() {
        for (name, create) in in_order(views, dialect) {
            if options.replace {
                out.write(format!("DROP VIEW IF EXISTS {};\n", dialect.name(&name)).as_bytes())
                    .await?;
            }
            out.write(format!("{create};\n").as_bytes()).await?;
            report.views += 1;
        }
    }
    let end = if is_mysql {
        "SET foreign_key_checks = 1;\nSET unique_checks = 1;\n"
    } else {
        "COMMIT;\n"
    };
    let last = format!(
        "\n{end}-- complete: {} tables, {} rows\n",
        report.tables, report.rows
    );
    out.write(last.as_bytes()).await?;
    session.execute("COMMIT").await?;
    report.bytes = out.finish().await?;
    Ok(report)
}

/// Writes what a statement returns as CSV or JSON.
pub async fn result(
    session: &Session,
    statement: &str,
    columns: Option<&Table>,
    format: Format,
    mut out: Output,
    job: &Job,
) -> Result<Report> {
    let dialect = session.dialect();
    let (sender, mut events) = mpsc::channel(4);
    let read = async {
        let mut report = Report::default();
        let mut kinds = Vec::new();
        let mut writer: Option<Writer> = None;
        while let Some(event) = events.recv().await {
            match event {
                Event::Columns(found) => {
                    if writer.is_some() {
                        return Err(Problem::refused("More than one result"));
                    }
                    let names = found.iter().map(|column| column.name.clone()).collect();
                    kinds = found
                        .iter()
                        .map(|column| (column.kind, column.bits()))
                        .collect();
                    if let Some(table) = columns {
                        // An expression no longer says what the column is.
                        kinds = table
                            .columns
                            .iter()
                            .map(|column| {
                                let width = column
                                    .length
                                    .and_then(|length| usize::try_from(length).ok());
                                (column.kind, width.unwrap_or(0))
                            })
                            .collect();
                    }
                    let name = dialect.name(columns.map_or("result", |table| &table.name));
                    writer = Some(Writer::new(format, dialect, &name, names));
                }
                Event::Rows(rows) => {
                    let Some(writer) = &mut writer else {
                        continue;
                    };
                    for row in 0..rows.len() {
                        let cells: Vec<Cell<'_>> = kinds
                            .iter()
                            .enumerate()
                            .map(|(at, (kind, width))| Cell {
                                kind: *kind,
                                width: *width,
                                tag: rows.tag(row, at),
                                bytes: rows.cell(row, at),
                            })
                            .collect();
                        writer.row(&cells)?;
                    }
                    out.write(writer.take().as_bytes()).await?;
                    report.rows += rows.len() as u64;
                    job.add_rows(rows.len() as u64);
                    job.check()?;
                }
                Event::Done(_) => {}
            }
        }
        let writer = writer.ok_or_else(|| Problem::refused("The statement returns no rows"))?;
        out.write(writer.finish().as_bytes()).await?;
        Ok((report, out))
    };
    let run = session.run(statement.as_bytes(), Limit::EVERYTHING, sender);
    let (mut report, out) = both(run, read).await?;
    report.bytes = out.finish().await?;
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn views_come_after_what_they_look_at() {
        let dialect = Dialect::new(Engine::MySql, false);
        let view = |name: &str, on: &str| {
            (
                name.to_owned(),
                format!("CREATE VIEW `{name}` AS SELECT * FROM `{on}`"),
            )
        };
        let views = vec![view("a", "b"), view("b", "c"), view("c", "t")];
        let names: Vec<String> = in_order(views, dialect)
            .into_iter()
            .map(|(name, _)| name)
            .collect();
        assert_eq!(names, ["c", "b", "a"]);
        let circle = vec![view("a", "b"), view("b", "a")];
        assert_eq!(in_order(circle, dialect).len(), 2);
    }

    #[test]
    fn the_mark_is_not_in_the_statement() {
        assert_eq!(delimiter("BEGIN SELECT 1; END"), ";;");
        assert_eq!(delimiter("BEGIN SELECT 1;; END"), "$$");
    }

    #[tokio::test]
    async fn a_file_has_its_name_when_it_is_complete() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("a.sql");
        std::fs::write(&path, "before").unwrap();
        let mut out = Output::create(path.clone()).await.unwrap();
        out.write(b"half").await.unwrap();
        drop(out);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "before");
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 1);
        let mut out = Output::create(path.clone()).await.unwrap();
        out.write(b"all").await.unwrap();
        assert_eq!(out.finish().await.unwrap(), 3);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "all");
    }
}
