//! Copies what a dump holds into files of `SQLite`, and sets up there what a server would watch over.

use super::copy::{
    BLOCKS, CHANGED, Content, Counter, Form, Held, MOST_ROWS, PLACES, Schema, attach_one, dialect,
};
use super::define::{Default, Definition, Later, default_of};
use super::read::{Block, KINDS, Visitor};
use super::value::{Charset, Stored, Writing};
use crate::catalog::{Relation, Table, TableColumn};
use crate::job::Job;
use crate::session::{Engine, Problem, Result};
use crate::sql::lexer::tokens;
use crate::sql::quote::Dialect;
use crate::sqlite::explain;
use crate::value::{Kind, hex};
use rusqlite::Connection;
use rusqlite::types::{Assign, ToSql, ValueRef};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::Arc;

/// As many schemas as one connection can hold.
const MOST_SCHEMAS: usize = 120;

impl ToSql for Stored {
    fn to_sql(&self, to: Assign) -> rusqlite::Result<()> {
        let value = match self {
            Self::Null => ValueRef::Null,
            Self::Integer(number) => ValueRef::Integer(*number),
            Self::Real(number) => ValueRef::Real(*number),
            Self::Text(text) | Self::Expression(text) => ValueRef::Text(text),
            Self::Bytes(bytes) => ValueRef::Blob(bytes),
        };
        value.to_sql(to)
    }
}

impl Stored {
    /// The form that the copy holds.
    pub(super) fn for_copy(self, kind: Kind) -> Self {
        match (kind, &self) {
            (Kind::Boolean, Self::Text(text)) => match text.as_slice() {
                b"true" | b"t" => Self::Integer(1),
                b"false" | b"f" => Self::Integer(0),
                _ => self,
            },
            _ => self,
        }
    }

    pub(super) fn sql(&self) -> Result<String> {
        Ok(match self {
            Self::Null => "NULL".to_owned(),
            Self::Integer(number) => number.to_string(),
            Self::Real(number) => crate::sql::quote::real(&crate::sqlite::real(*number)),
            Self::Bytes(bytes) => format!("X'{}'", hex(bytes)),
            Self::Text(text) | Self::Expression(text) => match std::str::from_utf8(text) {
                Ok(text) => dialect().text(text)?,
                Err(_) => format!("CAST(X'{}' AS TEXT)", hex(text)),
            },
        })
    }
}

fn is_exact(column: &TableColumn) -> bool {
    let collation = column.collation.as_deref().unwrap_or_default();
    ["_bin", "_cs", "binary"]
        .iter()
        .any(|end| collation.ends_with(end))
}

/// Which letters are the same when a part of a text is looked for: only the same ones, those of both sizes, or those
/// with other accents as well.
pub(crate) fn sameness(engine: Engine, column: &TableColumn) -> u8 {
    match engine {
        Engine::MySql | Engine::MariaDb if is_exact(column) => 0,
        Engine::MySql | Engine::MariaDb => 2,
        _ => 1,
    }
}

/// The type of a column in the copy and its order. The type decides what a query may compare the column with, and its
/// name leads back to the real one.
fn type_in_copy(engine: Engine, column: &TableColumn) -> (&'static str, Option<&'static str>) {
    let is_free = engine == Engine::Sqlite;
    let lower = column.type_name.to_lowercase();
    let collation = column.collation.as_deref().unwrap_or_default();
    if is_free {
        let order = ["NOCASE", "RTRIM"]
            .into_iter()
            .find(|known| known.eq_ignore_ascii_case(collation));
        let name = match column.kind {
            Kind::Integer => "INTEGER",
            Kind::Text => "TEXT",
            Kind::Double => "REAL",
            Kind::Other if !lower.is_empty() => "NUMERIC",
            _ => "BLOB",
        };
        return (name, order);
    }
    match column.kind {
        // Larger numbers than SQLite has would become inexact.
        Kind::Integer if lower.starts_with("bigint") && lower.contains("unsigned") => {
            ("TEXT", Some("decimal"))
        }
        Kind::Integer => ("INTEGER", None),
        Kind::Boolean => ("BOOLEAN", None),
        Kind::Decimal | Kind::Year => ("TEXT", Some("decimal")),
        Kind::Float => ("TEXT", Some("single")),
        Kind::Double => ("TEXT", Some("double")),
        Kind::Date | Kind::DateTime | Kind::Timestamp => ("TEXT", Some("moment")),
        Kind::Binary | Kind::Spatial => ("BLOB", None),
        Kind::Time if engine.is_mysql() => ("TEXT", Some("time")),
        Kind::Text | Kind::Choice if engine.is_mysql() => {
            let order = if collation.contains("_0900_") {
                "folded"
            } else {
                "padded"
            };
            ("TEXT", (!is_exact(column)).then_some(order))
        }
        // The file does not say how its server orders text.
        Kind::Text if collation != "C" && collation != "POSIX" => ("TEXT", Some("letters")),
        _ => ("TEXT", None),
    }
}

