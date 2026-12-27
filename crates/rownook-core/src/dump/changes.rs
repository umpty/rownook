//! What differs between a dump and its copy.

use super::copy::{BLOCKS, CHANGED, Content, Dump, Form, Held, PLACES, dialect};
use super::define::{Default, Reader};
use super::load::{columns_in_copy, left_open, place_of, usual};
use super::read::row_again;
use super::save::Source;
use super::typed;
use super::value::{Stored, Writing};
use crate::catalog::TableColumn;
use crate::edit::Verb;
use crate::session::{Engine, Problem, Result};
use crate::sql::quote::Dialect;
use crate::sqlite::explain;
use crate::value::Kind;
use crate::workspace::hold;
use rusqlite::types::ValueRef;
use rusqlite::{Connection, Params, Row};
use serde::Serialize;
use std::cell::RefCell;
use std::collections::BTreeSet;
use std::ops::Range;

const AT_ONCE: i64 = 10_000;
/// As many changes as somebody would look through.
const MOST_SHOWN: usize = 200;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Fate {
    Changed,
    Removed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Change {
    pub table: String,
    pub verb: Verb,
    /// What names the row, such as `id = 42`.
    pub row: String,
    pub statement: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Counts {
    pub table: String,
    pub changed: u64,
    pub added: u64,
    pub removed: u64,
    pub is_new: bool,
    pub is_dropped: bool,
}

/// Everything that saving would write another way than the file has it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Summary {
    pub tables: Vec<Counts>,
    pub changes: Vec<Change>,
    /// Only the first changes are listed.
    pub is_cut: bool,
}

/// Where a row stands in the file.
#[derive(Clone, Copy)]
pub(super) struct Spot {
    pub id: i64,
    pub start: u64,
    pub end: u64,
    /// The number that it got here, because the file leaves it open.
    pub given: Option<i64>,
}

/// A block of rows by its place in the file, with the numbers of its rows.
pub(super) struct Placed {
    pub start: u64,
    pub end: u64,
    pub first: i64,
    pub last: i64,
    pub form: usize,
}

pub(super) struct Changes<'a> {
    pub dump: &'a Dump,
    pub connection: &'a Connection,
    pub content: Content,
    /// Tables without rows that take a value the way the copy does.
    scratches: RefCell<BTreeSet<usize>>,
}

fn place(row: &Row<'_>, column: usize) -> rusqlite::Result<usize> {
    let number: i64 = row.get(column)?;
    Ok(usize::try_from(number).unwrap_or(usize::MAX))
}

/// New values, by the place of their column.
type Cells = Vec<(usize, Stored)>;

fn stored(value: ValueRef<'_>) -> Stored {
    match value {
        ValueRef::Null => Stored::Null,
        ValueRef::Integer(number) => Stored::Integer(number),
        ValueRef::Real(number) => Stored::Real(number),
        ValueRef::Text(text) => Stored::Text(text.to_vec()),
        ValueRef::Blob(bytes) => Stored::Bytes(bytes.to_vec()),
    }
}

/// The value as it goes into a file.
fn for_file(engine: Engine, column: &TableColumn, value: &Stored) -> Stored {
    match (engine, column.kind, value) {
        (Engine::Postgres, Kind::Boolean, Stored::Integer(0)) => Stored::Text(b"false".to_vec()),
        (Engine::Postgres, Kind::Boolean, Stored::Integer(1)) => Stored::Text(b"true".to_vec()),
        _ => value.clone(),
    }
}

/// Whether two values say the same, whatever form they have.
fn is_same(one: &Stored, other: &Stored) -> bool {
    let digits = |value: &Stored| match value {
        Stored::Integer(number) => Some(number.to_string().into_bytes()),
        Stored::Text(text) => Some(text.clone()),
        _ => None,
    };
    match (one, other) {
        (Stored::Real(one), Stored::Real(other)) => one.to_bits() == other.to_bits(),
        (one, other) => one == other || (digits(one).is_some() && digits(one) == digits(other)),
    }
}

