//! What is known about a dump that is open, and the way to its rows.

use super::collate;
use super::define::{Default, Definition};
use super::read::Block;
use super::value::Writing;
use crate::catalog::{Entry, Table, TableKind, missing, sqlite as native};
use crate::session::{Engine, Problem, Result};
use crate::sql::quote::Dialect;
use crate::sqlite;
use crate::value::{Kind, single};
use crate::workspace::hold;
use rusqlite::config::DbConfig;
use rusqlite::functions::FunctionFlags;
use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
use rusqlite::types::ValueRef;
use rusqlite::{Connection, OpenFlags};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

const PATIENCE: Duration = Duration::from_secs(5);
/// The tables of our own next to those of the dump.
pub(super) const OWN: &str = "rownook ";
pub(super) const CHANGED: &str = "\"rownook changed\"";
pub(super) const PLACES: &str = "\"rownook places\"";
pub(super) const BLOCKS: &str = "\"rownook blocks\"";
/// Rows of one table have numbers below this, so that a table and a row fit in one number.
pub(super) const MOST_ROWS: i64 = 1 << 40;

/// How the rows of a block are written. Many blocks share one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Form {
    pub columns: Vec<usize>,
    pub writing: Writing,
    pub is_copy: bool,
}

/// A table of the dump, or one that was added to it.
#[derive(Clone, Debug)]
pub(super) struct Held {
    pub number: usize,
    pub definition: Definition,
    /// The rows that were in the file. They have the numbers up to this one.
    pub loaded: i64,
    /// The statement of a table that is not in the file.
    pub added: Option<String>,
    pub is_dropped: bool,
    /// Somebody dropped it here, so it is left out of what is saved.
    pub is_left_out: bool,
    /// Where its definition ends in the file.
    pub end: u64,
    /// The statements that make no sense without it.
    pub statements: Vec<(u64, u64)>,
}

impl Held {
    /// Its number, for a statement.
    pub(super) fn id(&self) -> i64 {
        i64::try_from(self.number).unwrap_or(i64::MAX)
    }

    pub(super) fn table(&self) -> &Table {
        &self.definition.table
    }

    /// The name of the number of a row.
    pub(super) fn row_number(&self) -> Result<&'static str> {
        crate::catalog::row_number(&self.table().columns).ok_or_else(|| {
            Problem::refused(format!(
                "{} has columns that are called like the number of a row",
                self.table().name
            ))
        })
    }

    pub(super) fn sql_name(&self) -> String {
        self.table().sql_name(dialect())
    }
}

/// Where the number of a sequence stands in the file.
#[derive(Clone, Debug)]
pub(super) struct Counter {
    pub sequence: String,
    pub start: u64,
    pub end: u64,
}

/// A schema of the dump, with the file of `SQLite` that holds its rows.
#[derive(Clone, Debug)]
pub(super) struct Schema {
    pub name: String,
    pub file: PathBuf,
}

/// What reading the dump found.
#[derive(Clone, Debug, Default)]
pub(super) struct Content {
    pub schemas: Vec<Schema>,
    pub tables: Vec<Held>,
    pub forms: Vec<Form>,
    pub counters: Vec<Counter>,
    /// What the file does at its end is written with these settings.
    pub last: Option<Writing>,
    pub last_schema: String,
    /// The one that names belong to at the start of the file.
    pub first_schema: String,
    pub remarks: Vec<String>,
}

/// A dump that is open.
#[derive(Debug)]
pub struct Dump {
    pub engine: Engine,
    /// The file that somebody chose.
    pub path: PathBuf,
    pub(super) about: (u64, Option<SystemTime>),
    /// The same as `path`, or what was packed in it.
    pub(super) source: PathBuf,
    pub(super) directory: super::open::Private,
    pub(super) content: Mutex<Content>,
    /// Counts what was changed, and up to where it was saved.
    revision: AtomicU64,
    saved: AtomicU64,
}

pub(super) fn dialect() -> Dialect {
    Dialect::new(Engine::Sqlite, true)
}

/// The file and when it was written, to see whether something else changed it.
pub(super) fn about(path: &Path) -> Result<(u64, Option<SystemTime>)> {
    let about = std::fs::metadata(path)
        .map_err(|error| Problem::refused(format!("{}: {error}", path.display())))?;
    Ok((about.len(), about.modified().ok()))
}

impl Dump {
    pub(super) fn new(
        engine: Engine,
        path: PathBuf,
        source: PathBuf,
        about: (u64, Option<SystemTime>),
        directory: super::open::Private,
        content: Content,
    ) -> Self {
        Self {
            engine,
            path,
            about,
            source,
            directory,
            content: Mutex::new(content),
            revision: AtomicU64::new(0),
            saved: AtomicU64::new(0),
        }
    }