/// What a server puts in place of `CURRENT_TIMESTAMP`.
pub(super) fn now(engine: Engine, column: &TableColumn) -> &'static str {
    match (engine, column.kind) {
        (Engine::Sqlite, _) => {
            let said = column.default.as_deref().unwrap_or_default().to_lowercase();
            match said.as_str() {
                "current_date" => "date('now')",
                "current_time" => "time('now')",
                _ => "datetime('now')",
            }
        }
        (_, Kind::Date) => "date('now', 'localtime')",
        (_, Kind::Time) => "time('now', 'localtime')",
        // Dumps hold them in the time zone that is zero.
        (Engine::Postgres, Kind::Timestamp) => "(datetime('now') || '+00')",
        (_, Kind::Timestamp) => "datetime('now')",
        _ => "datetime('now', 'localtime')",
    }
}

/// How a value would be written in a file of this engine that says nothing about it.
pub(super) fn usual(engine: Engine) -> Writing {
    Writing {
        engine,
        escapes: engine.is_mysql(),
        charset: Charset::Utf8,
    }
}

/// Reads one value on its own, such as that of a default.
pub(super) fn value_of(engine: Engine, column: &TableColumn, text: &str) -> Stored {
    let pieces = tokens(Dialect::new(engine, false), text);
    let pieces: Vec<_> = pieces
        .iter()
        .map(|piece| (piece.token, &text.as_bytes()[piece.start..piece.end]))
        .collect();
    usual(engine)
        .read(column.kind, column.width(), text.as_bytes(), &pieces)
        .for_copy(column.kind)
}

fn default_in_copy(engine: Engine, column: &TableColumn, default: &Default) -> Result<String> {
    let unknown = || {
        let name = dialect().text(&column.name)?;
        Ok(format!(" DEFAULT (rownook_unknown_default({name}))"))
    };
    if column.generated {
        return Ok(String::new());
    }
    match default {
        Default::Missing | Default::Count => Ok(String::new()),
        Default::Now => Ok(format!(" DEFAULT ({})", now(engine, column))),
        Default::Expression(_) => unknown(),
        Default::Value(text) => match value_of(engine, column, text) {
            Stored::Expression(_) => unknown(),
            value => Ok(format!(" DEFAULT ({})", value.sql()?)),
        },
    }
}

/// The columns of a table as the copy has them.
pub(super) fn columns_in_copy(engine: Engine, held: &Held) -> Result<String> {
    let columns = held
        .table()
        .columns
        .iter()
        .zip(&held.definition.defaults)
        .enumerate()
        .map(|(place, (column, default))| {
            let (name, order) = type_in_copy(engine, column);
            let order = order.map_or_else(String::new, |order| format!(" COLLATE {order}"));
            Ok(format!(
                "{} {name}_{}_{place}{}{order}",
                dialect().name(&column.name),
                held.number,
                default_in_copy(engine, column, default)?
            ))
        })
        .collect::<Result<Vec<String>>>()?;
    Ok(columns.join(", "))
}

pub(super) fn create(connection: &Connection, engine: Engine, held: &Held) -> Result<()> {
    if held.table().columns.is_empty() {
        return Err(Problem::refused(format!(
            "{}: a table without columns cannot be shown",
            held.table().name
        )));
    }
    held.row_number()?;
    let columns = columns_in_copy(engine, held)?;
    connection
        .execute_batch(&format!("CREATE TABLE {} ({columns})", held.sql_name()))
        .map_err(|error| explain(&error))
}

