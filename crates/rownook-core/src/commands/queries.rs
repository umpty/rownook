//! What somebody writes, and what comes back.

use super::{Core, InWorkspace, Query, Running, Sheet, answer};
use crate::dump::remarks;
use crate::session::{Engine, Event, Limit, Outcome, Problem, Result, Session, Transaction};
use crate::sql::classify::{self, Danger, Effect, classify};
use crate::sql::lexer::{Token, tokens};
use crate::sql::split;
use crate::store::Entry;
use crate::value::{Column, Rows};
use crate::workspace::{Purpose, hold, is_answering};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::{Mutex as Lock, mpsc};

#[derive(Deserialize)]
pub(super) struct Script {
    query: u32,
    text: String,
}

#[derive(Deserialize)]
pub(super) struct Reach {
    query: u32,
    target: String,
}

#[derive(Deserialize)]
pub(super) struct Run {
    query: u32,
    statement: String,
    #[serde(default = "usual_rows")]
    rows: usize,
}

fn usual_rows() -> usize {
    10_000
}

#[derive(Serialize)]
pub(super) struct Statement {
    /// Its place in the text, counted as a window counts.
    start: usize,
    end: usize,
    text: String,
    effect: Effect,
    danger: Option<Danger>,
    target: Option<String>,
}

#[derive(Serialize)]
pub(super) struct Part {
    sheet: Option<u32>,
    columns: Vec<Column>,
    count: usize,
    outcome: Outcome,
}

impl Core {
    pub(super) fn open_query(&self, at: InWorkspace) -> Result<Value> {
        let query = Query {
            workspace: self.workspace(at.workspace)?,
            session: Lock::new(None),
            running: Mutex::new(None),
            schema: Mutex::new((!at.schema.is_empty()).then_some(at.schema)),
        };
        let id = self.number();
        hold(&self.queries).insert(id, Arc::new(query));
        answer(id)
    }

    pub(super) async fn close_query(&self, of: &Script) -> Result<Value> {
        let query = hold(&self.queries).remove(&of.query);
        if let Some(query) = query {
            let running = hold(&query.running).clone();
            if let Some(session) = running {
                session.stop().await;
            }
            if let Some((session, _)) = query.session.lock().await.take() {
                session.close().await;
            }
        }
        Ok(Value::Null)
    }

    /// The statements in a text, and what is dangerous about them.
    pub(super) async fn statements(&self, script: &Script) -> Result<Value> {
        let query = self.query(script.query)?;
        let dialect = match &*query.session.lock().await {
            Some((session, _)) => session.dialect(),
            None => query.workspace.dialect(),
        };
        let text = &script.text;
        let mut statements = Vec::new();
        let (mut bytes, mut units) = (0, 0);
        let mut place = |at: usize| {
            units += text[bytes..at].encode_utf16().count();
            bytes = at;
            units
        };
        for span in split::split(dialect, text) {
            let statement = &text[span.start..span.end];
            let meaning = classify(dialect, statement);
            statements.push(Statement {
                start: place(span.start),
                end: place(span.end),
                text: statement.to_owned(),
                effect: meaning.effect,
                danger: meaning.danger,
                target: meaning.target,
            });
        }
        answer(statements)
    }

    /// How many rows a table has that somebody is about to change as a whole. `null` when counting takes too long.
    pub(super) async fn reach(&self, of: &Reach) -> Result<Value> {
        const PATIENCE: Duration = Duration::from_secs(5);
        let query = self.query(of.query)?;
        let session = query.workspace.borrow().await?;
        let dialect = session.dialect();
        let is_name = tokens(dialect, &of.target).iter().all(|piece| {
            matches!(piece.token, Token::Word | Token::Name) || piece.is_symbol(&of.target, ".")
        });
        if !is_name || of.target.is_empty() {
            return Err(Problem::refused("That is no table"));
        }
        let schema = hold(&query.schema).clone();
        let table = match schema {
            Some(schema) if !of.target.contains('.') => {
                format!("{}.{}", dialect.name(&schema), of.target)
            }
            _ => of.target.clone(),
        };
        let statement = format!("SELECT COUNT(*) FROM {table}");
        let mut count = std::pin::pin!(session.texts(&statement));
        let rows = tokio::select! {
            rows = &mut count => rows,
            () = tokio::time::sleep(PATIENCE) => tokio::join!(count, session.stop()).0,
        };
        if rows == Err(Problem::Stopped) {
            return Ok(Value::Null);
        }
        let count = rows?
            .into_iter()
            .next()
            .and_then(|row| row.into_iter().next()?);
        answer(count.and_then(|count| count.parse::<u64>().ok()))
    }