/// The name of a table where the file could be in any schema.
pub(super) fn qualified(engine: Engine, held: &Held) -> String {
    let table = held.table();
    let dialect = Dialect::new(engine, false);
    let mut reader = Reader::new(dialect, &table.create);
    reader.go_behind("table");
    reader.take("if not exists");
    let is_named = matches!(reader.table_name(), Some((Some(_), _)));
    let schema = (engine == Engine::Postgres || is_named).then_some(table.schema.as_str());
    dialect.table(schema, &table.name)
}

impl<'a> Changes<'a> {
    pub(super) fn new(dump: &'a Dump, connection: &'a Connection) -> Result<Self> {
        let content = hold(&dump.content).clone();
        connection
            .execute_batch("BEGIN")
            .map_err(|error| explain(&error))?;
        Ok(Self {
            dump,
            connection,
            content,
            scratches: RefCell::default(),
        })
    }

    fn ask<T>(
        &self,
        statement: &str,
        parameters: impl Params,
        read: impl FnMut(&Row<'_>) -> rusqlite::Result<T>,
    ) -> Result<Vec<T>> {
        let ask = || {
            self.connection
                .prepare_cached(statement)?
                .query_map(parameters, read)?
                .collect::<rusqlite::Result<Vec<T>>>()
        };
        ask().map_err(|error| explain(&error))
    }

    fn own(held: &Held, table: &str) -> String {
        format!("{}.{table}", dialect().name(&held.table().schema))
    }

    /// Where rows stand in the file, up to a number of them at once.
    pub(super) fn places(&self, held: &Held, first: i64, last: i64) -> Result<Vec<Spot>> {
        let base = place_of(held.number, 0);
        self.ask(
            &format!(
                "SELECT number, at, size, given FROM {} WHERE number BETWEEN ?1 AND ?2 ORDER BY number LIMIT {AT_ONCE}",
                Self::own(held, PLACES)
            ),
            (base + first, base + last),
            |row| {
                let at = row.get::<_, i64>(1)?.cast_unsigned();
                let size = row.get::<_, i64>(2)?.cast_unsigned();
                Ok(Spot {
                    id: row.get::<_, i64>(0)? - base,
                    start: at,
                    end: at + size,
                    given: row.get(3)?,
                })
            },
        )
    }

    pub(super) fn fates(&self, held: &Held, first: i64, last: i64) -> Result<Vec<(i64, Fate)>> {
        self.ask(
            &format!(
                "SELECT c.id, EXISTS (SELECT 1 FROM {} AS t WHERE t.{} = c.id) FROM {} AS c WHERE c.held = ?1 AND c.id BETWEEN ?2 AND ?3 ORDER BY c.id",
                held.sql_name(),
                held.row_number()?,
                Self::own(held, CHANGED)
            ),
            (held.id(), first, last.min(held.loaded)),
            |row| {
                let fate = if row.get(1)? { Fate::Changed } else { Fate::Removed };
                Ok((row.get(0)?, fate))
            },
        )
    }

    /// The new rows behind one, up to a number of them at once.
    pub(super) fn added(&self, held: &Held, after: i64) -> Result<Vec<i64>> {
        self.ask(
            &format!(
                "SELECT c.id FROM {} AS c WHERE c.held = ?1 AND c.id > ?2 AND EXISTS (SELECT 1 FROM {} AS t WHERE t.{} = c.id) ORDER BY c.id LIMIT {AT_ONCE}",
                Self::own(held, CHANGED),
                held.sql_name(),
                held.row_number()?
            ),
            (held.id(), after.max(held.loaded)),
            |row| row.get(0),
        )
    }

    /// The blocks with rows that were changed or removed.
    pub(super) fn touched_blocks(&self, held: &Held) -> Result<Vec<u64>> {
        self.ask(
            &format!(
                "SELECT DISTINCT (SELECT MAX(start) FROM {} WHERE start <= at) FROM {} JOIN {} ON number = ?1 + id WHERE held = ?2 AND id <= ?3 ORDER BY 1",
                Self::own(held, BLOCKS),
                Self::own(held, CHANGED),
                Self::own(held, PLACES)
            ),
            (place_of(held.number, 0), held.id(), held.loaded),
            |row| Ok(row.get::<_, i64>(0)?.cast_unsigned()),
        )
    }

    /// The blocks of a table, each with how it is written.
    pub(super) fn blocks(&self, held: &Held) -> Result<Vec<(u64, u64, usize)>> {
        self.ask(
            &format!(
                "SELECT start, end, form FROM {} WHERE held = ?1 ORDER BY start",
                Self::own(held, BLOCKS)
            ),
            [held.id()],
            |row| {
                let start = row.get::<_, i64>(0)?.cast_unsigned();
                Ok((start, row.get::<_, i64>(1)?.cast_unsigned(), place(row, 2)?))
            },
        )
    }

    pub(super) fn block(&self, held: &Held, start: u64) -> Result<Option<Placed>> {
        let found = self.ask(
            &format!(
                "SELECT end, first, last, form FROM {} WHERE start = ?1",
                Self::own(held, BLOCKS)
            ),
            [start.cast_signed()],
            |row| {
                Ok(Placed {
                    start,
                    end: row.get::<_, i64>(0)?.cast_unsigned(),
                    first: row.get(1)?,
                    last: row.get(2)?,
                    form: place(row, 3)?,
                })
            },
        )?;
        Ok(found.into_iter().next())
    }

    pub(super) fn last_block(&self, held: &Held) -> Result<Option<u64>> {
        let found = self.ask(
            &format!(
                "SELECT MAX(start) FROM {} WHERE held = ?1",
                Self::own(held, BLOCKS)
            ),
            [held.id()],
            |row| row.get::<_, Option<i64>>(0),
        )?;
        Ok(found.into_iter().flatten().next().map(i64::cast_unsigned))
    }

    pub(super) fn count(&self, held: &Held) -> Result<u64> {
        let found = self.ask(
            &format!("SELECT COUNT(*) FROM {}", held.sql_name()),
            [],
            |row| row.get::<_, i64>(0),
        )?;
        Ok(found.first().map_or(0, |count| count.cast_unsigned()))
    }

    /// The highest number of a column that counts, when the table was changed.
    pub(super) fn highest(&self, held: &Held, column: usize) -> Result<Option<i64>> {
        let name = dialect().name(&held.table().columns[column].name);
        let found = self.ask(
            &format!(
                "SELECT MAX(CAST({name} AS INTEGER)) FROM {} WHERE EXISTS (SELECT 1 FROM {} WHERE held = ?1)",
                held.sql_name(),
                Self::own(held, CHANGED)
            ),
            [held.id()],
            |row| row.get::<_, Option<i64>>(0),
        )?;
        Ok(found.into_iter().flatten().next())
    }

    fn names(held: &Held, columns: impl Iterator<Item = usize>) -> String {
        let all = &held.table().columns;
        let names: Vec<String> = columns
            .map(|place| dialect().name(&all[place].name))
            .collect();
        names.join(", ")
    }

    fn values(&self, statement: &str, parameters: impl Params) -> Result<Option<Vec<Stored>>> {
        let rows = self.ask(statement, parameters, |row| {
            (0..row.as_ref().column_count())
                .map(|place| Ok(stored(row.get_ref(place)?)))
                .collect::<rusqlite::Result<Vec<Stored>>>()
        })?;
        Ok(rows.into_iter().next())
    }

    /// A row as it is now, with all of its columns.
    fn current(&self, held: &Held, id: i64) -> Result<Vec<Stored>> {
        let names = Self::names(held, 0..held.table().columns.len());
        let statement = format!(
            "SELECT {names} FROM {} WHERE {} = ?1",
            held.sql_name(),
            held.row_number()?
        );
        self.values(&statement, [id])?
            .ok_or_else(|| Problem::refused("The copy lost a row"))
    }

    /// The values of a row of the file in the form that the copy gave them at first, for all columns.
    fn original(
        &self,
        held: &Held,
        values: Vec<Stored>,
        form: &Form,
        given: Option<i64>,
    ) -> Result<Vec<Stored>> {
        let scratch = format!("temp.\"rownook scratch {}\"", held.number);
        if self.scratches.borrow_mut().insert(held.number) {
            let columns = columns_in_copy(self.dump.engine, held)?;
            self.connection
                .execute_batch(&format!("CREATE TABLE {scratch} ({columns})"))
                .map_err(|error| explain(&error))?;
        }
        let all = &held.table().columns;
        let given = || given.map_or(Stored::Null, Stored::Integer);
        let (mut places, mut cells) = (Vec::new(), Vec::new());
        for (place, value) in form.columns.iter().zip(values) {
            let is_open =
                value == Stored::Null && held.definition.defaults[*place] == Default::Count;
            places.push(*place);
            cells.push(if is_open {
                given()
            } else {
                value.for_copy(all[*place].kind)
            });
        }
        for (place, value) in left_open(held, &form.columns) {
            places.push(place);
            cells.push(value.unwrap_or_else(given));
        }
        let names = Self::names(held, places.iter().copied());
        let marks = vec!["?"; cells.len()].join(", ");
        let run = |statement: &str, values: &[Stored]| {
            self.connection
                .prepare_cached(statement)
                .and_then(|mut statement| statement.execute(rusqlite::params_from_iter(values)))
                .map_err(|error| explain(&error))
        };
        run(&format!("DELETE FROM {scratch}"), &[])?;
        run(
            &format!("INSERT INTO {scratch} ({names}) VALUES ({marks})"),
            &cells,
        )?;
        let names = Self::names(held, 0..all.len());
        self.values(&format!("SELECT {names} FROM {scratch}"), [])?
            .ok_or_else(|| Problem::refused("The copy lost a row"))
    }

    /// Writes a value and reads it back, so that nothing gets lost on the way.
    fn cell(
        &self,
        held: &Held,
        column: &TableColumn,
        value: &Stored,
        writing: Writing,
        is_copy: bool,
    ) -> Result<Vec<u8>> {
        let engine = self.dump.engine;
        let trouble =
            |what: &str| Problem::refused(format!("{}.{}: {what}", held.table().name, column.name));
        typed::check(engine, column, value).map_err(|what| trouble(&what))?;
        let wanted = for_file(engine, column, value);
        if is_copy {
            let field = writing
                .write_field(column.kind, &wanted)
                .map_err(|problem| trouble(&problem.to_string()))?;
            let read = writing
                .read_field(column.kind, &field)
                .for_copy(column.kind);
            return if is_same(&read, value) {
                Ok(field)
            } else {
                Err(trouble("this value cannot be written"))
            };
        }
        let raw = writing
            .write(column.kind, &wanted)
            .map_err(|problem| trouble(&problem.to_string()))?;
        let row = [b"(", raw.as_slice(), b")"].concat();
        let read = row_again(&row, writing, &[(column.kind, column.width())], false)?;
        match read.into_iter().next() {
            Some((read, _)) if is_same(&read.clone().for_copy(column.kind), value) => Ok(raw),
            // Nothing in quotes is what an empty binary value looks like.
            Some(_) if *value == Stored::Bytes(Vec::new()) => Ok(raw),
            _ => Err(trouble("this value cannot be written")),
        }
    }

    /// Reads a row of the file, with where each of its values stands.
    fn known(
        &self,
        held: &Held,
        spot: Spot,
        raw: &[u8],
        form: &Form,
    ) -> Result<(Vec<Stored>, Vec<Range<usize>>)> {
        let all = &held.table().columns;
        let kinds: Vec<(Kind, usize)> = form
            .columns
            .iter()
            .map(|place| (all[*place].kind, all[*place].width()))
            .collect();
        let read = row_again(raw, form.writing, &kinds, form.is_copy)?;
        let (values, ranges) = read.into_iter().unzip();
        Ok((self.original(held, values, form, spot.given)?, ranges))
    }

    /// A row of the file with what was changed in it, and which columns that are.
    pub(super) fn changed(
        &self,
        held: &Held,
        spot: Spot,
        raw: &[u8],
        form: &Form,
    ) -> Result<(Vec<u8>, Cells)> {
        let all = &held.table().columns;
        let (before, ranges) = self.known(held, spot, raw, form)?;
        let now = self.current(held, spot.id)?;
        let mut row = Vec::with_capacity(raw.len());
        let mut done = 0;
        let mut changes = Vec::new();
        for (place, range) in form.columns.iter().zip(ranges) {
            let column = &all[*place];
            let value = &now[*place];
            if column.generated || *value == before[*place] {
                continue;
            }
            row.extend_from_slice(&raw[done..range.start]);
            row.extend(self.cell(held, column, value, form.writing, form.is_copy)?);
            done = range.end;
            changes.push((*place, value.clone()));
        }
        row.extend_from_slice(&raw[done..]);
        for (place, column) in all.iter().enumerate() {
            if !form.columns.contains(&place) && !column.generated && now[place] != before[place] {
                return Err(Problem::refused(format!(
                    "{}.{}: the rows in the file leave this column out, so it cannot be changed",
                    held.table().name,
                    column.name
                )));
            }
        }
        Ok((row, changes))
    }

    /// A new row the way the others are written.
    pub(super) fn added_row(&self, held: &Held, id: i64, form: &Form) -> Result<Vec<u8>> {
        let now = self.current(held, id)?;
        let all = &held.table().columns;
        let cells = form
            .columns
            .iter()
            .map(|place| {
                if all[*place].generated {
                    return Ok(b"DEFAULT".to_vec());
                }
                self.cell(held, &all[*place], &now[*place], form.writing, form.is_copy)
            })
            .collect::<Result<Vec<Vec<u8>>>>()?;
        Ok(if form.is_copy {
            [cells.join(&b'\t').as_slice(), b"\n"].concat()
        } else {
            [b"(", cells.join(&b',').as_slice(), b")"].concat()
        })
    }

    /// What names a row for somebody who reads it.
    fn pointer(&self, held: &Held, id: i64, values: &[Stored]) -> String {
        let table = held.table();
        let Some(key) = table.identity() else {
            return format!("row {id}");
        };
        let parts: Vec<String> = key
            .iter()
            .map(|place| {
                let column = &table.columns[*place];
                format!(
                    "{} = {}",
                    self.name(&column.name),
                    self.shown(column, &values[*place])
                )
            })
            .collect();
        parts.join(" AND ")
    }

    fn name(&self, name: &str) -> String {
        Dialect::new(self.dump.engine, false).name(name)
    }

    fn shown(&self, column: &TableColumn, value: &Stored) -> String {
        let engine = self.dump.engine;
        usual(engine)
            .write(column.kind, &for_file(engine, column, value))
            .map_or_else(
                |_| "?".to_owned(),
                |raw| String::from_utf8_lossy(&raw).into_owned(),
            )
    }
}

/// Adds up what happens to one table.
struct Count<'a, 'b> {
    changes: &'a Changes<'b>,
    held: &'a Held,
    counts: Counts,
    shown: &'a mut Summary,
}

impl Count<'_, '_> {
    fn show(&mut self, verb: Verb, row: String, rest: impl FnOnce(&str, &str) -> String) {
        if self.shown.changes.len() >= MOST_SHOWN {
            self.shown.is_cut = true;
            return;
        }
        let table = qualified(self.changes.dump.engine, self.held);
        self.shown.changes.push(Change {
            table: self.counts.table.clone(),
            verb,
            statement: rest(&table, &row),
            row,
        });
    }