/// A trigger under construction.
struct Watch<'a> {
    connection: &'a Connection,
    held: &'a Held,
    count: usize,
}

impl Watch<'_> {
    fn add(&mut self, event: &str, statements: &[String]) -> Result<()> {
        self.count += 1;
        let name = format!("rownook {} {}", self.held.number, self.count);
        let text = format!(
            "CREATE TRIGGER {}.{} AFTER {event} BEGIN {}; END",
            dialect().name(&self.held.table().schema),
            dialect().name(&name),
            statements.join("; ")
        );
        self.connection
            .execute_batch(&text)
            .map_err(|error| explain(&error))
    }
}

/// Refuses a statement, when what follows is found.
fn refuse(message: &str, condition: &str) -> Result<String> {
    let message = dialect().text(message)?;
    Ok(format!("SELECT RAISE(ABORT, {message}) WHERE {condition}"))
}

fn note(held: &Held, row: &str) -> String {
    let number = held.number;
    // The way that a statement treats conflicts would count for the one in here too, so there must be none.
    format!(
        "INSERT INTO {CHANGED} SELECT {number}, {row} WHERE NOT EXISTS (SELECT 1 FROM {CHANGED} WHERE held = {number} AND id = {row})"
    )
}

/// Lets the copy note what changes, count on, and refuse what the server would refuse.
pub(super) fn watch(connection: &Connection, held: &Held, all: &[Held]) -> Result<()> {
    let name = |name: &str| dialect().name(name);
    let table = held.table();
    let own = name(&table.name);
    let row = held.row_number()?;
    let mut watch = Watch {
        connection,
        held,
        count: 0,
    };
    let mut inserted = vec![note(held, &format!("NEW.{row}"))];
    let mut updated = vec![
        note(held, &format!("OLD.{row}")),
        note(held, &format!("NEW.{row}")),
    ];
    for (column, default) in table.columns.iter().zip(&held.definition.defaults) {
        let quoted = name(&column.name);
        if *default == Default::Count {
            inserted.push(format!(
                "UPDATE {own} SET {quoted} = (SELECT COALESCE(MAX(CAST({quoted} AS INTEGER)), 0) + 1 FROM {own}) WHERE {row} = NEW.{row} AND {quoted} IS NULL"
            ));
        }
        if !column.nullable && !column.generated {
            let refusal = refuse(
                &format!("{} cannot be NULL", column.name),
                &format!("NEW.{quoted} IS NULL"),
            )?;
            if *default != Default::Count {
                inserted.push(refusal.clone());
            }
            updated.push(refusal);
        }
    }
    watch.add(&format!("INSERT ON {own}"), &inserted)?;
    watch.add(&format!("UPDATE ON {own}"), &updated)?;
    watch.add(
        &format!("DELETE ON {own}"),
        &[note(held, &format!("OLD.{row}"))],
    )?;
    for relation in &table.outgoing {
        if partner(all, relation).is_some() {
            follow(&mut watch, relation)?;
        }
    }
    Ok(())
}

fn partner<'a>(all: &'a [Held], relation: &Relation) -> Option<&'a Held> {
    all.iter().rev().find(|other| {
        !other.is_dropped
            && relation.schema == relation.other_schema
            && other.table().schema == relation.other_schema
            && other.table().name == relation.other_table
            && !relation.columns.is_empty()
            && relation.columns.len() == relation.other_columns.len()
            && relation
                .other_columns
                .iter()
                .all(|name| other.table().column(name).is_some())
    })
}