    pub fn schemas(&self) -> Vec<String> {
        let content = hold(&self.content);
        let mut names: Vec<String> = content
            .schemas
            .iter()
            .map(|schema| schema.name.clone())
            .collect();
        if names.is_empty() {
            names.push("main".to_owned());
        }
        names
    }

    /// The directory with the copy.
    pub(crate) fn copy(&self) -> PathBuf {
        self.directory.path().to_owned()
    }

    pub fn remarks(&self) -> Vec<String> {
        hold(&self.content).remarks.clone()
    }

    fn with_tables<T>(&self, schema: &str, each: impl Fn(&Held) -> T) -> Vec<T> {
        let content = hold(&self.content);
        let mut tables: Vec<&Held> = content
            .tables
            .iter()
            .filter(|held| !held.is_dropped && held.table().schema == schema)
            .collect();
        tables.sort_by_key(|held| held.table().name.to_lowercase());
        tables.into_iter().map(each).collect()
    }

    pub fn entries(&self, schema: &str) -> Vec<Entry> {
        self.with_tables(schema, |held| Entry {
            name: held.table().name.clone(),
            kind: TableKind::Table,
            rows: u64::try_from(held.loaded).ok(),
            bytes: None,
        })
    }

    pub fn names(&self, schema: &str) -> Vec<(String, Vec<String>)> {
        self.with_tables(schema, |held| {
            let columns = held.table().columns.iter();
            (
                held.table().name.clone(),
                columns.map(|column| column.name.clone()).collect(),
            )
        })
    }

    pub fn table(&self, schema: &str, name: &str) -> Result<Table> {
        let content = hold(&self.content);
        let held = content
            .find(schema, name)
            .ok_or_else(|| missing(schema, name))?;
        let mut table = held.table().clone();
        for (column, default) in table.columns.iter_mut().zip(&held.definition.defaults) {
            column.counts = *default == Default::Count;
        }
        if table.identity().is_none() {
            native::number_rows(&mut table.columns, &mut table.keys);
        }
        table.rows = u64::try_from(held.loaded).ok();
        table.incoming = content
            .tables
            .iter()
            .filter(|other| !other.is_dropped)
            .flat_map(|other| &other.table().outgoing)
            .filter(|relation| relation.other_schema == schema && relation.other_table == name)
            .cloned()
            .collect();
        Ok(table)
    }

    /// The kind and the type of a column, by the name that its type has in the copy.
    pub(crate) fn kind(&self, declared: &str) -> Option<(Kind, String)> {
        let mut parts = declared.rsplit('_');
        let column: usize = parts.next()?.parse().ok()?;
        let table: usize = parts.next()?.parse().ok()?;
        let content = hold(&self.content);
        let column = content.tables.get(table)?.table().columns.get(column)?;
        Some((column.kind, column.type_name.clone()))
    }

    /// Somebody changed rows.
    pub(crate) fn touch(&self) {
        self.revision.fetch_add(1, Ordering::SeqCst);
    }

    pub(super) fn revision(&self) -> u64 {
        self.revision.load(Ordering::SeqCst)
    }

    pub(super) fn saved_at(&self, revision: u64) {
        self.saved.store(revision, Ordering::SeqCst);
    }

    /// There are changes that are only in the copy.
    pub fn is_unsaved(&self) -> bool {
        self.revision() != self.saved.load(Ordering::SeqCst)
    }

    /// The file as it was when it was opened.
    pub(super) fn open_source(&self) -> Result<File> {
        if about(&self.path)? != self.about {
            return Err(Problem::refused(format!(
                "{} was changed since it was opened",
                self.path.display()
            )));
        }
        File::open(&self.source)
            .map_err(|error| Problem::refused(format!("{}: {error}", self.source.display())))
    }

    /// A connection that can do everything, for work of our own.
    pub(super) fn connection(&self) -> Result<Connection> {
        let schemas = hold(&self.content).schemas.clone();
        attach(self.directory.path(), &schemas, None).map_err(|error| sqlite::explain(&error))
    }
}

impl Content {
    pub(super) fn find(&self, schema: &str, name: &str) -> Option<&Held> {
        let is_free = self
            .last
            .is_some_and(|writing| writing.engine == Engine::Sqlite);
        self.tables.iter().rev().find(|held| {
            let table = held.table();
            !held.is_dropped
                && table.schema == schema
                && (table.name == name || (is_free && table.name.eq_ignore_ascii_case(name)))
        })
    }
}

