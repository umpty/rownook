//! What a database holds: schemas, tables, and what they are made of.

pub(crate) mod mysql;
pub(crate) mod postgres;
pub(crate) mod sqlite;

use crate::dump::Dump;
use crate::session::{Problem, Result, Session};
use crate::sql::quote::Dialect;
use crate::value::Kind;
use serde::Serialize;
use std::sync::Arc;

/// One row of an answer to a question about the catalogue.
type Row = Vec<Option<String>>;

fn text(row: &mut Row, at: usize) -> String {
    row.get_mut(at).and_then(Option::take).unwrap_or_default()
}

fn number(row: &Row, at: usize) -> Option<u64> {
    row.get(at)?.as_deref()?.parse().ok()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum TableKind {
    Table,
    View,
    /// Belongs to the server itself.
    System,
}

/// A table in the list.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Entry {
    pub name: String,
    pub kind: TableKind,
    /// What the server guesses. Only a count knows.
    pub rows: Option<u64>,
    pub bytes: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct TableColumn {
    pub name: String,
    pub kind: Kind,
    /// The whole type, such as `decimal(12,2) unsigned`.
    #[serde(rename = "type")]
    pub type_name: String,
    /// How many characters or bytes fit, or how many bits.
    pub length: Option<u64>,
    pub nullable: bool,
    pub default: Option<String>,
    /// The server fills it: by counting, by itself or from other columns.
    pub extra: String,
    pub generated: bool,
    pub counts: bool,
    pub choices: Vec<String>,
    pub collation: Option<String>,
    pub comment: String,
}

impl TableColumn {
    /// How many digits a `BIT` has, or how many characters fit elsewhere. Zero when nobody knows.
    pub fn width(&self) -> usize {
        self.length
            .and_then(|length| usize::try_from(length).ok())
            .unwrap_or(0)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Key {
    pub name: String,
    /// The columns in order. An expression has no name.
    pub columns: Vec<Option<String>>,
    /// The columns as they are shown, with lengths and directions.
    pub shown: Vec<String>,
    pub unique: bool,
    pub primary: bool,
    #[serde(rename = "type")]
    pub type_name: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Relation {
    pub name: String,
    pub schema: String,
    pub table: String,
    pub columns: Vec<String>,
    pub other_schema: String,
    pub other_table: String,
    pub other_columns: Vec<String>,
    pub on_update: String,
    pub on_delete: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Trigger {
    pub name: String,
    pub timing: String,
    pub event: String,
    pub statement: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Table {
    pub schema: String,
    pub name: String,
    pub kind: TableKind,
    /// How the server keeps it, such as `InnoDB`.
    pub storage: String,
    /// Several changes can be taken back together.
    pub transactional: bool,
    pub rows: Option<u64>,
    pub columns: Vec<TableColumn>,
    pub keys: Vec<Key>,
    /// The tables it refers to.
    pub outgoing: Vec<Relation>,
    /// The tables that refer to it.
    pub incoming: Vec<Relation>,
    pub triggers: Vec<Trigger>,
    pub create: String,
    pub comment: String,
}

impl Table {
    pub fn column(&self, name: &str) -> Option<usize> {
        self.columns.iter().position(|column| column.name == name)
    }

    /// The columns that name one row for certain: the primary key, or a unique key that cannot be `NULL`.
    pub fn identity(&self) -> Option<Vec<usize>> {
        if self.kind != TableKind::Table {
            return None;
        }
        let mut keys: Vec<(bool, Vec<usize>)> = self
            .keys
            .iter()
            .filter(|key| key.unique && !key.columns.is_empty())
            .filter_map(|key| {
                let columns = key
                    .columns
                    .iter()
                    .map(|name| {
                        let place = self.column(name.as_deref()?)?;
                        let column = &self.columns[place];
                        (!column.nullable && column.kind != Kind::Spatial).then_some(place)
                    })
                    .collect::<Option<Vec<usize>>>()?;
                Some((key.primary, columns))
            })
            .collect();
        keys.sort_by_key(|(primary, columns)| (!primary, columns.len()));
        keys.into_iter().next().map(|(_, columns)| columns)
    }

    pub fn sql_name(&self, dialect: Dialect) -> String {
        dialect.table(Some(&self.schema), &self.name)
    }
}

/// A name for the number of a row that no column has.
pub(crate) fn row_number<'a>(columns: &[TableColumn]) -> Option<&'a str> {
    ["rowid", "_rowid_", "oid"].into_iter().find(|name| {
        !columns
            .iter()
            .any(|column| column.name.eq_ignore_ascii_case(name))
    })
}

impl Session {
    fn copy(&self) -> Option<&Arc<Dump>> {
        match self {
            Self::Sqlite(session) => session.copy(),
            _ => None,
        }
    }

    pub fn dialect(&self) -> Dialect {
        Dialect {
            engine: self.server().engine,
            plain_backslash: self.has_plain_backslash(),
            copy_of: self.copy().map(|copy| copy.engine),
        }
    }

    pub async fn schemas(&self) -> Result<Vec<String>> {
        if let Some(copy) = self.copy() {
            return Ok(copy.schemas());
        }
        match self {
            Self::MySql(_) => mysql::schemas(self).await,
            Self::Postgres(_) => postgres::schemas(self).await,
            Self::Sqlite(_) => sqlite::schemas(self).await,
        }
    }

    /// The schema that a name without one belongs to.
    pub async fn current_schema(&self) -> Result<Option<String>> {
        let answer = match self {
            Self::MySql(_) => self.texts("SELECT DATABASE()").await?,
            Self::Postgres(_) => self.texts("SELECT pg_catalog.current_schema()").await?,
            Self::Sqlite(session) => {
                let copy = session.copy().map(|copy| copy.schemas());
                let first = copy.and_then(|schemas| schemas.into_iter().next());
                return Ok(Some(first.unwrap_or_else(|| "main".to_owned())));
            }
        };
        Ok(answer
            .into_iter()
            .next()
            .and_then(|row| row.into_iter().next()?))
    }

    /// The time zone in which moments are shown, when there is one.
    pub async fn time_zone(&self) -> Result<Option<String>> {
        const QUESTION: &str =
            "SELECT IF(@@session.time_zone = 'SYSTEM', @@system_time_zone, @@session.time_zone)";
        let answer = match self {
            Self::MySql(_) => self.texts(QUESTION).await?,
            Self::Postgres(_) => {
                self.texts("SELECT pg_catalog.current_setting('TimeZone')")
                    .await?
            }
            Self::Sqlite(_) => return Ok(None),
        };
        Ok(answer
            .into_iter()
            .next()
            .and_then(|row| row.into_iter().next()?))
    }

    pub async fn tables(&self, schema: &str) -> Result<Vec<Entry>> {
        if let Some(copy) = self.copy() {
            return Ok(copy.entries(schema));
        }
        match self {
            Self::MySql(_) => mysql::tables(self, schema).await,
            Self::Postgres(_) => postgres::tables(self, schema).await,
            Self::Sqlite(_) => sqlite::tables(self, schema).await,
        }
    }

    pub async fn table(&self, schema: &str, name: &str) -> Result<Table> {
        if let Some(copy) = self.copy() {
            return copy.table(schema, name);
        }
        match self {
            Self::MySql(_) => mysql::table(self, schema, name).await,
            Self::Postgres(_) => postgres::table(self, schema, name).await,
            Self::Sqlite(_) => sqlite::table(self, schema, name).await,
        }
    }

    /// The names of all columns of a schema, by table.
    pub async fn names(&self, schema: &str) -> Result<Vec<(String, Vec<String>)>> {
        if let Some(copy) = self.copy() {
            return Ok(copy.names(schema));
        }
        match self {
            Self::MySql(_) => mysql::names(self, schema).await,
            Self::Postgres(_) => postgres::names(self, schema).await,
            Self::Sqlite(_) => sqlite::names(self, schema).await,
        }
    }
}

pub(crate) fn missing(schema: &str, name: &str) -> Problem {
    Problem::refused(format!("There is no table {schema}.{name}"))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn column(name: &str, kind: Kind) -> TableColumn {
        TableColumn {
            name: name.to_owned(),
            kind,
            type_name: String::new(),
            length: None,
            nullable: false,
            default: None,
            extra: String::new(),
            generated: false,
            counts: false,
            choices: Vec::new(),
            collation: None,
            comment: String::new(),
        }
    }

    pub(crate) fn key(columns: &[&str], unique: bool, primary: bool) -> Key {
        Key {
            name: "k".to_owned(),
            columns: columns
                .iter()
                .map(|name| Some((*name).to_owned()))
                .collect(),
            shown: Vec::new(),
            unique,
            primary,
            type_name: "BTREE".to_owned(),
        }
    }

    pub(crate) fn table(columns: Vec<TableColumn>, keys: Vec<Key>) -> Table {
        Table {
            schema: "shop".to_owned(),
            name: "t".to_owned(),
            kind: TableKind::Table,
            storage: "InnoDB".to_owned(),
            transactional: true,
            rows: None,
            columns,
            keys,
            outgoing: Vec::new(),
            incoming: Vec::new(),
            triggers: Vec::new(),
            create: String::new(),
            comment: String::new(),
        }
    }

    #[test]
    fn only_a_key_without_null_names_a_row() {
        let columns = || vec![column("a", Kind::Integer), column("b", Kind::Integer)];
        let one = table(
            columns(),
            vec![key(&["b"], true, false), key(&["a"], true, true)],
        );
        assert_eq!(one.identity(), Some(vec![0]));
        let mut nullable = table(columns(), vec![key(&["a"], true, false)]);
        nullable.columns[0].nullable = true;
        assert_eq!(nullable.identity(), None);
        let not_unique = table(columns(), vec![key(&["a"], false, false)]);
        assert_eq!(not_unique.identity(), None);
        let mut expression = table(columns(), vec![key(&["a"], true, false)]);
        expression.keys[0].columns.push(None);
        assert_eq!(expression.identity(), None);
        let mut view = table(columns(), vec![key(&["a"], true, true)]);
        view.kind = TableKind::View;
        assert_eq!(view.identity(), None);
    }
}