/// Watches over a relation from both of its ends.
fn follow(watch: &mut Watch<'_>, relation: &Relation) -> Result<()> {
    let name = |name: &str| dialect().name(name);
    let own = name(&relation.table);
    let other = name(&relation.other_table);
    let pairs: Vec<(String, String)> = relation
        .columns
        .iter()
        .zip(&relation.other_columns)
        .map(|(column, other)| (name(column), name(other)))
        .collect();
    let join = |each: &dyn Fn(&(String, String)) -> String, between: &str| {
        pairs.iter().map(each).collect::<Vec<_>>().join(between)
    };
    let is_there = join(&|(column, _)| format!("NEW.{column} IS NOT NULL"), " AND ");
    let is_match = join(
        &|(column, other)| format!("{other} = NEW.{column}"),
        " AND ",
    );
    let orphan = refuse(
        &format!(
            "There is no row in {} for this one in {}",
            relation.other_table, relation.table
        ),
        &format!("{is_there} AND NOT EXISTS (SELECT 1 FROM {other} WHERE {is_match})"),
    )?;
    let columns = join(&|(column, _)| column.clone(), ", ");
    watch.add(&format!("INSERT ON {own}"), std::slice::from_ref(&orphan))?;
    watch.add(&format!("UPDATE OF {columns} ON {own}"), &[orphan])?;

    let children = join(
        &|(column, other)| format!("{column} = OLD.{other}"),
        " AND ",
    );
    let used = refuse(
        &format!("Rows in {} refer to this one", relation.table),
        &format!("EXISTS (SELECT 1 FROM {own} WHERE {children})"),
    )?;
    let empty = join(&|(column, _)| format!("{column} = NULL"), ", ");
    let deleted = match relation.on_delete.as_str() {
        "CASCADE" => format!("DELETE FROM {own} WHERE {children}"),
        "SET NULL" => format!("UPDATE {own} SET {empty} WHERE {children}"),
        _ => used.clone(),
    };
    watch.add(&format!("DELETE ON {other}"), &[deleted])?;
    let changed = match relation.on_update.as_str() {
        "CASCADE" => {
            let values = join(&|(column, other)| format!("{column} = NEW.{other}"), ", ");
            format!("UPDATE {own} SET {values} WHERE {children}")
        }
        "SET NULL" => format!("UPDATE {own} SET {empty} WHERE {children}"),
        _ => used,
    };
    let keys = join(&|(_, other)| other.clone(), ", ");
    let differs = join(
        &|(_, other)| format!("OLD.{other} IS NOT NEW.{other}"),
        " OR ",
    );
    watch.add(
        &format!("UPDATE OF {keys} ON {other} WHEN {differs}"),
        &[changed],
    )
}

/// Makes the keys of a table count. Returns what is wrong with its rows.
pub(super) fn index(connection: &Connection, held: &mut Held) -> Result<Vec<String>> {
    let number = held.number;
    let schema = dialect().name(&held.table().schema);
    let own = dialect().name(&held.table().name);
    let table = &mut held.definition.table;
    let mut remarks = Vec::new();
    let mut count = 0;
    let mut add = |unique: &str, columns: &[&String]| {
        count += 1;
        let names: Vec<String> = columns.iter().map(|name| dialect().name(name)).collect();
        connection.execute_batch(&format!(
            "CREATE {unique} INDEX {schema}.\"rownook {number} key {count}\" ON {own} ({})",
            names.join(", ")
        ))
    };
    for key in table.keys.iter_mut().filter(|key| key.unique) {
        let columns: Vec<&String> = key.columns.iter().flatten().collect();
        if columns.is_empty() || columns.len() != key.columns.len() {
            continue;
        }
        if let Err(error) = add("UNIQUE", &columns) {
            let rusqlite::Error::SqliteFailure(code, _) = &error else {
                return Err(explain(&error));
            };
            if code.code != rusqlite::ErrorCode::ConstraintViolation {
                return Err(explain(&error));
            }
            remarks.push(format!(
                "{}: several rows have the same {}",
                table.name,
                key.shown.join(", ")
            ));
            key.unique = false;
            key.primary = false;
        }
    }
    for relation in &table.outgoing {
        let columns: Vec<&String> = relation.columns.iter().collect();
        if !columns.is_empty()
            && columns
                .iter()
                .all(|name| table.columns.iter().any(|column| column.name == **name))
        {
            add("", &columns).map_err(|error| explain(&error))?;
        }
    }
    Ok(remarks)
}

