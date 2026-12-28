//! Looking through a table of any size: pages that follow on each other by the key, and not by counting from the start.

use crate::catalog::{Table, TableColumn};
use crate::dump;
use crate::session::{Engine, Limit, Problem, Result, Session};
use crate::sql::lexer::{Token, tokens};
use crate::sql::quote::{Dialect, is_number, is_special};
use crate::value::{Kind, Rows, Tag, unhex};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

/// Rows of one page.
pub const PAGE: usize = 1000;
/// Rows that are kept. Beyond that the far end is let go, and read again when somebody goes back.
const MOST_ROWS: usize = 200_000;
/// Characters or bytes of a long value that a page brings along. The whole value is read when it is needed.
const START_OF_LONG: usize = 1000;
/// Servers sort long text by its start only.
const LONGEST_SORTED: u64 = 255;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Operator {
    Is,
    IsNot,
    Less,
    AtMost,
    Greater,
    AtLeast,
    Contains,
    ContainsNot,
    Starts,
    Ends,
    OneOf,
    Between,
    Null,
    NotNull,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Filter {
    /// `None` looks in every column.
    pub column: Option<String>,
    pub operator: Operator,
    #[serde(default)]
    pub value: String,
    /// The end of a range.
    #[serde(default)]
    pub until: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sort {
    pub column: String,
    #[serde(default)]
    pub descending: bool,
}

/// What is wanted of a table, and in which order.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct View {
    pub filters: Vec<Filter>,
    /// One matching filter is enough.
    pub any: bool,
    /// A condition in SQL, next to the filters.
    pub condition: String,
    pub sort: Vec<Sort>,
}

/// Whether a column holds `NULL`, or whether it does not.
fn null_test(dialect: Dialect, column: &TableColumn, is_null: bool) -> String {
    let name = dialect.name(&column.name);
    // A row in a cell counts as NULL when all of its fields are, and as neither when some of them are.
    let can_be_row = dialect.engine == Engine::Postgres && column.kind == Kind::Other;
    let test = match (can_be_row, is_null) {
        (false, true) => "IS NULL",
        (false, false) => "IS NOT NULL",
        (true, true) => "IS NOT DISTINCT FROM NULL",
        (true, false) => "IS DISTINCT FROM NULL",
    };
    format!("{name} {test}")
}

/// How a column is asked for, so that the answer is exact.
pub(crate) fn expression(dialect: Dialect, column: &TableColumn) -> String {
    let name = dialect.name(&column.name);
    match column.kind {
        // Printed as they are, singles and rounded doubles lose digits. A sum would lose the sign of zero.
        Kind::Float | Kind::Double if dialect.engine.is_mysql() => format!("({name} * 1e0)"),
        _ => name,
    }
}

/// A server sorts an `ENUM` or a `SET` by the places of its values in the list, and a copy has only the values.
fn place_of_choice(dialect: Dialect, column: &TableColumn) -> Option<String> {
    let is_set = column.type_name.to_lowercase().starts_with("set");
    let is_wanted = dialect.stands_for()?.is_mysql()
        && column.kind == Kind::Choice
        && !column.choices.is_empty()
        // A number has no room for the last two of 64.
        && !(is_set && column.choices.len() > 62);
    if !is_wanted {
        return None;
    }
    let name = dialect.name(&column.name);
    let parts = column
        .choices
        .iter()
        .zip(0..)
        .map(|(choice, place)| {
            Some(if is_set {
                let choice = dialect.text(&format!(",{choice},")).ok()?;
                let value = 1i64 << place;
                format!("(instr(',' || {name} || ',', {choice}) > 0) * {value}")
            } else {
                format!("WHEN {} THEN {}", dialect.text(choice).ok()?, place + 1)
            })
        })
        .collect::<Option<Vec<String>>>()?;
    Some(if is_set {
        format!("({})", parts.join(" + "))
    } else {
        format!("CASE {name} {} WHEN '' THEN 0 END", parts.join(" "))
    })
}

/// The start of a long value, and whether more follows.
fn start_of(dialect: Dialect, column: &TableColumn) -> (String, String) {
    let name = dialect.name(&column.name);
    if dialect.engine == Engine::Sqlite {
        // Cutting a number would turn it into text. And the length of a text ends at a zero byte, that of its bytes not.
        let is_long = format!(
            "(typeof({name}) IN ('text', 'blob') AND length(CAST({name} AS BLOB)) > {START_OF_LONG})"
        );
        return (
            format!("CASE WHEN {is_long} THEN substr({name}, 1, {START_OF_LONG}) ELSE {name} END"),
            is_long,
        );
    }
    if dialect.engine == Engine::Postgres {
        let (start, length) = if column.kind == Kind::Binary {
            (
                format!("substring({name} FROM 1 FOR {START_OF_LONG})"),
                format!("octet_length({name})"),
            )
        } else {
            (
                format!("left({name}::text, {START_OF_LONG})"),
                format!("char_length({name}::text)"),
            )
        };
        return (
            start,
            format!("CASE WHEN {length} > {START_OF_LONG} THEN 1 ELSE 0 END"),
        );
    }
    (
        format!("LEFT({name}, {START_OF_LONG})"),
        format!("CHAR_LENGTH({name}) > {START_OF_LONG}"),
    )
}

/// A column that can hold values too long to bring along with every row.
fn is_long(column: &TableColumn) -> bool {
    matches!(
        column.kind,
        Kind::Text | Kind::Binary | Kind::Json | Kind::Other
    ) && column
        .length
        .is_none_or(|length| length > START_OF_LONG as u64)
}

/// The same search in a copy, with the letters that count as equal on the server.
fn has(
    dialect: Dialect,
    engine: Engine,
    column: &TableColumn,
    (before, value, after): (&str, &str, &str),
) -> Result<String> {
    let name = dialect.name(&column.name);
    let text = match column.kind {
        Kind::Boolean => format!("CASE {name} WHEN 1 THEN 'true' WHEN 0 THEN 'false' END"),
        Kind::Float => format!("rownook_single({name})"),
        _ => name,
    };
    let place = match (before, after) {
        ("", _) => 1,
        (_, "") => 2,
        _ => 0,
    };
    Ok(format!(
        "rownook_has({text}, {}, {place}, {})",
        dialect.text(value)?,
        dump::sameness(engine, column)
    ))
}

fn like(
    dialect: Dialect,
    column: &TableColumn,
    before: &str,
    value: &str,
    after: &str,
) -> Result<String> {
    let name = dialect.name(&column.name);
    if let Some(engine) = dialect.stands_for() {
        return has(dialect, engine, column, (before, value, after));
    }
    let mut pattern = String::from(before);
    for letter in value.chars() {
        if matches!(letter, '|' | '%' | '_') {
            pattern.push('|');
        }
        pattern.push(letter);
    }
    pattern.push_str(after);
    if dialect.engine == Engine::Postgres {
        // The other engines do not tell large letters from small ones here, and compare numbers as text.
        return Ok(format!(
            "{name}::text ILIKE {} ESCAPE '|'",
            dialect.text(&pattern)?
        ));
    }
    Ok(format!(
        "{name} LIKE {} ESCAPE '|'",
        dialect.text(&pattern)?
    ))
}

/// What somebody typed, as a value that a column can be compared with.
fn typed(dialect: Dialect, column: &TableColumn, value: &str) -> Result<String> {
    let trimmed = value.trim();
    if dialect.stands_for().is_some() {
        match column.kind {
            // The type of the column in the copy decides how this is compared, and no digit is lost.
            kind if kind.is_number() && (is_number(trimmed) || is_special(trimmed)) => {
                return dialect.text(trimmed);
            }
            Kind::Bit if trimmed.bytes().all(|byte| matches!(byte, b'0' | b'1')) => {
                return dialect.text(&format!("{trimmed:0>width$}", width = column.width()));
            }
            Kind::Boolean => {
                return match trimmed.to_lowercase().as_str() {
                    "true" | "t" | "1" => Ok("true".to_owned()),
                    "false" | "f" | "0" => Ok("false".to_owned()),
                    _ => Err(Problem::refused(format!(
                        "{}: {trimmed} is not true or false",
                        column.name
                    ))),
                };
            }
            _ => {}
        }
    }
    match column.kind {
        kind if kind.is_number() && dialect.engine == Engine::Postgres => {
            if is_number(trimmed) || is_special(trimmed) {
                dialect.text(trimmed)
            } else {
                Err(Problem::refused(format!(
                    "{}: {trimmed} is not a number",
                    column.name
                )))
            }
        }
        Kind::Float if is_number(trimmed) => {
            // The column holds the nearest single, so that is what has to be looked for.
            let single: f32 = trimmed.parse().map_err(Problem::refused)?;
            Ok(format!("{:e}", f64::from(single)))
        }
        kind if kind.is_number() => {
            if is_number(trimmed) {
                Ok(trimmed.to_owned())
            } else {
                Err(Problem::refused(format!(
                    "{}: {trimmed} is not a number",
                    column.name
                )))
            }
        }
        Kind::Bit if trimmed.bytes().all(|b| matches!(b, b'0' | b'1')) && !trimmed.is_empty() => {
            Ok(format!("b'{trimmed}'"))
        }
        Kind::Binary | Kind::Spatial => {
            let digits = trimmed.strip_prefix("0x").map(str::to_owned).or_else(|| {
                (trimmed.len() == 36 && trimmed.matches('-').count() == 4)
                    .then(|| trimmed.replace('-', ""))
            });
            Ok(match digits.as_deref().and_then(unhex) {
                Some(bytes) => dialect.bytes(&bytes),
                None => dialect.bytes(value.as_bytes()),
            })
        }
        _ => dialect.text(value),
    }
}

fn filter(dialect: Dialect, table: &Table, filter: &Filter) -> Result<String> {
    let Some(name) = &filter.column else {
        let parts = table
            .columns
            .iter()
            .filter(|column| !column.kind.is_bytes())
            .map(|column| like(dialect, column, "%", &filter.value, "%"))
            .collect::<Result<Vec<String>>>()?;
        if filter.operator != Operator::Contains || parts.is_empty() {
            return Err(Problem::refused("Choose a column"));
        }
        return Ok(format!("({})", parts.join(" OR ")));
    };
    let column = table
        .column(name)
        .map(|place| &table.columns[place])
        .ok_or_else(|| Problem::refused(format!("There is no column {name}")))?;
    let name = dialect.name(name);
    let compare = |sign: &str| {
        Ok(format!(
            "{name} {sign} {}",
            typed(dialect, column, &filter.value)?
        ))
    };
    match filter.operator {
        Operator::Is => compare("="),
        Operator::IsNot => Ok(format!(
            "({name} <> {} OR {})",
            typed(dialect, column, &filter.value)?,
            null_test(dialect, column, true)
        )),
        Operator::Less => compare("<"),
        Operator::AtMost => compare("<="),
        Operator::Greater => compare(">"),
        Operator::AtLeast => compare(">="),
        Operator::Contains => like(dialect, column, "%", &filter.value, "%"),
        Operator::ContainsNot => Ok(format!(
            "(NOT ({}) OR {})",
            like(dialect, column, "%", &filter.value, "%")?,
            null_test(dialect, column, true)
        )),
        Operator::Starts => like(dialect, column, "", &filter.value, "%"),
        Operator::Ends => like(dialect, column, "%", &filter.value, ""),
        Operator::OneOf => {
            let values = filter
                .value
                .split([',', '\n'])
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(|value| typed(dialect, column, value))
                .collect::<Result<Vec<String>>>()?;
            if values.is_empty() {
                return Err(Problem::refused(format!("{}: no values", column.name)));
            }
            Ok(format!("{name} IN ({})", values.join(", ")))
        }
        Operator::Between => Ok(format!(
            "{name} BETWEEN {} AND {}",
            typed(dialect, column, &filter.value)?,
            typed(dialect, column, &filter.until)?
        )),
        Operator::Null => Ok(null_test(dialect, column, true)),
        Operator::NotNull => Ok(null_test(dialect, column, false)),
    }
}

/// A condition that somebody typed, in brackets that it cannot leave.
fn enclosed(dialect: Dialect, condition: &str) -> Result<String> {
    let bad = || Problem::refused("That is not one whole condition");
    let text = format!("({condition}\n)");
    let mut depth = 0usize;
    let mut last = 0;
    let pieces = tokens(dialect, &text);
    for (place, piece) in pieces.iter().enumerate() {
        if piece.token == Token::Executed || piece.is_symbol(&text, ";") {
            return Err(bad());
        }
        if piece.is_symbol(&text, "(") {
            depth += 1;
        } else if piece.is_symbol(&text, ")") {
            depth -= 1;
            if depth == 0 && place + 1 != pieces.len() {
                return Err(bad());
            }
        }
        last = piece.end;
    }
    if depth != 0 || last != text.len() || pieces.len() < 3 {
        return Err(bad());
    }
    Ok(text)
}

impl View {
    /// Everything after `WHERE`, or nothing.
    pub fn condition(&self, dialect: Dialect, table: &Table) -> Result<Option<String>> {
        let filters = self
            .filters
            .iter()
            .map(|wanted| filter(dialect, table, wanted))
            .collect::<Result<Vec<String>>>()?;
        let mut parts = Vec::new();
        if !filters.is_empty() {
            parts.push(format!(
                "({})",
                filters.join(if self.any { " OR " } else { " AND " })
            ));
        }
        if !self.condition.trim().is_empty() {
            parts.push(enclosed(dialect, &self.condition)?);
        }
        Ok((!parts.is_empty()).then(|| parts.join(" AND ")))
    }
}

#[derive(Clone, Copy, Debug)]
struct Step {
    column: usize,
    descending: bool,
}

/// How a page finds the one after it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Paging {
    /// From the last row on. Always fast.
    Key,
    /// By counting from the start, where a value cannot be compared the way it is sorted.
    Offset,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Direction {
    Forward,
    Back,
}

/// A table that somebody looks at. Rows are numbered from the first one that was read, back into negative numbers.
#[derive(Debug)]
pub struct Browser {
    pub table: Arc<Table>,
    pub view: View,
    /// The columns that name a row, when there are any.
    pub identity: Option<Vec<usize>>,
    /// For a long column, the place of the answer to whether more of it follows.
    long: Vec<Option<usize>>,
    condition: Option<String>,
    order: Vec<Step>,
    paging: Paging,
    pages: VecDeque<Rows>,
    /// Long values that were read in full, by row and column.
    wholes: HashMap<(i64, usize), Vec<u8>>,
    first: i64,
    /// Rows of the table before the first page, when that is known.
    skipped: usize,
    pub has_start: bool,
    pub has_end: bool,
}

impl Browser {
    pub fn new(dialect: Dialect, table: Arc<Table>, view: View) -> Result<Self> {
        let identity = table.identity();
        let condition = view.condition(dialect, &table)?;
        let mut order = Vec::new();
        for sort in &view.sort {
            let column = table
                .column(&sort.column)
                .ok_or_else(|| Problem::refused(format!("There is no column {}", sort.column)))?;
            order.push(Step {
                column,
                descending: sort.descending,
            });
        }
        let descending = order.last().is_some_and(|step| step.descending);
        for column in identity.iter().flatten() {
            if order.iter().all(|step| step.column != *column) {
                order.push(Step {
                    column: *column,
                    descending,
                });
            }
        }
        let is_exact = |step: &Step| {
            let column = &table.columns[step.column];
            if place_of_choice(dialect, column).is_some() {
                return false;
            }
            if !dialect.engine.is_mysql() {
                return true;
            }
            match column.kind {
                Kind::Integer
                | Kind::Decimal
                | Kind::Float
                | Kind::Double
                | Kind::Year
                | Kind::Date
                | Kind::Time
                | Kind::DateTime
                | Kind::Boolean => true,
                Kind::Text | Kind::Binary => {
                    column.length.is_some_and(|length| length <= LONGEST_SORTED)
                }
                _ => false,
            }
        };
        let paging = if identity.is_some() && order.iter().all(is_exact) {
            Paging::Key
        } else {
            Paging::Offset
        };
        let mut next = table.columns.len();
        let long = table
            .columns
            .iter()
            .enumerate()
            .map(|(place, column)| {
                let has_key = identity.as_ref().is_some_and(|key| !key.contains(&place));
                // What rows are sorted by is needed in full to find the next page.
                let is_sorted = order.iter().any(|step: &Step| step.column == place);
                let is_whole = !dialect.engine.is_mysql() && is_sorted;
                (has_key && !is_whole && is_long(column)).then(|| {
                    next += 1;
                    next - 1
                })
            })
            .collect();
        Ok(Self {
            table,
            view,
            identity,
            long,
            condition,
            order,
            paging,
            pages: VecDeque::new(),
            wholes: HashMap::new(),
            first: 0,
            skipped: 0,
            has_start: true,
            has_end: false,
        })
    }

    pub fn len(&self) -> usize {
        self.pages.iter().map(Rows::len).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The number of the first row that is here.
    pub fn first(&self) -> i64 {
        self.first
    }

    fn locate(&self, row: i64) -> Option<(&Rows, usize)> {
        let mut rest = usize::try_from(row.checked_sub(self.first)?).ok()?;
        for page in &self.pages {
            if rest < page.len() {
                return Some((page, rest));
            }
            rest -= page.len();
        }
        None
    }

    /// The row as the server sent it. The outer `None` is a row that is not here.
    pub fn cell(&self, row: i64, column: usize) -> Option<(Tag, Option<&[u8]>)> {
        let (page, place) = self.locate(row)?;
        Some((page.tag(place, column), page.cell(place, column)))
    }

    /// Only the start of this value is here.
    pub fn is_cut(&self, row: i64, column: usize) -> bool {
        self.long[column]
            .and_then(|flag| self.cell(row, flag))
            .is_some_and(|(_, cell)| cell == Some(b"1"))
    }

    fn selection(&self, dialect: Dialect) -> String {
        let mut parts: Vec<String> = self
            .table
            .columns
            .iter()
            .zip(&self.long)
            .map(|(column, long)| {
                if long.is_some() {
                    start_of(dialect, column).0
                } else {
                    expression(dialect, column)
                }
            })
            .collect();
        for (column, _) in self
            .table
            .columns
            .iter()
            .zip(&self.long)
            .filter(|(_, long)| long.is_some())
        {
            parts.push(start_of(dialect, column).1);
        }
        parts.join(", ")
    }

    fn sorting(&self, dialect: Dialect, direction: Direction) -> String {
        let steps: Vec<String> = self
            .order
            .iter()
            .map(|step| {
                let descending = step.descending != (direction == Direction::Back);
                let column = &self.table.columns[step.column];
                let name =
                    place_of_choice(dialect, column).unwrap_or_else(|| dialect.name(&column.name));
                // PostgreSQL puts NULL at the other end than SQLite.
                let nulls = match (dialect.stands_for(), descending) {
                    (Some(Engine::Postgres), true) => " NULLS FIRST",
                    (Some(Engine::Postgres), false) => " NULLS LAST",
                    _ => "",
                };
                format!("{name}{}{nulls}", if descending { " DESC" } else { "" })
            })
            .collect();
        if steps.is_empty() {
            String::new()
        } else {
            format!(" ORDER BY {}", steps.join(", "))
        }
    }

    fn literal(&self, dialect: Dialect, row: i64, column: usize) -> Result<Option<String>> {
        let (tag, cell) = self
            .cell(row, column)
            .ok_or_else(|| Problem::refused("That row is no longer here"))?;
        let about = &self.table.columns[column];
        let width = about.width();
        cell.map(|cell| dialect.cell(about.kind, width, tag, Some(cell)))
            .transpose()
    }

    /// The condition for everything after a row, in the order of the view.
    fn beyond(&self, dialect: Dialect, row: i64, direction: Direction) -> Result<String> {
        let mut same = Vec::new();
        let mut ways = Vec::new();
        let null_is_low = dialect.stands_for().unwrap_or(dialect.engine) != Engine::Postgres;
        for step in &self.order {
            let column = &self.table.columns[step.column];
            let name = dialect.name(&column.name);
            let descending = step.descending != (direction == Direction::Back);
            let mut value = self.literal(dialect, row, step.column)?;
            if dialect.engine == Engine::Postgres && column.kind == Kind::Other {
                // A row in a cell is not compared with a text that could be one.
                value = value.map(|value| format!("{value}::{}", column.type_name));
            }
            let next = match (&value, descending == null_is_low) {
                // `NULL` comes last here, so nothing follows it.
                (None, true) => None,
                (None, false) => Some(null_test(dialect, column, false)),
                (Some(value), null_follows) => {
                    let sign = if descending { "<" } else { ">" };
                    Some(if null_follows && column.nullable {
                        format!(
                            "({name} {sign} {value} OR {})",
                            null_test(dialect, column, true)
                        )
                    } else {
                        format!("{name} {sign} {value}")
                    })
                }
            };
            if let Some(next) = next {
                let mut all: Vec<String> = same.clone();
                all.push(next);
                ways.push(all.join(" AND "));
            }
            same.push(value.map_or_else(
                || null_test(dialect, column, true),
                |value| format!("{name} = {value}"),
            ));
        }
        Ok(if ways.is_empty() {
            "1 = 0".to_owned()
        } else {
            format!("({})", ways.join(" OR "))
        })
    }

    async fn ask(
        &self,
        session: &Session,
        beyond: Option<String>,
        direction: Direction,
        range: (usize, usize),
    ) -> Result<Rows> {
        let dialect = session.dialect();
        let conditions: Vec<String> = self.condition.iter().cloned().chain(beyond).collect();
        let condition = if conditions.is_empty() {
            String::new()
        } else {
            format!(" WHERE {}", conditions.join(" AND "))
        };
        let (skip, count) = range;
        let offset = if skip == 0 {
            String::new()
        } else {
            format!(" OFFSET {skip}")
        };
        let statement = format!(
            "SELECT {} FROM {}{condition}{} LIMIT {count}{offset}",
            self.selection(dialect),
            self.table.sql_name(dialect),
            self.sorting(dialect, direction),
        );
        let limit = Limit {
            may_stop: true,
            ..Limit::EVERYTHING
        };
        let results = session.results(&statement, limit).await?;
        let mut rows: Option<Rows> = None;
        for part in results.into_iter().flat_map(|result| result.rows) {
            match &mut rows {
                None => rows = Some(part),
                Some(rows) => (0..part.len()).for_each(|row| rows.push_row(&part, row)),
            }
        }
        let rows = rows.unwrap_or_default();
        Ok(match direction {
            Direction::Forward => rows,
            Direction::Back => rows.reversed(),
        })
    }

    /// A statement for every row of the view with whole values, in its order.
    pub fn everything(&self, dialect: Dialect) -> String {
        let columns: Vec<String> = self
            .table
            .columns
            .iter()
            .map(|column| {
                let name = dialect.name(&column.name);
                match expression(dialect, column) {
                    plain if plain == name => name,
                    other => format!("{other} AS {name}"),
                }
            })
            .collect();
        let condition = self
            .condition
            .as_ref()
            .map_or_default(|condition| format!(" WHERE {condition}"));
        format!(
            "SELECT {} FROM {}{condition}{}",
            columns.join(", "),
            self.table.sql_name(dialect),
            self.sorting(dialect, Direction::Forward)
        )
    }

    /// Reads the first page again and forgets all others.
    pub async fn start(&mut self, session: &Session) -> Result<()> {
        let rows = self
            .ask(session, None, Direction::Forward, (0, PAGE))
            .await?;
        self.has_start = true;
        self.has_end = rows.len() < PAGE;
        self.skipped = 0;
        self.replace(rows);
        Ok(())
    }

    /// Goes to the last rows without reading those before them.
    pub async fn end(&mut self, session: &Session) -> Result<()> {
        if self.paging == Paging::Key {
            let rows = self.ask(session, None, Direction::Back, (0, PAGE)).await?;
            self.has_start = rows.len() < PAGE;
            self.has_end = true;
            self.replace(rows);
            return Ok(());
        }
        let count = usize::try_from(self.count(session).await?).map_err(Problem::refused)?;
        let skip = count.saturating_sub(PAGE);
        let rows = self
            .ask(session, None, Direction::Forward, (skip, PAGE))
            .await?;
        self.has_start = skip == 0;
        self.has_end = true;
        self.skipped = skip;
        self.replace(rows);
        Ok(())
    }

    fn replace(&mut self, rows: Rows) {
        self.wholes.clear();
        self.first = 0;
        self.pages.clear();
        if !rows.is_empty() {
            self.pages.push_back(rows);
        }
    }

    /// Reads one page more on one side.
    pub async fn more(&mut self, session: &Session, direction: Direction) -> Result<()> {
        let has_all = match direction {
            Direction::Forward => self.has_end,
            Direction::Back => self.has_start,
        };
        if has_all {
            return Ok(());
        }
        let count = self.len();
        if count == 0 {
            return self.start(session).await;
        }
        let edge = match direction {
            Direction::Forward => self.first + i64::try_from(count).unwrap_or(i64::MAX) - 1,
            Direction::Back => self.first,
        };
        let rows = match self.paging {
            Paging::Key => {
                let beyond = self.beyond(session.dialect(), edge, direction)?;
                self.ask(session, Some(beyond), direction, (0, PAGE))
                    .await?
            }
            Paging::Offset => {
                let (skip, wanted) = match direction {
                    Direction::Forward => (self.skipped + count, PAGE),
                    Direction::Back => {
                        let skip = self.skipped.saturating_sub(PAGE);
                        (skip, self.skipped - skip)
                    }
                };
                self.ask(session, None, Direction::Forward, (skip, wanted))
                    .await?
            }
        };
        let is_last = rows.len() < PAGE;
        match direction {
            Direction::Forward => {
                self.has_end = is_last;
                if !rows.is_empty() {
                    self.pages.push_back(rows);
                }
                while self.len() > MOST_ROWS
                    && let Some(gone) = self.pages.pop_front()
                {
                    self.first += i64::try_from(gone.len()).unwrap_or(0);
                    self.skipped += gone.len();
                    self.has_start = false;
                }
            }
            Direction::Back => {
                self.first -= i64::try_from(rows.len()).unwrap_or(0);
                self.skipped = self.skipped.saturating_sub(rows.len());
                self.has_start = match self.paging {
                    Paging::Key => is_last,
                    Paging::Offset => self.skipped == 0,
                };
                if !rows.is_empty() {
                    self.pages.push_front(rows);
                }
                while self.len() > MOST_ROWS && self.pages.pop_back().is_some() {
                    self.has_end = false;
                }
            }
        }
        Ok(())
    }

    /// Counts the rows of the view, which can take long.
    pub async fn count(&self, session: &Session) -> Result<u64> {
        let dialect = session.dialect();
        let condition = self
            .condition
            .as_ref()
            .map_or_default(|condition| format!(" WHERE {condition}"));
        let table = self.table.sql_name(dialect);
        let answer = session
            .texts(&format!("SELECT COUNT(*) FROM {table}{condition}"))
            .await?;
        answer
            .first()
            .and_then(|row| row.first()?.as_deref()?.parse().ok())
            .ok_or_else(|| Problem::garbled("no count"))
    }

    /// The condition that names one row, and nothing else.
    pub fn pointer(&self, dialect: Dialect, row: i64) -> Result<String> {
        let identity = self
            .identity
            .as_ref()
            .ok_or_else(|| Problem::refused("The table has no unique key"))?;
        let parts = identity
            .iter()
            .map(|column| {
                let value = self
                    .literal(dialect, row, *column)?
                    .ok_or_else(|| Problem::refused("The key of the row is NULL"))?;
                let name = dialect.name(&self.table.columns[*column].name);
                Ok(format!("{name} = {value}"))
            })
            .collect::<Result<Vec<String>>>()?;
        Ok(parts.join(" AND "))
    }

    /// Pages bring only the start of the values of this column.
    pub(crate) fn long(&self, column: usize) -> bool {
        self.long[column].is_some()
    }

    pub(crate) fn known_whole(&self, row: i64, column: usize) -> Option<&[u8]> {
        self.wholes.get(&(row, column)).map(Vec::as_slice)
    }

    pub(crate) fn forget_wholes(&mut self) {
        self.wholes.clear();
    }

    /// The whole of one value, from the row that `pointer` names.
    pub(crate) async fn fetch(
        &self,
        session: &Session,
        pointer: &str,
        column: usize,
    ) -> Result<Option<Vec<u8>>> {
        let dialect = session.dialect();
        let statement = format!(
            "SELECT {} FROM {} WHERE {pointer}",
            expression(dialect, &self.table.columns[column]),
            self.table.sql_name(dialect),
        );
        let results = session.results(&statement, Limit::EVERYTHING).await?;
        match results.first().and_then(|result| result.rows.first()) {
            Some(rows) if rows.len() == 1 => Ok(rows.cell(0, 0).map(<[u8]>::to_vec)),
            _ => Err(Problem::refused(
                "The row is no longer in the table. Reload",
            )),
        }
    }

    /// The whole of a value of which only the start may be here.
    pub async fn whole(
        &mut self,
        session: &Session,
        row: i64,
        column: usize,
    ) -> Result<Option<Vec<u8>>> {
        let start = self
            .cell(row, column)
            .ok_or_else(|| Problem::refused("That row is no longer here"))?
            .1
            .map(<[u8]>::to_vec);
        if !self.is_cut(row, column) {
            return Ok(start);
        }
        let pointer = self.pointer(session.dialect(), row)?;
        let whole = self.fetch(session, &pointer, column).await?;
        match (&whole, start) {
            (Some(whole), Some(start)) if whole.starts_with(&start) => {
                self.wholes.insert((row, column), whole.clone());
            }
            _ => {
                return Err(Problem::refused(
                    "The value was changed on the server. Reload",
                ));
            }
        }
        Ok(whole)
    }

    /// Puts another content in place of a row, or takes the row out.
    pub(crate) fn put(&mut self, row: i64, content: Option<&Rows>) {
        let Some(mut rest) = row
            .checked_sub(self.first)
            .and_then(|place| usize::try_from(place).ok())
        else {
            return;
        };
        for page in &mut self.pages {
            if rest >= page.len() {
                rest -= page.len();
                continue;
            }
            let mut changed = Rows::new(page.width());
            for place in 0..page.len() {
                match content {
                    _ if place != rest => changed.push_row(page, place),
                    Some(content) => changed.push_row(content, 0),
                    None => {}
                }
            }
            *page = changed;
            break;
        }
        self.pages.retain(|page| !page.is_empty());
    }

    /// Reads one row again, by what names it.
    pub(crate) async fn reread(&self, session: &Session, pointer: &str) -> Result<Option<Rows>> {
        let dialect = session.dialect();
        let statement = format!(
            "SELECT {} FROM {} WHERE {pointer}",
            self.selection(dialect),
            self.table.sql_name(dialect),
        );
        let results = session.results(&statement, Limit::EVERYTHING).await?;
        let rows = results.into_iter().flat_map(|result| result.rows).next();
        Ok(rows.filter(|rows| rows.len() == 1))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::tests::{column, key, table};

    const MYSQL: Engine = Engine::MySql;

    fn dialect() -> Dialect {
        Dialect::new(MYSQL, false)
    }

    fn where_of(kind: Kind, operator: Operator, value: &str) -> Result<String> {
        let table = table(vec![column("c", kind)], Vec::new());
        let view = View {
            filters: vec![Filter {
                column: Some("c".to_owned()),
                operator,
                value: value.to_owned(),
                until: "9".to_owned(),
            }],
            ..View::default()
        };
        view.condition(dialect(), &table)
            .map(Option::unwrap_or_default)
    }

    #[test]
    fn writes_filters_for_the_kind_of_column() {
        for (kind, operator, value, sql) in [
            (
                Kind::Integer,
                Operator::Is,
                " 18446744073709551615 ",
                "(`c` = 18446744073709551615)",
            ),
            (Kind::Text, Operator::Is, "it's", "(`c` = 'it''s')"),
            (
                Kind::Text,
                Operator::Contains,
                "50%_|",
                "(`c` LIKE '%50|%|_||%' ESCAPE '|')",
            ),
            (
                Kind::Float,
                Operator::Is,
                "0.1",
                "(`c` = 1.0000000149011612e-1)",
            ),
            (Kind::Binary, Operator::Is, "0xFF00", "(`c` = X'FF00')"),
            (
                Kind::Binary,
                Operator::Is,
                "00112233-4455-6677-8899-aabbccddeeff",
                "(`c` = X'00112233445566778899AABBCCDDEEFF')",
            ),
            (
                Kind::Integer,
                Operator::OneOf,
                "1, 2,,3",
                "(`c` IN (1, 2, 3))",
            ),
            (
                Kind::Integer,
                Operator::Between,
                "1",
                "(`c` BETWEEN 1 AND 9)",
            ),
            (Kind::Bit, Operator::Is, "101", "(`c` = b'101')"),
        ] {
            assert_eq!(where_of(kind, operator, value).unwrap(), sql);
        }
        assert!(where_of(Kind::Integer, Operator::Is, "1 OR 1=1").is_err());
        assert!(where_of(Kind::Integer, Operator::OneOf, " , ").is_err());
    }

    #[test]
    fn a_condition_stays_in_its_brackets() {
        for condition in [
            "1) OR (1",
            "1; DROP TABLE a",
            "1 -- ",
            "'open",
            "1 /* open",
            "1 /*! ) */",
            "",
            "(1",
        ] {
            if condition == "1 -- " {
                // The line ends before the bracket, so this one is harmless.
                assert!(enclosed(dialect(), condition).is_ok());
                continue;
            }
            assert!(enclosed(dialect(), condition).is_err(), "{condition}");
        }
        assert!(enclosed(dialect(), "a = ')' AND (b OR c)").is_ok());
    }

    fn browser(columns: Vec<TableColumn>, sort: &[(&str, bool)], row: &[Option<&[u8]>]) -> Browser {
        let view = View {
            sort: sort
                .iter()
                .map(|(column, descending)| Sort {
                    column: (*column).to_owned(),
                    descending: *descending,
                })
                .collect(),
            ..View::default()
        };
        let table = Arc::new(table(columns, vec![key(&["id"], true, true)]));
        let mut browser = Browser::new(dialect(), table, view).unwrap();
        let mut rows = Rows::new(row.len());
        for cell in row {
            rows.push(*cell);
        }
        rows.end_row();
        browser.replace(rows);
        browser
    }

    #[test]
    fn follows_the_order_past_null() {
        use Direction::{Back, Forward};

        let mut name = column("n", Kind::Integer);
        name.nullable = true;
        let columns = vec![column("id", Kind::Integer), name];
        let at = |sort, value, direction| {
            browser(columns.clone(), &[("n", sort)], &[Some(b"7"), value])
                .beyond(dialect(), 0, direction)
                .unwrap()
        };
        assert_eq!(
            at(false, Some(&b"5"[..]), Forward),
            "(`n` > 5 OR `n` = 5 AND `id` > 7)"
        );
        assert_eq!(
            at(true, Some(&b"5"[..]), Forward),
            "((`n` < 5 OR `n` IS NULL) OR `n` = 5 AND `id` < 7)"
        );
        assert_eq!(
            at(false, None, Forward),
            "(`n` IS NOT NULL OR `n` IS NULL AND `id` > 7)"
        );
        assert_eq!(at(true, None, Forward), "(`n` IS NULL AND `id` < 7)");
        assert_eq!(at(false, None, Back), "(`n` IS NULL AND `id` < 7)");
    }

    #[test]
    fn a_sort_that_cannot_be_compared_is_counted() {
        let columns = vec![column("id", Kind::Integer), column("e", Kind::Choice)];
        let counted = browser(columns.clone(), &[("e", false)], &[Some(b"1"), Some(b"x")]);
        assert_eq!(counted.paging, Paging::Offset);
        let compared = browser(columns, &[], &[Some(b"1"), Some(b"x")]);
        assert_eq!(compared.paging, Paging::Key);
    }

    #[test]
    fn rows_can_be_replaced_and_taken_out() {
        let columns = vec![column("id", Kind::Integer)];
        let mut browser = browser(columns, &[], &[Some(b"1")]);
        let mut other = Rows::new(1);
        other.push(Some(b"2"));
        other.end_row();
        browser.put(0, Some(&other));
        assert_eq!(browser.cell(0, 0), Some((Tag::Plain, Some(&b"2"[..]))));
        browser.put(0, None);
        assert!(browser.is_empty());
        assert_eq!(browser.cell(0, 0), None);
    }
}