    pub(super) async fn run(&self, run: Run) -> Result<Value> {
        let query = self.query(run.query)?;
        refuse_in_read_only(&query.workspace, &run.statement)?;
        let mut slot = query.session.lock().await;
        let mut is_new = false;
        if let Some((session, since)) = slot.take() {
            if is_answering(&session, since).await {
                *slot = Some((session, since));
            } else if session.transaction() == Transaction::Open {
                return Err(Problem::lost("the open transaction is gone with it"));
            } else {
                is_new = true;
            }
        }
        let session = if let Some((session, _)) = slot.take() {
            session
        } else {
            let schema = hold(&query.schema).clone();
            query
                .workspace
                .session(Purpose::Queries, schema.as_deref())
                .await?
        };
        let dialect = session.dialect();
        let meaning = classify(dialect, &run.statement);
        let limit = Limit {
            rows: run.rows,
            bytes: 512 << 20,
            may_stop: meaning.effect == Effect::Read,
        };
        let started = Instant::now();
        let copy = query.workspace.dump().cloned();
        let schema_now = hold(&query.schema).clone().unwrap_or_default();
        let defined = match copy.clone() {
            Some(dump) => {
                let statement = run.statement.clone();
                tokio::task::spawn_blocking(move || dump.define(&statement, &schema_now))
                    .await
                    .map_err(Problem::refused)?
            }
            None => None,
        };
        let differs = match &copy {
            Some(dump) if defined.is_none() => remarks(dump.engine, &run.statement),
            _ => Vec::new(),
        };
        let (result, parts) = if let Some(result) = defined {
            match result {
                Ok(outcome) => (Ok(()), vec![self.part(None, outcome)]),
                Err(problem) => (Err(problem), Vec::new()),
            }
        } else {
            let _running = Running::new(&query.running, Arc::clone(&session));
            self.collect(&session, &run.statement, limit).await
        };
        let milliseconds = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        if meaning.effect == Effect::Session && result.is_ok() {
            *hold(&query.schema) = session.current_schema().await.unwrap_or_default();
        }
        let schema = hold(&query.schema).clone();
        let entry = history_entry(
            dialect,
            &query.workspace.connection.name,
            schema.as_deref(),
            &run.statement,
            milliseconds,
            result.as_ref().err(),
        );
        // Nothing of a file stays behind.
        let kept = if copy.is_none() {
            self.store.remember(&entry)
        } else {
            Ok(())
        };
        let transaction = session.transaction();
        *slot = Some((session, Instant::now()));
        Ok(json!({
            "parts": parts,
            "problem": result.err().map(|problem| json!({ "text": problem.to_string(), "problem": problem })),
            "milliseconds": milliseconds,
            "transaction": transaction,
            "schema": schema,
            "reconnected": is_new,
            "remarks": differs,
            "history": kept.err().map(|problem| problem.to_string()),
        }))
    }

    /// Runs a statement and keeps what comes back. What came before a problem is kept too.
    pub(super) async fn collect(
        &self,
        session: &Session,
        statement: &str,
        limit: Limit,
    ) -> (Result<()>, Vec<Part>) {
        let (sender, mut events) = mpsc::channel(4);
        let collect = async {
            let mut parts = Vec::new();
            let mut open: Option<(Vec<Column>, Vec<Rows>)> = None;
            let mut outcome = Outcome::default();
            while let Some(event) = events.recv().await {
                match event {
                    Event::Columns(columns) => open = Some((columns, Vec::new())),
                    Event::Rows(rows) => {
                        if let Some((_, kept)) = &mut open {
                            kept.push(rows);
                        }
                    }
                    Event::Done(done) => {
                        outcome = done;
                        parts.push(self.part(open.take(), outcome.clone()));
                    }
                }
            }
            if open.is_some() {
                outcome.cut = true;
                parts.push(self.part(open.take(), outcome));
            }
            parts
        };
        tokio::join!(session.run(statement.as_bytes(), limit, sender), collect)
    }

    pub(super) fn part(&self, open: Option<(Vec<Column>, Vec<Rows>)>, outcome: Outcome) -> Part {
        let Some((columns, rows)) = open else {
            return Part {
                sheet: None,
                columns: Vec::new(),
                count: 0,
                outcome,
            };
        };
        let id = self.number();
        let count = rows.iter().map(Rows::len).sum();
        let sheet = Sheet::Result {
            columns: columns.clone(),
            rows,
        };
        hold(&self.sheets).insert(id, Arc::new(sheet));
        Part {
            sheet: Some(id),
            columns,
            count,
            outcome,
        }
    }
}

fn refuse_in_read_only(workspace: &crate::workspace::Workspace, statement: &str) -> Result<()> {
    let dialect = workspace.dialect();
    if workspace.connection.read_only
        && dialect.engine != Engine::Sqlite
        && classify::breaks_read_only(dialect, statement)
    {
        return Err(Problem::refused("This connection is read only"));
    }
    Ok(())
}

/// What is kept of a statement that ran. When a text was hidden, a problem keeps only its code, because a server
/// repeats what stood near the mistake.
fn history_entry(
    dialect: crate::sql::quote::Dialect,
    connection: &str,
    schema: Option<&str>,
    statement: &str,
    milliseconds: u64,
    problem: Option<&Problem>,
) -> Entry {
    let kept = classify::without_secrets(dialect, statement);
    let is_hidden = kept != statement;
    Entry {
        at: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |time| time.as_secs()),
        connection: connection.to_owned(),
        schema: schema.map(str::to_owned),
        statement: kept,
        masked: is_hidden,
        milliseconds,
        problem: problem.map(|problem| {
            if is_hidden {
                problem.without_words()
            } else {
                problem.to_string()
            }
        }),
    }
}