/// A relation that names no columns means the primary key of the other table.
pub(super) fn complete(tables: &mut [Held]) {
    let keys: HashMap<(String, String), Vec<String>> = tables
        .iter()
        .filter(|held| !held.is_dropped)
        .filter_map(|held| {
            let table = held.table();
            let key = table.keys.iter().find(|key| key.primary)?;
            let columns = key.columns.iter().flatten().cloned().collect();
            Some(((table.schema.clone(), table.name.clone()), columns))
        })
        .collect();
    for relation in tables
        .iter_mut()
        .flat_map(|held| &mut held.definition.table.outgoing)
    {
        if relation.other_columns.is_empty() {
            let place = (relation.other_schema.clone(), relation.other_table.clone());
            relation.other_columns = keys.get(&place).cloned().unwrap_or_default();
        }
    }
}

pub(super) fn prepare(connection: &Connection, schema: &str) -> Result<()> {
    let schema = dialect().name(schema);
    connection
        .execute_batch(&format!(
            "CREATE TABLE {schema}.{PLACES} (number INTEGER PRIMARY KEY, at INTEGER, size INTEGER, given INTEGER);
             CREATE TABLE {schema}.{BLOCKS} (start INTEGER PRIMARY KEY, end INTEGER, held INTEGER, first INTEGER, last INTEGER, form INTEGER);
             CREATE TABLE {schema}.{CHANGED} (held INTEGER, id INTEGER, PRIMARY KEY (held, id)) WITHOUT ROWID"
        ))
        .map_err(|error| explain(&error))
}

/// The columns that the rows of a file leave out and that a server would not leave empty. `None` stands for one that
/// counts. The others show what the server would work out.
pub(super) fn left_open(held: &Held, columns: &[usize]) -> Vec<(usize, Option<Stored>)> {
    let mut found: Vec<(usize, Option<Stored>)> = Vec::new();
    for (place, column) in held.table().columns.iter().enumerate() {
        if columns.contains(&place) || column.generated {
            continue;
        }
        let shown = || Stored::Expression(column.default.clone().unwrap_or_default().into_bytes());
        match held.definition.defaults[place] {
            Default::Count if found.iter().all(|(_, value)| value.is_some()) => {
                found.push((place, None));
            }
            Default::Now | Default::Expression(_) => found.push((place, Some(shown()))),
            _ => {}
        }
    }
    found
}

/// How the rows of the block that is read now go into the copy.
struct Insert {
    table: usize,
    columns: Vec<usize>,
    open: Vec<(usize, Option<Stored>)>,
    statement: String,
}

pub(super) struct Loader<'a> {
    pub connection: Connection,
    pub engine: Engine,
    pub directory: PathBuf,
    pub job: &'a Arc<Job>,
    pub content: Content,
    insert: Option<Insert>,
    /// The first row of that block.
    first: i64,
    /// What names a table before the table is there.
    early: HashMap<(String, String), Vec<(u64, u64)>>,
    highest: HashMap<usize, i64>,
    /// The columns that a server computes and whose values are in the file.
    computed: BTreeSet<(usize, usize)>,
    others: BTreeSet<(String, String)>,
    remarks: BTreeMap<String, u64>,
    expressions: BTreeMap<String, u64>,
    seen: u64,
}

fn many(count: u64, one: &str) -> String {
    match count {
        1 => format!("1 {one}"),
        count => format!("{count} {one}s"),
    }
}

impl<'a> Loader<'a> {
    pub(super) fn new(
        connection: Connection,
        engine: Engine,
        directory: PathBuf,
        job: &'a Arc<Job>,
    ) -> Self {
        Self {
            connection,
            engine,
            directory,
            job,
            content: Content {
                last: Some(usual(engine)),
                ..Content::default()
            },
            insert: None,
            first: 0,
            early: HashMap::new(),
            highest: HashMap::new(),
            computed: BTreeSet::new(),
            others: BTreeSet::new(),
            remarks: BTreeMap::new(),
            expressions: BTreeMap::new(),
            seen: 0,
        }
    }

    fn run(&self, statement: &str) -> Result<()> {
        self.connection
            .execute_batch(statement)
            .map_err(|error| explain(&error))
    }

