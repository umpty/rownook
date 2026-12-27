//! Tables that somebody adds to a dump or takes out of it.

use super::copy::{Dump, Held};
use super::define::Reader;
use super::load::{complete, create, index, usual, watch};
use crate::catalog::missing;
use crate::session::{Outcome, Problem, Result};
use crate::sql::lexer::tokens;
use crate::sql::quote::Dialect;
use crate::sqlite::explain;
use crate::workspace::hold;
use rusqlite::Connection;

impl Dump {
    /// Carries out a statement that adds or drops a table. `None` when it is about something else.
    pub fn define(&self, statement: &str, schema: &str) -> Option<Result<Outcome>> {
        let dialect = Dialect::new(self.engine, false);
        let mut reader = Reader::new(dialect, statement);
        let result = if reader.take("create table") {
            self.add(statement, reader, schema)
        } else if reader.take("drop table") {
            let is_careful = reader.take("if exists");
            match reader.table_name() {
                Some((own, name)) if reader.is_done() => {
                    let schema = own.as_deref().unwrap_or(schema);
                    match self.drop_table(schema, &name) {
                        Err(problem) if is_careful && problem == missing(schema, &name) => Ok(()),
                        done => done,
                    }
                }
                _ => Err(Problem::refused(
                    "One table at a time, with nothing behind its name",
                )),
            }
        } else {
            let word = reader.word();
            if !matches!(
                word.as_str(),
                "CREATE" | "ALTER" | "DROP" | "TRUNCATE" | "RENAME" | "GRANT" | "SET" | "USE"
            ) {
                return None;
            }
            Err(Problem::refused(format!(
                "{word} is not possible in a file. Only CREATE TABLE, DROP TABLE and changes of rows are"
            )))
        };
        Some(result.map(|()| Outcome {
            affected: Some(0),
            ..Outcome::default()
        }))
    }

    fn add(&self, statement: &str, mut reader: Reader<'_>, schema: &str) -> Result<()> {
        let dialect = Dialect::new(self.engine, false);
        let takes_rows = tokens(dialect, statement)
            .iter()
            .any(|piece| piece.is(statement, "select") || piece.is(statement, "like"));
        let definition = if takes_rows {
            None
        } else {
            reader.table(schema)
        };
        let definition = definition.ok_or_else(|| {
            Problem::refused("Only a definition with columns in brackets can be added")
        })?;
        let mut content = hold(&self.content).clone();
        let place = (
            definition.table.schema.clone(),
            definition.table.name.clone(),
        );
        if content.find(&place.0, &place.1).is_some() {
            return Err(Problem::refused(format!(
                "There is a table {} already",
                place.1
            )));
        }
        if !content.schemas.iter().any(|schema| schema.name == place.0) {
            return Err(Problem::refused(format!(
                "There is no schema {} in the file",
                place.0
            )));
        }
        let number = content.tables.len();
        content.tables.push(Held {
            number,
            definition,
            loaded: 0,
            added: Some(statement.trim().trim_end_matches(';').to_owned()),
            is_dropped: false,
            is_left_out: false,
            end: 0,
            statements: Vec::new(),
        });
        complete(&mut content.tables);
        self.change(|connection| {
            create(connection, self.engine, &content.tables[number])?;
            index(connection, &mut content.tables[number])?;
            watch(connection, &content.tables[number], &content.tables)
        })?;
        let mut held = hold(&self.content);
        held.tables.push(content.tables.swap_remove(number));
        drop(held);
        self.touch();
        Ok(())
    }

    /// Leaves a table out of what is saved.
    pub fn drop_table(&self, schema: &str, name: &str) -> Result<()> {
        let (number, table) = {
            let content = hold(&self.content);
            let held = content
                .find(schema, name)
                .ok_or_else(|| missing(schema, name))?;
            let user = content.tables.iter().find(|other| {
                !other.is_dropped
                    && other.number != held.number
                    && other.table().outgoing.iter().any(|relation| {
                        relation.other_schema == schema && relation.other_table == held.table().name
                    })
            });
            if let Some(user) = user {
                return Err(Problem::refused(format!(
                    "{} refers to {name}, so {name} cannot be dropped",
                    user.table().name
                )));
            }
            (held.number, held.sql_name())
        };
        let dialect = super::copy::dialect();
        let place = dialect.name(schema);
        self.change(|connection| {
            // Rules of this table that watch over another one would look for it.
            let mut found = connection
                .prepare(&format!(
                    "SELECT name FROM {place}.sqlite_schema WHERE type = 'trigger' AND name LIKE 'rownook {number} %'"
                ))
                .map_err(|error| explain(&error))?;
            let names = found
                .query_map([], |row| row.get::<_, String>(0))
                .and_then(Iterator::collect::<rusqlite::Result<Vec<String>>>)
                .map_err(|error| explain(&error))?;
            drop(found);
            for name in names {
                run(connection, &format!("DROP TRIGGER {place}.{}", dialect.name(&name)))?;
            }
            run(connection, &format!("DROP TABLE {table}"))
        })?;
        let mut content = hold(&self.content);
        if let Some(held) = content.tables.get_mut(number) {
            held.is_dropped = true;
            held.is_left_out = held.added.is_none();
        }
        drop(content);
        self.touch();
        Ok(())
    }

    /// Does all of it, or nothing.
    fn change(&self, work: impl FnOnce(&Connection) -> Result<()>) -> Result<()> {
        let connection = self.connection()?;
        run(&connection, "BEGIN IMMEDIATE")?;
        work(&connection)?;
        run(&connection, "COMMIT")
    }

    /// The first word of the settings that a file of this kind has.
    pub(crate) fn dialect(&self) -> Dialect {
        Dialect::new(self.engine, !usual(self.engine).escapes)
    }
}

fn run(connection: &Connection, statement: &str) -> Result<()> {
    connection
        .execute_batch(statement)
        .map_err(|error| explain(&error))
}
