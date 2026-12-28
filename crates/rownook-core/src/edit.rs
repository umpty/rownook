//! Changing rows. Every change names one row by its key, is compared with what was shown, and is counted by the server
//! before anything is kept.

use crate::browse::Browser;
use crate::catalog::{Relation, TableColumn, row_number};
use crate::dump;
use crate::session::{Engine, Problem, Result, Session};
use crate::sql::quote::{Dialect, is_number, is_special};
use crate::value::{Kind, Rows, Tag, unhex};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

/// What somebody put in a cell.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "kebab-case")]
pub enum Input {
    Null,
    /// What the server puts there by itself.
    Default,
    Text(String),
    Hex(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(tag = "action", rename_all = "kebab-case")]
pub enum Change {
    Update {
        row: i64,
        values: BTreeMap<String, Input>,
    },
    Delete {
        row: i64,
    },
    Insert {
        values: BTreeMap<String, Input>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Verb {
    Update,
    Delete,
    Insert,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Step {
    pub verb: Verb,
    /// The key of the row, such as `id = 42`.
    pub row: String,
    pub statement: String,
}

/// How long following the relations may take, and how deep it may go.
const PATIENCE: Duration = Duration::from_secs(5);
const DEEPEST: usize = 12;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Rule {
    Delete,
    Update,
}

impl Rule {
    fn of(self, relation: &Relation) -> &str {
        match self {
            Self::Delete => &relation.on_delete,
            Self::Update => &relation.on_update,
        }
    }
}

fn is_silent(rule: &str) -> bool {
    matches!(rule, "RESTRICT" | "NO ACTION" | "")
}

/// Follows the rules of relations from table to table.
struct Walk<'a> {
    session: &'a Session,
    kind: Rule,
    deadline: Instant,
    seen: BTreeSet<(String, String)>,
    found: Vec<Along>,
    unknown: Vec<String>,
}

impl Walk<'_> {
    /// Counts the rows of the table of `relation` that `condition` names, and goes on to what depends on them.
    async fn visit(&mut self, relation: &Relation, condition: String, depth: usize) -> Result<()> {
        let dialect = self.session.dialect();
        let name = format!("{}.{}", relation.schema, relation.table);
        let table = dialect.table(Some(&relation.schema), &relation.table);
        let left = self.deadline.saturating_duration_since(Instant::now());
        let statement = format!("SELECT COUNT(*) FROM {table} WHERE {condition}");
        let counting = self.session.texts(&statement);
        let mut counting = std::pin::pin!(counting);
        let answer = tokio::select! {
            answer = &mut counting => answer,
            () = tokio::time::sleep(left) => tokio::join!(counting, self.session.stop()).0,
        };
        let rows = match answer {
            Ok(rows) => rows
                .first()
                .and_then(|row| row.first()?.as_deref()?.parse::<u64>().ok())
                .ok_or_else(|| Problem::garbled("no count"))?,
            Err(Problem::Stopped) => {
                self.unknown.push(format!("{name}: too slow to count"));
                return Ok(());
            }
            Err(Problem::Server { code, .. }) => {
                self.unknown
                    .push(format!("{name}: the server refused to count ({code})"));
                return Ok(());
            }
            Err(problem) => return Err(problem),
        };
        if rows == 0 {
            return Ok(());
        }
        self.found.push(Along {
            table: name.clone(),
            rows,
            rule: self.kind.of(relation).to_owned(),
        });
        if self.kind.of(relation) != "CASCADE" {
            return Ok(());
        }
        if !self
            .seen
            .insert((relation.schema.clone(), relation.table.clone()))
        {
            self.unknown.push(format!(
                "{name}: cascades into itself or back, not counted further"
            ));
            return Ok(());
        }
        if depth >= DEEPEST || Instant::now() >= self.deadline {
            self.unknown
                .push(format!("{name}: has cascades of its own, not counted"));
            return Ok(());
        }
        let Ok(next) = self.session.table(&relation.schema, &relation.table).await else {
            self.unknown
                .push(format!("{name}: has cascades of its own, not counted"));
            return Ok(());
        };
        for inner in &next.incoming {
            if is_silent(self.kind.of(inner)) {
                continue;
            }
            let columns = |names: &[String]| {
                names
                    .iter()
                    .map(|name| dialect.name(name))
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            let nested = format!(
                "({}) IN (SELECT {} FROM {table} WHERE {condition})",
                columns(&inner.columns),
                columns(&inner.other_columns),
            );
            Box::pin(self.visit(inner, nested, depth + 1)).await?;
        }
        self.seen
            .remove(&(relation.schema.clone(), relation.table.clone()));
        Ok(())
    }
}

/// Rows of another table that go along.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Along {
    pub table: String,
    pub rows: u64,
    /// What happens to them, such as `CASCADE`.
    pub rule: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Plan {
    pub table: String,
    pub steps: Vec<Step>,
    pub along: Vec<Along>,
    /// What goes along as well, but could not be counted.
    pub unknown: Vec<String>,
    /// Programs in the database that run by themselves.
    pub triggers: Vec<String>,
    /// When one step fails, the others are taken back.
    pub atomic: bool,
}

/// A value that the server keeps in another form than it was typed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Altered {
    pub row: String,
    pub column: String,
    pub typed: String,
    pub stored: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Applied {
    pub rows: usize,
    pub altered: Vec<Altered>,
    /// What is shown no longer fits and has to be read again.
    pub reload: bool,
}

const MOST_CHANGES: usize = 1000;

/// `was` is what the cell held until now, because a cell of `SQLite` has a type of its own.
pub(crate) fn literal(
    dialect: Dialect,
    column: &TableColumn,
    input: &Input,
    was: Tag,
) -> Result<String> {
    let refuse = |what: &str| Err(Problem::refused(format!("{}: {what}", column.name)));
    if column.generated {
        return refuse("the server computes this column");
    }
    if let Some(engine) = dialect.stands_for() {
        return dump::literal(engine, column, input);
    }
    match input {
        Input::Null if !column.nullable => refuse("cannot be NULL"),
        Input::Null => Ok("NULL".to_owned()),
        Input::Default if dialect.engine == Engine::Sqlite => {
            Ok(column.default.clone().unwrap_or_else(|| "NULL".to_owned()))
        }
        Input::Default => Ok("DEFAULT".to_owned()),
        Input::Hex(digits) => match unhex(digits) {
            Some(bytes) => Ok(dialect.bytes(&bytes)),
            None => refuse("not hexadecimal"),
        },
        Input::Text(text) if dialect.engine == Engine::Sqlite => {
            let is_number_now = matches!(was, Tag::Integer | Tag::Real);
            if is_number_now && is_number(text) {
                Ok(text.clone())
            } else {
                dialect.text(text)
            }
        }
        Input::Text(text) => match column.kind {
            kind if kind.is_number() => {
                let text = text.trim();
                if dialect.engine == Engine::Postgres && (is_number(text) || is_special(text)) {
                    return dialect.text(text);
                }
                if !is_number(text) {
                    return refuse("not a number");
                }
                let is_double = matches!(kind, Kind::Float | Kind::Double);
                Ok(if is_double && !text.contains(['e', 'E']) {
                    format!("{text}e0")
                } else {
                    text.to_owned()
                })
            }
            Kind::Bit if dialect.engine.is_mysql() => {
                if text.is_empty() || !text.bytes().all(|byte| matches!(byte, b'0' | b'1')) {
                    return refuse("only 0 and 1");
                }
                Ok(format!("b'{text}'"))
            }
            Kind::Spatial => refuse("a shape can only be changed with a query"),
            Kind::Binary => Ok(dialect.bytes(text.as_bytes())),
            _ => dialect.text(text),
        },
    }
}

struct Prepared {
    step: Step,
    row: Option<i64>,
    /// What names the row afterwards, when that is known.
    after: Option<String>,
    typed: Vec<(usize, Input)>,
}

impl Browser {
    fn column_of(&self, name: &str) -> Result<usize> {
        self.table
            .column(name)
            .ok_or_else(|| Problem::refused(format!("There is no column {name}")))
    }

    fn inputs(&self, values: &BTreeMap<String, Input>) -> Result<Vec<(usize, Input)>> {
        values
            .iter()
            .map(|(name, input)| Ok((self.column_of(name)?, input.clone())))
            .collect()
    }

    fn tag(&self, row: Option<i64>, column: usize) -> Tag {
        row.and_then(|row| self.cell(row, column))
            .map_or(Tag::Null, |(tag, _)| tag)
    }

    /// The condition that names a row once `typed` is in it.
    fn pointer_after(
        &self,
        dialect: Dialect,
        row: Option<i64>,
        typed: &[(usize, Input)],
        counted: Option<u64>,
    ) -> Option<String> {
        if let (Some(_), None, Some(number)) = (dialect.copy_of, row, counted) {
            // A copy gives the number of the row, which is not that of the column that counts.
            return Some(format!("{} = {number}", row_number(&self.table.columns)?));
        }
        let mut parts = Vec::new();
        for place in self.identity.as_ref()? {
            let column = &self.table.columns[*place];
            let input = typed.iter().find(|(changed, _)| changed == place);
            let value = match (input, row) {
                (Some((_, input @ (Input::Text(_) | Input::Hex(_)))), _) => {
                    literal(dialect, column, input, self.tag(row, *place)).ok()?
                }
                (None, Some(row)) => {
                    let (tag, cell) = self.cell(row, *place)?;
                    let width = column.width();
                    dialect.cell(column.kind, width, tag, Some(cell?)).ok()?
                }
                _ if column.counts => counted?.to_string(),
                _ => return None,
            };
            parts.push(format!("{} = {value}", dialect.name(&column.name)));
        }
        Some(parts.join(" AND "))
    }

    fn prepare(&self, dialect: Dialect, change: &Change) -> Result<Prepared> {
        let table = self.table.sql_name(dialect);
        match change {
            Change::Update { row, values } => {
                let typed = self.inputs(values)?;
                if typed.is_empty() {
                    return Err(Problem::refused("Nothing was changed"));
                }
                let sets = typed
                    .iter()
                    .map(|(place, input)| {
                        let column = &self.table.columns[*place];
                        let value = literal(dialect, column, input, self.tag(Some(*row), *place))?;
                        Ok(format!("{} = {value}", dialect.name(&column.name)))
                    })
                    .collect::<Result<Vec<String>>>()?;
                let pointer = self.pointer(dialect, *row)?;
                Ok(Prepared {
                    step: Step {
                        verb: Verb::Update,
                        statement: format!(
                            "UPDATE {table} SET {} WHERE {pointer}",
                            sets.join(", ")
                        ),
                        row: pointer,
                    },
                    row: Some(*row),
                    after: self.pointer_after(dialect, Some(*row), &typed, None),
                    typed,
                })
            }
            Change::Delete { row } => {
                let pointer = self.pointer(dialect, *row)?;
                Ok(Prepared {
                    step: Step {
                        verb: Verb::Delete,
                        statement: format!("DELETE FROM {table} WHERE {pointer}"),
                        row: pointer,
                    },
                    row: Some(*row),
                    after: None,
                    typed: Vec::new(),
                })
            }
            Change::Insert { values } => {
                let typed = self.inputs(values)?;
                let names: Vec<String> = typed
                    .iter()
                    .map(|(place, _)| dialect.name(&self.table.columns[*place].name))
                    .collect();
                let literals = typed
                    .iter()
                    .map(|(place, input)| {
                        literal(dialect, &self.table.columns[*place], input, Tag::Null)
                    })
                    .collect::<Result<Vec<String>>>()?;
                let content = if typed.is_empty() && !dialect.engine.is_mysql() {
                    "DEFAULT VALUES".to_owned()
                } else {
                    format!("({}) VALUES ({})", names.join(", "), literals.join(", "))
                };
                let after = self.pointer_after(dialect, None, &typed, None);
                Ok(Prepared {
                    step: Step {
                        verb: Verb::Insert,
                        statement: format!("INSERT INTO {table} {content}"),
                        row: after.clone().unwrap_or_default(),
                    },
                    row: None,
                    after,
                    typed,
                })
            }
        }
    }

    fn prepare_all(&self, dialect: Dialect, changes: &[Change]) -> Result<Vec<Prepared>> {
        if changes.is_empty() {
            return Err(Problem::refused("Nothing was changed"));
        }
        if changes.len() > MOST_CHANGES {
            return Err(Problem::refused(format!(
                "More than {MOST_CHANGES} changes at once"
            )));
        }
        changes
            .iter()
            .map(|change| self.prepare(dialect, change))
            .collect()
    }

    /// The condition on the other table for the rows that go along when the rows of `changes` go or get another key.
    fn ways(
        &self,
        dialect: Dialect,
        relation: &Relation,
        changes: &[Change],
        kind: Rule,
    ) -> Result<Vec<String>> {
        let places = relation
            .other_columns
            .iter()
            .map(|name| self.column_of(name))
            .collect::<Result<Vec<usize>>>()?;
        let mut ways = Vec::new();
        for change in changes {
            let row = match (change, kind) {
                (Change::Delete { row }, Rule::Delete) => *row,
                (Change::Update { row, values }, Rule::Update)
                    if relation
                        .other_columns
                        .iter()
                        .any(|name| values.contains_key(name)) =>
                {
                    *row
                }
                _ => continue,
            };
            let mut parts = Vec::new();
            for (place, name) in places.iter().zip(&relation.columns) {
                let column = &self.table.columns[*place];
                let Some((tag, Some(cell))) = self.cell(row, *place) else {
                    continue;
                };
                let width = column.width();
                let value = dialect.cell(column.kind, width, tag, Some(cell))?;
                parts.push(format!("{} = {value}", dialect.name(name)));
            }
            if parts.len() == places.len() {
                ways.push(format!("({})", parts.join(" AND ")));
            }
        }
        Ok(ways)
    }

    /// The rows of other tables that go along when the rows of `changes` go or get another key, as far as the
    /// relations lead. What could not be counted is named.
    async fn along(
        &self,
        session: &Session,
        relation: &Relation,
        changes: &[Change],
    ) -> Result<(Vec<Along>, Vec<String>)> {
        let dialect = session.dialect();
        let mut found = Vec::new();
        let mut unknown = Vec::new();
        for kind in [Rule::Delete, Rule::Update] {
            let rule = kind.of(relation);
            if is_silent(rule) {
                continue;
            }
            let ways = self.ways(dialect, relation, changes, kind)?;
            if ways.is_empty() {
                continue;
            }
            let mut walk = Walk {
                session,
                kind,
                deadline: Instant::now() + PATIENCE,
                seen: BTreeSet::from([(self.table.schema.clone(), self.table.name.clone())]),
                found: Vec::new(),
                unknown: Vec::new(),
            };
            walk.visit(relation, ways.join(" OR "), 0).await?;
            found.extend(walk.found);
            unknown.extend(walk.unknown);
        }
        Ok((found, unknown))
    }

    /// A `TIMESTAMP` in a key is told in the zone of the connection, and an hour that comes twice there names two rows.
    async fn refuse_twice(&self, session: &Session, changes: &[Change]) -> Result<()> {
        let dialect = session.dialect();
        let Some(identity) = self.identity.as_ref().filter(|_| dialect.engine.is_mysql()) else {
            return Ok(());
        };
        for place in identity {
            let column = &self.table.columns[*place];
            if column.kind != Kind::Timestamp {
                continue;
            }
            for change in changes {
                let (Change::Update { row, .. } | Change::Delete { row }) = change else {
                    continue;
                };
                let Some((tag, Some(cell))) = self.cell(*row, *place) else {
                    continue;
                };
                let moment = dialect.cell(column.kind, column.width(), tag, Some(cell))?;
                let count = session
                    .texts(&format!(
                        "SELECT COUNT(*) FROM (SELECT -7200 AS d UNION ALL SELECT -3600 UNION ALL SELECT -1800 UNION ALL SELECT 1800 UNION ALL SELECT 3600 UNION ALL SELECT 7200) AS x WHERE FROM_UNIXTIME(UNIX_TIMESTAMP({moment}) + x.d) = CAST({moment} AS DATETIME(6))"
                    ))
                    .await?;
                let count = count
                    .first()
                    .and_then(|row| row.first()?.as_deref()?.parse::<u64>().ok())
                    .ok_or_else(|| Problem::garbled("no count"))?;
                if count > 0 {
                    return Err(Problem::refused(format!(
                        "{}: the time {moment} comes twice in the time zone of this connection, so it cannot name one row. Choose a time zone with a fixed offset for the connection",
                        column.name
                    )));
                }
            }
        }
        Ok(())
    }

    /// What would happen, without doing it.
    pub async fn plan(&self, session: &Session, changes: &[Change]) -> Result<Plan> {
        self.refuse_twice(session, changes).await?;
        let dialect = session.dialect();
        let steps = self.prepare_all(dialect, changes)?;
        let mut along = Vec::new();
        let mut unknown = Vec::new();
        for relation in &self.table.incoming {
            let (found, missed) = self.along(session, relation, changes).await?;
            along.extend(found);
            unknown.extend(missed);
        }
        let verbs: Vec<&str> = steps
            .iter()
            .map(|prepared| match prepared.step.verb {
                Verb::Update => "UPDATE",
                Verb::Delete => "DELETE",
                Verb::Insert => "INSERT",
            })
            .collect();
        Ok(Plan {
            table: format!("{}.{}", self.table.schema, self.table.name),
            steps: steps.into_iter().map(|prepared| prepared.step).collect(),
            along,
            unknown,
            triggers: self
                .table
                .triggers
                .iter()
                .filter(|trigger| verbs.contains(&trigger.event.as_str()))
                .map(|trigger| trigger.name.clone())
                .collect(),
            atomic: self.table.transactional,
        })
    }

    /// Whether a row is still what was shown, for the columns that matter.
    async fn compare(&self, session: &Session, prepared: &Prepared, row: i64) -> Result<()> {
        let pointer = &prepared.step.row;
        let has_lock = self.table.transactional && session.dialect().engine != Engine::Sqlite;
        let lock = if has_lock { " FOR UPDATE" } else { "" };
        let Some(now) = self.reread(session, &format!("{pointer}{lock}")).await? else {
            return Err(Problem::refused(format!(
                "The row with {pointer} is no longer there. Reload"
            )));
        };
        let places: Vec<usize> = if prepared.typed.is_empty() {
            (0..self.table.columns.len()).collect()
        } else {
            prepared.typed.iter().map(|(place, _)| *place).collect()
        };
        for place in places {
            let shown = self.cell(row, place).map(|(_, cell)| cell);
            let column = &self.table.columns[place].name;
            let is_replaced = prepared.typed.iter().any(|(changed, input)| {
                *changed == place && matches!(input, Input::Text(_) | Input::Hex(_))
            });
            if is_replaced && self.is_cut(row, place) && self.known_whole(row, place).is_none() {
                return Err(Problem::refused(format!(
                    "{column}: only the start of the value was read, so it cannot be replaced"
                )));
            }
            let mut is_same = shown == Some(now.cell(0, place));
            if is_same && let Some(whole) = self.known_whole(row, place) {
                is_same = self.fetch(session, pointer, place).await?.as_deref() == Some(whole);
            }
            if !is_same {
                return Err(Problem::refused(format!(
                    "{column} was changed on the server in the row with {pointer}. Reload"
                )));
            }
        }
        Ok(())
    }

    /// Reads a changed row back, and tells what the server made of the values.
    async fn read_back(
        &self,
        session: &Session,
        prepared: &Prepared,
        pointer: &str,
        applied: &mut Applied,
    ) -> Result<Option<Rows>> {
        let Some(now) = self.reread(session, pointer).await? else {
            applied.reload = true;
            return Ok(None);
        };
        for (place, input) in &prepared.typed {
            let column = &self.table.columns[*place];
            let Input::Text(typed) = input else {
                continue;
            };
            let cell = if self.long(*place) {
                self.fetch(session, pointer, *place).await?
            } else {
                now.cell(0, *place).map(<[u8]>::to_vec)
            };
            if !is_kept(column, typed, cell.as_deref()) {
                applied.altered.push(Altered {
                    row: pointer.to_owned(),
                    column: column.name.clone(),
                    typed: typed.clone(),
                    stored: cell.map(|cell| String::from_utf8_lossy(&cell).into_owned()),
                });
            }
        }
        Ok(Some(now))
    }

    async fn carry_out(
        &self,
        session: &Session,
        steps: &[Prepared],
        applied: &mut Applied,
    ) -> Result<Vec<(i64, Option<Rows>)>> {
        let dialect = session.dialect();
        let mut results = Vec::new();
        for prepared in steps {
            if let Some(row) = prepared.row {
                self.compare(session, prepared, row).await?;
            }
            let outcome = session.execute(&prepared.step.statement).await?;
            if outcome.affected != Some(1) {
                return Err(Problem::refused(format!(
                    "{} rows would have been changed in place of one, by {}",
                    outcome.affected.unwrap_or(0),
                    prepared.step.statement
                )));
            }
            let after = match prepared.step.verb {
                Verb::Insert => self.pointer_after(dialect, None, &prepared.typed, outcome.last_id),
                _ => prepared.after.clone(),
            };
            let now = match (&prepared.step.verb, after) {
                (Verb::Delete, _) => None,
                (_, Some(pointer)) => self.read_back(session, prepared, &pointer, applied).await?,
                (_, None) => {
                    applied.reload = true;
                    None
                }
            };
            if let Some(row) = prepared.row {
                results.push((row, now));
            } else {
                applied.reload = true;
            }
            applied.rows += 1;
        }
        Ok(results)
    }

    /// Does all changes, or none of them.
    pub async fn apply(&mut self, session: &Session, changes: &[Change]) -> Result<Applied> {
        self.refuse_twice(session, changes).await?;
        let steps = self.prepare_all(session.dialect(), changes)?;
        let mut applied = Applied::default();
        let begin = if session.dialect().engine == Engine::Sqlite {
            "BEGIN IMMEDIATE"
        } else {
            "START TRANSACTION"
        };
        session.execute(begin).await?;
        let results = match self.carry_out(session, &steps, &mut applied).await {
            Ok(results) => results,
            Err(problem) => {
                if !problem.is_connection_gone() {
                    session.execute("ROLLBACK").await?;
                }
                if !self.table.transactional && applied.rows > 0 {
                    return Err(Problem::refused(format!(
                        "{} of {} changes were made and stay, because {} cannot take them back. Then: {problem}",
                        applied.rows,
                        steps.len(),
                        self.table.storage
                    )));
                }
                return Err(problem);
            }
        };
        session.execute("COMMIT").await.map_err(|problem| {
            if problem.is_connection_gone() {
                Problem::lost("nobody knows whether the changes were saved. Reload")
            } else {
                problem
            }
        })?;
        self.forget_wholes();
        let mut gone = Vec::new();
        for (row, now) in &results {
            match now {
                Some(now) => self.put(*row, Some(now)),
                None if !applied.reload => gone.push(*row),
                None => {}
            }
        }
        // From the back, so that the numbers of the others stay right.
        gone.sort_unstable();
        for row in gone.into_iter().rev() {
            self.put(row, None);
        }
        Ok(applied)
    }
}

/// The server kept what was typed, apart from how it writes it.
fn is_kept(column: &TableColumn, typed: &str, stored: Option<&[u8]>) -> bool {
    let Some(stored) = stored else {
        return false;
    };
    let Ok(text) = std::str::from_utf8(stored) else {
        return typed.as_bytes() == stored;
    };
    if typed.trim().eq_ignore_ascii_case(text) && column.kind.is_number() {
        return true;
    }
    match column.kind {
        Kind::Float => typed.trim().parse::<f32>().ok() == text.parse::<f64>().ok().map(to_single),
        Kind::Double => typed.trim().parse::<f64>().ok() == text.parse::<f64>().ok(),
        kind if kind.is_number() => same_decimal(typed.trim(), text),
        Kind::Bit | Kind::Json | Kind::Spatial => true,
        Kind::Binary => typed.as_bytes() == stored,
        Kind::Date | Kind::Time | Kind::DateTime | Kind::Timestamp => {
            let digits = |text: &str| {
                let all: String = text.chars().filter(char::is_ascii_digit).collect();
                all.trim_end_matches('0').to_owned()
            };
            digits(typed) == digits(text)
        }
        // Such a column makes a number of what looks like one.
        Kind::Other if is_number(typed) && is_number(text) => same_decimal(typed, text),
        _ => typed == text,
    }
}

#[expect(clippy::cast_possible_truncation, reason = "the column holds a single")]
fn to_single(number: f64) -> f32 {
    number as f32
}

/// The same number, with zeros that say nothing or without them.
fn same_decimal(left: &str, right: &str) -> bool {
    fn plain(text: &str) -> Option<(bool, String, String)> {
        let negative = text.starts_with('-');
        let text = text.trim_start_matches(['-', '+']);
        let (mantissa, exponent) = match text.split_once(['e', 'E']) {
            Some((mantissa, exponent)) => (
                mantissa,
                exponent
                    .parse::<i32>()
                    .ok()
                    .filter(|power| power.abs() <= 400)?,
            ),
            None => (text, 0),
        };
        let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
        let digits = format!("{whole}{fraction}");
        let point = i64::try_from(whole.len()).ok()? + i64::from(exponent);
        let (whole, fraction) = if point <= 0 {
            (
                String::new(),
                format!("{}{digits}", "0".repeat(usize::try_from(-point).ok()?)),
            )
        } else if usize::try_from(point).ok()? >= digits.len() {
            (
                format!(
                    "{digits}{}",
                    "0".repeat(usize::try_from(point).ok()? - digits.len())
                ),
                String::new(),
            )
        } else {
            let (whole, fraction) = digits.split_at(usize::try_from(point).ok()?);
            (whole.to_owned(), fraction.to_owned())
        };
        let whole = whole.trim_start_matches('0').to_owned();
        let fraction = fraction.trim_end_matches('0').to_owned();
        let is_zero = whole.is_empty() && fraction.is_empty();
        Some((negative && !is_zero, whole, fraction))
    }
    match (plain(left), plain(right)) {
        (Some(left), Some(right)) => left == right,
        _ => left.parse::<f64>().ok() == right.parse::<f64>().ok(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::tests::column;

    #[test]
    fn a_number_that_lost_digits_is_not_the_same() {
        for (typed, stored, same) in [
            ("12345678901234567891", "1.2345678901234567e+19", false),
            ("12345678901234567000", "1.2345678901234567e+19", true),
            ("1000", "1e3", true),
            ("0.00015", "1.5E-4", true),
            ("-2.50", "-2.5", true),
            ("0.1", "0.1000000000000000055", false),
            ("1", "1e0", true),
            ("100", "1e2", true),
            ("100", "1.0000001e2", false),
        ] {
            assert_eq!(same_decimal(typed, stored), same, "{typed} {stored}");
        }
    }

    #[test]
    fn what_is_typed_fits_its_column_or_is_refused() {
        let text = |text: &str| Input::Text(text.to_owned());
        let mysql = Dialect::new(Engine::MySql, false);
        let postgres = Dialect::new(Engine::Postgres, true);
        for (dialect, kind, input, wanted) in [
            (mysql, Kind::Integer, text(" 5 "), Some("5")),
            (mysql, Kind::Integer, text("5 OR 1"), None),
            (mysql, Kind::Double, text("0.5"), Some("0.5e0")),
            (mysql, Kind::Double, text("NaN"), None),
            (mysql, Kind::Bit, text("101"), Some("b'101'")),
            (mysql, Kind::Bit, text("2"), None),
            (mysql, Kind::Spatial, text("POINT(1 1)"), None),
            (mysql, Kind::Binary, text("a"), Some("X'61'")),
            (
                mysql,
                Kind::Binary,
                Input::Hex("00ff".to_owned()),
                Some("X'00FF'"),
            ),
            (mysql, Kind::Binary, Input::Hex("0".to_owned()), None),
            (mysql, Kind::Text, Input::Null, None),
            (mysql, Kind::Text, Input::Default, Some("DEFAULT")),
            (postgres, Kind::Double, text("NaN"), Some("'NaN'")),
            (postgres, Kind::Integer, text("5; DROP"), None),
            (postgres, Kind::Boolean, text("true"), Some("'true'")),
        ] {
            let mut one = column("c", kind);
            let written = literal(dialect, &one, &input, Tag::Plain).ok();
            assert_eq!(written.as_deref(), wanted, "{kind:?} {input:?}");
            one.generated = true;
            assert!(literal(dialect, &one, &input, Tag::Plain).is_err());
        }
    }

    #[test]
    fn knows_when_a_value_was_kept() {
        for (kind, typed, stored, is_same) in [
            (Kind::Float, "0.1", "0.10000000149011612", true),
            (Kind::Double, "1e2", "100", true),
            (Kind::Double, "nan", "NaN", true),
            (Kind::Decimal, "1.50", "1.5", true),
            (Kind::Decimal, "1.239", "1.24", false),
            (
                Kind::DateTime,
                "2024-01-01 1:2:3",
                "2024-01-01 01:02:03",
                false,
            ),
            (
                Kind::DateTime,
                "2024-01-01 10:00",
                "2024-01-01 10:00:00",
                true,
            ),
            (Kind::Text, "a", "a ", false),
        ] {
            let one = column("c", kind);
            let kept = is_kept(&one, typed, Some(stored.as_bytes()));
            assert_eq!(kept, is_same, "{typed} {stored}");
            assert!(!is_kept(&one, typed, None));
        }
    }

    #[test]
    fn notices_what_the_server_made_of_a_value() {
        let kept =
            |kind, typed, stored: &str| is_kept(&column("c", kind), typed, Some(stored.as_bytes()));
        assert!(kept(Kind::Decimal, "1.5", "1.50"));
        assert!(kept(Kind::Decimal, "-0", "0.00"));
        assert!(!kept(Kind::Decimal, "1.005", "1.01"));
        assert!(kept(Kind::Integer, "007", "7"));
        assert!(!kept(Kind::Integer, "9007199254740993", "9007199254740992"));
        assert!(kept(Kind::Float, "0.1", "0.10000000149011612"));
        assert!(!kept(Kind::Text, "a ", "a"));
        assert!(kept(Kind::Date, "2024-02-01", "2024-02-01"));
        assert!(kept(Kind::DateTime, "2024-02-01", "2024-02-01 00:00:00"));
        assert!(!kept(Kind::Date, "2024-02-31", "2024-03-02"));
        assert!(!is_kept(&column("c", Kind::Text), "a", None));
    }

    #[test]
    fn refuses_values_that_do_not_fit_the_column() {
        let dialect = Dialect::new(Engine::MySql, false);
        let of = |kind, input: Input| literal(dialect, &column("c", kind), &input, Tag::Null);
        assert!(of(Kind::Integer, Input::Text("1; DROP".to_owned())).is_err());
        assert!(of(Kind::Integer, Input::Text(String::new())).is_err());
        assert!(of(Kind::Text, Input::Null).is_err());
        assert!(of(Kind::Bit, Input::Text("2".to_owned())).is_err());
        assert!(of(Kind::Binary, Input::Hex("0".to_owned())).is_err());
        assert_eq!(
            of(Kind::Double, Input::Text("0.1".to_owned())).unwrap(),
            "0.1e0"
        );
        assert_eq!(of(Kind::Text, Input::Text(String::new())).unwrap(), "''");
        let mut computed = column("c", Kind::Text);
        computed.generated = true;
        assert!(literal(dialect, &computed, &Input::Text("a".to_owned()), Tag::Null).is_err());
    }
}