    fn add_schema(&mut self, name: &str) -> Result<()> {
        if self
            .content
            .schemas
            .iter()
            .any(|schema| schema.name == name)
        {
            return Ok(());
        }
        if self.content.schemas.len() >= MOST_SCHEMAS {
            return Err(Problem::refused(format!(
                "The file holds more than {MOST_SCHEMAS} databases or schemas"
            )));
        }
        if name.eq_ignore_ascii_case("temp")
            || (name != "main" && name.eq_ignore_ascii_case("main"))
        {
            return Err(Problem::refused(format!(
                "A schema called {name} cannot be opened here"
            )));
        }
        let schema = Schema {
            name: name.to_owned(),
            file: self.directory.join(if name == "main" {
                "empty".to_owned()
            } else {
                format!("{}.db", self.content.schemas.len())
            }),
        };
        if name != "main" {
            // Nothing can be attached while a transaction is open.
            self.run("COMMIT")?;
            attach_one(&self.connection, &schema).map_err(|error| explain(&error))?;
            quicken(&self.connection, name)?;
            self.run("BEGIN")?;
        }
        prepare(&self.connection, name)?;
        self.content.schemas.push(schema);
        Ok(())
    }

    fn held(&mut self, schema: &str, name: &str) -> Option<&mut Held> {
        let number = self.content.find(schema, name)?.number;
        self.content.tables.get_mut(number)
    }

    fn drop_table(&mut self, schema: &str, name: &str) -> Result<()> {
        let Some(held) = self.held(schema, name) else {
            return Ok(());
        };
        held.is_dropped = true;
        let statement = format!("DROP TABLE {}", held.sql_name());
        self.insert = None;
        self.connection.flush_prepared_statement_cache();
        self.run(&statement)
    }

    /// The keys and rules, once every row is there.
    pub(super) fn finish(mut self, last: Writing, schema: &str) -> Result<Content> {
        self.run("COMMIT")?;
        self.connection.flush_prepared_statement_cache();
        for schema in &self.content.schemas {
            let name = dialect().name(&schema.name);
            // Keys that turn out to be none have to be taken back, which needs a journal.
            self.run(&format!("PRAGMA {name}.journal_mode = MEMORY"))?;
        }
        complete(&mut self.content.tables);
        // Each statement on its own would be written to the disk.
        self.run("BEGIN")?;
        for held in self
            .content
            .tables
            .iter_mut()
            .filter(|held| !held.is_dropped)
        {
            self.job.check()?;
            for remark in index(&self.connection, held)? {
                self.remarks.insert(remark, 1);
            }
        }
        for held in self.content.tables.iter().filter(|held| !held.is_dropped) {
            self.job.check()?;
            watch(&self.connection, held, &self.content.tables)?;
            for (place, column) in held.table().columns.iter().enumerate() {
                if !column.generated || self.computed.contains(&(held.number, place)) {
                    continue;
                }
                let remark = format!(
                    "{}.{}: only a server computes it",
                    held.table().name,
                    column.name
                );
                self.remarks.insert(remark, 1);
            }
        }
        self.run("COMMIT")?;
        for schema in &self.content.schemas {
            let name = dialect().name(&schema.name);
            self.run(&format!("PRAGMA {name}.journal_mode = WAL"))?;
        }
        let mut remarks = Vec::new();
        for kind in KINDS {
            let count = self
                .others
                .iter()
                .filter(|(other, _)| other == kind)
                .count();
            if count > 0 {
                remarks.push(format!(
                    "{} in the file, kept and not used here",
                    many(count as u64, kind)
                ));
            }
        }
        for (column, count) in &self.expressions {
            remarks.push(format!(
                "{column}: {} that only a server can work out, shown as written",
                many(*count, "value")
            ));
        }
        remarks.extend(self.remarks.into_iter().map(|(remark, count)| {
            if count == 1 {
                remark
            } else {
                format!("{remark}, {count} times")
            }
        }));
        self.content.remarks = remarks;
        self.content.last = Some(last);
        schema.clone_into(&mut self.content.last_schema);
        Ok(self.content)
    }
}

/// Nothing has to survive while the copy is made: when it fails, it is thrown away.
pub(super) fn quicken(connection: &Connection, schema: &str) -> Result<()> {
    let schema = dialect().name(schema);
    connection
        .execute_batch(&format!(
            "PRAGMA {schema}.journal_mode = OFF; PRAGMA {schema}.synchronous = OFF; PRAGMA {schema}.cache_size = -16000"
        ))
        .map_err(|error| explain(&error))
}