/// A value of the copy as text.
fn words(value: ValueRef<'_>) -> Option<String> {
    match value {
        ValueRef::Null => None,
        ValueRef::Integer(number) => Some(number.to_string()),
        ValueRef::Real(number) => Some(sqlite::real(number)),
        ValueRef::Text(bytes) | ValueRef::Blob(bytes) => {
            Some(String::from_utf8_lossy(bytes).into_owned())
        }
    }
}

/// Teaches a connection the orders of the copy.
fn teach(connection: &Connection) -> rusqlite::Result<()> {
    connection.create_collation("decimal", collate::decimal)?;
    connection.create_collation("single", collate::single)?;
    connection.create_collation("double", collate::double)?;
    connection.create_collation("moment", collate::moment)?;
    connection.create_collation("letters", collate::letters)?;
    connection.create_collation("time", collate::time)?;
    connection.create_collation("folded", collate::folded)?;
    connection.create_collation("padded", collate::padded)?;
    let plain = FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC;
    connection.create_scalar_function("rownook_has", 4, plain, |context| {
        let Some(text) = words(context.get_raw(0)) else {
            return Ok(None);
        };
        let part: String = context.get(1)?;
        Ok(Some(collate::has(
            &text,
            &part,
            context.get(2)?,
            context.get(3)?,
        )))
    })?;
    connection.create_scalar_function("rownook_single", 1, plain, |context| {
        let text = words(context.get_raw(0));
        Ok(text.map(|text| single(&text).unwrap_or(text)))
    })?;
    connection.create_scalar_function(
        "rownook_unknown_default",
        1,
        plain,
        |context| -> rusqlite::Result<i64> {
            let column: String = context.get(0)?;
            Err(rusqlite::Error::UserFunctionError(
                format!("{column}: only a server can work out what goes there by itself").into(),
            ))
        },
    )
}

/// Opens the files of all schemas on one connection. Names without a schema belong to `first`.
pub(super) fn attach(
    directory: &Path,
    schemas: &[Schema],
    first: Option<&str>,
) -> rusqlite::Result<Connection> {
    let access = OpenFlags::SQLITE_OPEN_READ_WRITE
        | OpenFlags::SQLITE_OPEN_CREATE
        | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    // The name `main` is taken by the file that a connection opens first.
    let main = schemas
        .iter()
        .find(|schema| schema.name == "main")
        .map_or_else(|| directory.join("empty"), |schema| schema.file.clone());
    let connection = Connection::open_with_flags(main, access)?;
    connection.busy_timeout(PATIENCE)?;
    teach(&connection)?;
    let (chosen, others): (Vec<&Schema>, Vec<&Schema>) = schemas
        .iter()
        .filter(|schema| schema.name != "main")
        .partition(|schema| Some(schema.name.as_str()) == first);
    for schema in chosen.into_iter().chain(others) {
        attach_one(&connection, schema)?;
    }
    connection.pragma_update(None, "recursive_triggers", true)?;
    // Without this a text in double quotes that is no column would be taken for one where a server refuses it.
    connection.set_db_config(DbConfig::SQLITE_DBCONFIG_DQS_DML, false)?;
    Ok(connection)
}

pub(super) fn attach_one(connection: &Connection, schema: &Schema) -> rusqlite::Result<()> {
    connection.execute(
        &format!("ATTACH ?1 AS {}", dialect().name(&schema.name)),
        [schema.file.to_string_lossy()],
    )?;
    Ok(())
}

fn may(context: &AuthContext<'_>) -> bool {
    let is_own =
        |name: &str| name.starts_with(OWN) || name.to_ascii_lowercase().starts_with("sqlite_");
    match context.action {
        AuthAction::Select
        | AuthAction::Read { .. }
        | AuthAction::Transaction { .. }
        | AuthAction::Savepoint { .. }
        | AuthAction::Function { .. }
        | AuthAction::Recursive => true,
        AuthAction::Insert { table_name }
        | AuthAction::Update { table_name, .. }
        | AuthAction::Delete { table_name } => context.accessor.is_some() || !is_own(table_name),
        _ => false,
    }
}

/// A connection for what somebody writes: it reads and changes rows, and does nothing else.
pub(crate) fn connect(dump: &Dump, first: Option<&str>) -> Result<Connection> {
    let schemas = hold(&dump.content).schemas.clone();
    let open = || {
        let mut connection = attach(dump.directory.path(), &schemas, first)?;
        connection.authorizer(Some(|context: AuthContext<'_>| {
            if may(&context) {
                Authorization::Allow
            } else {
                Authorization::Deny
            }
        }))?;
        Ok(connection)
    };
    open().map_err(|error: rusqlite::Error| sqlite::explain(&error))
}

impl From<&Block> for Form {
    fn from(block: &Block) -> Self {
        Self {
            columns: block.columns.clone(),
            writing: block.writing,
            is_copy: block.is_copy,
        }
    }
}