    fn known(&mut self, source: &mut Source) -> Result<()> {
        let (changes, held) = (self.changes, self.held);
        let all = &held.table().columns;
        for start in changes.touched_blocks(held)? {
            let Some(block) = changes.block(held, start)? else {
                continue;
            };
            let form = &changes.content.forms[block.form];
            for (id, fate) in changes.fates(held, block.first, block.last)? {
                let [spot] = changes.places(held, id, id)?[..] else {
                    return Err(Problem::refused("The copy lost the place of a row"));
                };
                let raw = source.read(spot.start, spot.end)?;
                let (before, _) = changes.known(held, spot, &raw, form)?;
                if fate == Fate::Removed {
                    self.counts.removed += 1;
                    let row = changes.pointer(held, id, &before);
                    self.show(Verb::Delete, row, |table, row| {
                        format!("DELETE FROM {table} WHERE {row}")
                    });
                    continue;
                }
                let (_, cells) = changes.changed(held, spot, &raw, form)?;
                if cells.is_empty() {
                    continue;
                }
                self.counts.changed += 1;
                let row = changes.pointer(held, id, &before);
                let sets: Vec<String> = cells
                    .iter()
                    .map(|(place, value)| {
                        let column = &all[*place];
                        format!(
                            "{} = {}",
                            changes.name(&column.name),
                            changes.shown(column, value)
                        )
                    })
                    .collect();
                self.show(Verb::Update, row, |table, row| {
                    format!("UPDATE {table} SET {} WHERE {row}", sets.join(", "))
                });
            }
        }
        Ok(())
    }