impl Visitor for Loader<'_> {
    fn table(&mut self, definition: Definition, start: u64, end: u64) -> Result<()> {
        let (schema, name) = (
            definition.table.schema.clone(),
            definition.table.name.clone(),
        );
        if self.content.find(&schema, &name).is_some() {
            return self.remark(format!("{name} is defined more than once"));
        }
        self.add_schema(&schema)?;
        let mut statements = self.early.remove(&(schema, name)).unwrap_or_default();
        statements.push((start, end));
        let held = Held {
            number: self.content.tables.len(),
            definition,
            loaded: 0,
            added: None,
            is_dropped: false,
            is_left_out: false,
            end,
            statements,
        };
        if let Err(problem) = create(&self.connection, self.engine, &held) {
            // One table that a copy cannot hold does not take the others along. It stays in the file.
            let name = &held.table().name;
            return self.remark(format!("{name} cannot be shown here: {problem}"));
        }
        self.content.tables.push(held);
        Ok(())
    }

    fn later(&mut self, schema: &str, name: &str, later: Later) -> Result<()> {
        // A column that changes after its rows were read keeps what they are read as.
        if let Some(held) = self.held(schema, name) {
            if let Later::Column(column, default) = &later
                && let Some(place) = held.table().column(&column.name)
            {
                let kept = held.definition.table.columns[place].clone();
                let nullable = kept.nullable && column.nullable;
                held.definition.table.columns[place] = TableColumn {
                    nullable,
                    extra: column.extra.clone(),
                    ..kept
                };
                held.definition.defaults[place] = default.clone();
            } else {
                held.definition.add(later);
            }
        }
        Ok(())
    }

    fn other(&mut self, kind: &str, schema: &str, name: &str) -> Result<()> {
        // Older programs write a table first to hold the place of a view.
        if kind == "view"
            && self
                .content
                .find(schema, name)
                .is_some_and(|held| held.loaded == 0)
        {
            self.drop_table(schema, name)?;
        }
        self.others
            .insert((kind.to_owned(), format!("{schema}.{name}")));
        Ok(())
    }

    fn find(&self, schema: &str, name: &str) -> Option<&Table> {
        self.content.find(schema, name).map(Held::table)
    }

    fn row(
        &mut self,
        schema: &str,
        name: &str,
        columns: &[usize],
        values: Vec<Stored>,
        (start, end): (u64, u64),
    ) -> Result<()> {
        let is_known = self
            .insert
            .as_ref()
            .is_some_and(|insert| insert.columns == columns);
        if !is_known {
            let held = self
                .content
                .find(schema, name)
                .ok_or_else(|| Problem::refused("The rows have no table"))?;
            let table = held.table();
            let mut names = vec![held.row_number()?.to_owned()];
            let open = left_open(held, columns);
            names.extend(
                columns
                    .iter()
                    .chain(open.iter().map(|(place, _)| place))
                    .map(|place| dialect().name(&table.columns[*place].name)),
            );
            let marks = vec!["?"; names.len()];
            let statement = format!(
                "INSERT INTO {} ({}) VALUES ({})",
                held.sql_name(),
                names.join(", "),
                marks.join(", ")
            );
            self.first = held.loaded + 1;
            self.insert = Some(Insert {
                table: held.number,
                columns: columns.to_vec(),
                open,
                statement,
            });
        }
        let Some(insert) = &self.insert else {
            return Ok(());
        };
        let number = insert.table;
        let held = &mut self.content.tables[number];
        held.loaded += 1;
        if held.loaded >= MOST_ROWS {
            return Err(Problem::refused("A table of the file has too many rows"));
        }
        let mut cells = vec![Stored::Integer(held.loaded)];
        let mut given = None;
        let open = insert.open.iter();
        let open = open.map(|(place, value)| (place, value.clone().unwrap_or(Stored::Null)));
        for (place, value) in columns.iter().zip(values).chain(open) {
            let column = &held.definition.table.columns[*place];
            if column.generated {
                // `DEFAULT` stands where no value is.
                if matches!(value, Stored::Expression(_)) {
                    cells.push(Stored::Null);
                    continue;
                }
                self.computed.insert((number, *place));
            }
            if matches!(value, Stored::Expression(_)) {
                let name = format!("{}.{}", held.definition.table.name, column.name);
                *self.expressions.entry(name).or_default() += 1;
            }
            let mut value = value.for_copy(column.kind);
            if held.definition.defaults[*place] == Default::Count {
                // The server would count on here.
                let highest = self.highest.entry(number).or_default();
                if value == Stored::Null {
                    given = Some(highest.saturating_add(1));
                    value = Stored::Integer(highest.saturating_add(1));
                }
                if let Stored::Integer(number) = value {
                    *highest = number.max(*highest);
                }
            }
            cells.push(value);
        }
        let mut insert = self
            .connection
            .prepare_cached(&insert.statement)
            .map_err(|error| explain(&error))?;
        insert
            .execute(rusqlite::params_from_iter(&cells))
            .map_err(|error| explain(&error))?;
        let mut place = self
            .connection
            .prepare_cached(&format!(
                "INSERT INTO {}.{PLACES} VALUES (?1, ?2, ?3, ?4)",
                dialect().name(schema)
            ))
            .map_err(|error| explain(&error))?;
        let number = place_of(number, held.loaded);
        place
            .execute((
                number,
                start.cast_signed(),
                (end - start).cast_signed(),
                given,
            ))
            .map_err(|error| explain(&error))?;
        self.job.add_rows(1);
        Ok(())
    }

    fn end_of_rows(&mut self, schema: &str, name: &str, block: Block) -> Result<()> {
        let insert = self.insert.take();
        let Some(held) = self.content.find(schema, name) else {
            return Ok(());
        };
        let first = insert.map_or(held.loaded + 1, |_| self.first);
        let form = Form::from(&block);
        let place = self.content.forms.iter().position(|known| *known == form);
        let place = place.unwrap_or(self.content.forms.len());
        let numbers = (
            block.start.cast_signed(),
            block.end.cast_signed(),
            held.id(),
            first,
            held.loaded,
            i64::try_from(place).unwrap_or(i64::MAX),
        );
        if place == self.content.forms.len() {
            self.content.forms.push(form);
        }
        self.connection
            .prepare_cached(&format!(
                "INSERT INTO {}.{BLOCKS} VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                dialect().name(schema)
            ))
            .and_then(|mut statement| statement.execute(numbers))
            .map_err(|error| explain(&error))?;
        Ok(())
    }

    fn concerns(&mut self, schema: &str, name: &str, start: u64, end: u64) -> Result<()> {
        if let Some(held) = self.held(schema, name) {
            if held.statements.last() != Some(&(start, end)) {
                held.statements.push((start, end));
            }
        } else {
            self.early
                .entry((schema.to_owned(), name.to_owned()))
                .or_default()
                .push((start, end));
        }
        Ok(())
    }

    fn dropped(&mut self, schema: &str, name: &str) -> Result<()> {
        self.drop_table(schema, name)
    }

    fn counter(&mut self, sequence: String, start: u64, end: u64) -> Result<()> {
        self.content.counters.push(Counter {
            sequence,
            start,
            end,
        });
        Ok(())
    }

    fn remark(&mut self, text: String) -> Result<()> {
        *self.remarks.entry(text).or_default() += 1;
        Ok(())
    }

    fn progress(&mut self, place: u64) -> Result<()> {
        self.job.check()?;
        self.job.add_bytes(place.saturating_sub(self.seen));
        self.seen = self.seen.max(place);
        Ok(())
    }
}

/// One number for a table and a row of it.
pub(super) fn place_of(table: usize, row: i64) -> i64 {
    i64::try_from(table).unwrap_or(0) * MOST_ROWS + row
}

/// Reads what `CREATE TABLE` says, for a table that is added here.
pub(super) fn default_text(engine: Engine, column: &TableColumn) -> Default {
    column.default.as_deref().map_or(Default::Missing, |text| {
        default_of(Dialect::new(engine, false), text)
    })
}