    fn added(&mut self) -> Result<()> {
        let (changes, held) = (self.changes, self.held);
        let columns: Vec<(usize, &TableColumn)> = held
            .table()
            .columns
            .iter()
            .enumerate()
            .filter(|(_, column)| !column.generated)
            .collect();
        let mut after = held.loaded;
        loop {
            let ids = changes.added(held, after)?;
            let Some(last) = ids.last() else {
                return Ok(());
            };
            after = *last;
            for id in ids {
                self.counts.added += 1;
                if self.shown.changes.len() >= MOST_SHOWN {
                    self.shown.is_cut = true;
                    continue;
                }
                let now = changes.current(held, id)?;
                let names: Vec<String> = columns
                    .iter()
                    .map(|(_, column)| changes.name(&column.name))
                    .collect();
                let values: Vec<String> = columns
                    .iter()
                    .map(|(place, column)| changes.shown(column, &now[*place]))
                    .collect();
                let row = changes.pointer(held, id, &now);
                self.show(Verb::Insert, row, |table, _| {
                    format!(
                        "INSERT INTO {table} ({}) VALUES ({})",
                        names.join(", "),
                        values.join(", ")
                    )
                });
            }
        }
    }
}

impl Dump {
    /// Looks through everything that was changed.
    pub fn summary(&self) -> Result<Summary> {
        let connection = self.connection()?;
        let changes = Changes::new(self, &connection)?;
        let mut source = Source::new(self.open_source()?)?;
        let mut summary = Summary::default();
        for held in &changes.content.tables {
            let is_new = held.added.is_some();
            if held.is_dropped && (is_new || !held.is_left_out) {
                continue;
            }
            let table = held.table();
            let mut count = Count {
                changes: &changes,
                held,
                counts: Counts {
                    table: format!("{}.{}", table.schema, table.name),
                    is_new,
                    is_dropped: held.is_dropped,
                    ..Counts::default()
                },
                shown: &mut summary,
            };
            if !held.is_dropped {
                count.known(&mut source)?;
                count.added()?;
            }
            let counts = count.counts;
            if is_new || held.is_dropped || counts.changed + counts.added + counts.removed > 0 {
                summary.tables.push(counts);
            }
        }
        Ok(summary)
    }
}
