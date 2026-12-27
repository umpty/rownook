//! The one door for a window: a name of a command, what it needs, and what it answers. There is nothing else to reach.

use crate::browse::{Browser, Direction, View};
use crate::catalog::TableKind;
use crate::edit::Change;
use crate::export::{self, Output};
use crate::import;
use crate::job::Job;
use crate::session::{Engine, Event, Limit, Outcome, Problem, Result, Session, Transaction};
use crate::show;
use crate::sql::classify::{self, Danger, Effect, classify};
use crate::sql::lexer::{Token, tokens};
use crate::sql::quote::Dialect;
use crate::sql::split;
use crate::store::{Connection, Entry, Favourite, Store};
use crate::text::{Cell, Format, Writer};
use crate::value::{Column, Rows, Tag};
use crate::workspace::{Purpose, Workspace, hold, is_answering};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::{Mutex as Lock, mpsc, oneshot};

/// Where the passwords are. Only the store of the system is good enough.
pub trait Secrets: Send + Sync {
    /// The password of a connection, or `None` when there is none.
    fn get(&self, id: &str) -> Result<Option<String>, String>;
    fn set(&self, id: &str, password: &str) -> Result<(), String>;
    fn delete(&self, id: &str) -> Result<(), String>;
}

/// Something the window has to know without asking.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "event", rename_all = "kebab-case")]
pub enum Notice {
    /// SSH asks something. `secret` is an answer that must not be seen.
    Question { id: u32, text: String, secret: bool },
}

/// A result that is held here and shown in pieces.
enum Sheet {
    Table {
        workspace: Arc<Workspace>,
        browser: Box<Lock<Browser>>,
        running: Mutex<Option<Arc<Session>>>,
    },
    Result {
        columns: Vec<Column>,
        rows: Vec<Rows>,
    },
}

struct Query {
    workspace: Arc<Workspace>,
    session: Lock<Option<(Arc<Session>, Instant)>>,
    running: Mutex<Option<Arc<Session>>>,
    schema: Mutex<Option<String>>,
}

type Waiting = HashMap<u32, oneshot::Sender<Option<String>>>;

/// Everything the program holds. One for the whole program.
pub struct Core {
    store: Store,
    secrets: Box<dyn Secrets>,
    /// The environment for `ssh`, so that its questions come here.
    asker: Vec<(String, String)>,
    next: AtomicU32,
    workspaces: Mutex<HashMap<u32, Arc<Workspace>>>,
    sheets: Mutex<HashMap<u32, Arc<Sheet>>>,
    queries: Mutex<HashMap<u32, Arc<Query>>>,
    questions: Mutex<Waiting>,
    /// Files that somebody chose in a dialog. The page knows them by a word, and can name no others.
    files: Mutex<HashMap<String, PathBuf>>,
    jobs: Mutex<HashMap<u32, Arc<Job>>>,
    notices: mpsc::UnboundedSender<Notice>,
}

#[derive(Deserialize)]
struct Saved {
    connection: Connection,
    /// `None` leaves the password as it is. An empty one removes it.
    #[serde(default)]
    password: Option<String>,
}

#[derive(Deserialize)]
struct ById {
    id: String,
}

#[derive(Deserialize)]
struct InWorkspace {
    workspace: u32,
    #[serde(default)]
    schema: String,
    #[serde(default)]
    table: String,
    #[serde(default)]
    view: View,
}

#[derive(Deserialize)]
struct OfSheet {
    sheet: u32,
}

#[derive(Deserialize)]
struct Turn {
    sheet: u32,
    to: Destination,
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Destination {
    Start,
    End,
    Forward,
    Back,
}

#[derive(Deserialize)]
struct Window {
    sheet: u32,
    from: i64,
    count: usize,
}

#[derive(Deserialize)]
struct Place {
    sheet: u32,
    row: i64,
    column: usize,
}

#[derive(Deserialize)]
struct Excerpt {
    sheet: u32,
    from: i64,
    to: i64,
    column: Option<usize>,
    format: Format,
}

#[derive(Deserialize)]
struct Changes {
    sheet: u32,
    changes: Vec<Change>,
}

#[derive(Deserialize)]
struct Script {
    query: u32,
    text: String,
}

#[derive(Deserialize)]
struct Reach {
    query: u32,
    target: String,
}

#[derive(Deserialize)]
struct Run {
    query: u32,
    statement: String,
    #[serde(default = "usual_rows")]
    rows: usize,
}

fn usual_rows() -> usize {
    10_000
}

#[derive(Deserialize)]
struct Stop {
    #[serde(default)]
    query: Option<u32>,
    #[serde(default)]
    sheet: Option<u32>,
}

#[derive(Deserialize)]
struct Answer {
    id: u32,
    answer: Option<String>,
}

#[derive(Deserialize)]
struct Export {
    workspace: u32,
    schema: String,
    tables: Vec<String>,
    options: export::Options,
    file: String,
}

#[derive(Deserialize)]
struct ExportResult {
    /// The rows of a table with its filters and in its order.
    #[serde(default)]
    sheet: Option<u32>,
    /// Or what a statement returns, which is run again.
    #[serde(default)]
    query: Option<u32>,
    #[serde(default)]
    statement: String,
    format: Format,
    file: String,
}

#[derive(Deserialize)]
struct Import {
    workspace: u32,
    schema: String,
    file: String,
    /// The table for the rows of a CSV file. Without it the file holds statements.
    #[serde(default)]
    table: Option<String>,
    #[serde(default)]
    plan: Option<import::Plan>,
}

#[derive(Deserialize)]
struct LookCsv {
    file: String,
    #[serde(default)]
    separator: Option<char>,
}

#[derive(Deserialize)]
struct ByJob {
    job: u32,
}

#[derive(Deserialize)]
struct Drafts {
    id: String,
    texts: Option<Vec<String>>,
}

#[derive(Deserialize)]
struct Favourites {
    favourites: Vec<Favourite>,
}

#[derive(Serialize)]
struct Statement {
    /// Its place in the text, counted as a window counts.
    start: usize,
    end: usize,
    text: String,
    effect: Effect,
    danger: Option<Danger>,
    target: Option<String>,
}

#[derive(Serialize)]
struct Part {
    sheet: Option<u32>,
    columns: Vec<Column>,
    count: usize,
    outcome: Outcome,
}

fn parse<T: DeserializeOwned>(arguments: Value) -> Result<T> {
    serde_json::from_value(arguments).map_err(Problem::refused)
}

fn answer(value: impl Serialize) -> Result<Value> {
    serde_json::to_value(value).map_err(Problem::refused)
}

fn gone() -> Problem {
    Problem::refused("That is no longer open")
}

/// Holds a session where `stop` can find it, for as long as something runs on it.
struct Running<'a>(&'a Mutex<Option<Arc<Session>>>);

impl<'a> Running<'a> {
    fn new(place: &'a Mutex<Option<Arc<Session>>>, session: Arc<Session>) -> Self {
        *hold(place) = Some(session);
        Self(place)
    }
}

impl Drop for Running<'_> {
    fn drop(&mut self) {
        *hold(self.0) = None;
    }
}

/// A word that nobody can guess.
pub fn token() -> Result<String> {
    let random: [u8; 32] = crate::wire::auth::random()?;
    Ok(crate::value::hex(&random).to_lowercase())
}

impl Core {
    pub fn new(
        store: Store,
        secrets: Box<dyn Secrets>,
        asker: Vec<(String, String)>,
    ) -> (Arc<Self>, mpsc::UnboundedReceiver<Notice>) {
        let (notices, receiver) = mpsc::unbounded_channel();
        let core = Self {
            store,
            secrets,
            asker,
            next: AtomicU32::new(1),
            workspaces: Mutex::default(),
            sheets: Mutex::default(),
            queries: Mutex::default(),
            questions: Mutex::default(),
            files: Mutex::default(),
            jobs: Mutex::default(),
            notices,
        };
        (Arc::new(core), receiver)
    }

    fn number(&self) -> u32 {
        self.next.fetch_add(1, Ordering::Relaxed)
    }

    fn workspace(&self, id: u32) -> Result<Arc<Workspace>> {
        hold(&self.workspaces).get(&id).cloned().ok_or_else(gone)
    }

    fn sheet(&self, id: u32) -> Result<Arc<Sheet>> {
        hold(&self.sheets).get(&id).cloned().ok_or_else(gone)
    }

    fn query(&self, id: u32) -> Result<Arc<Query>> {
        hold(&self.queries).get(&id).cloned().ok_or_else(gone)
    }

    /// Hands a question of SSH to the window and waits for the answer.
    pub async fn ask(&self, text: String, secret: bool) -> Option<String> {
        let id = self.number();
        let (sender, receiver) = oneshot::channel();
        hold(&self.questions).insert(id, sender);
        let _ = self.notices.send(Notice::Question { id, text, secret });
        receiver.await.ok().flatten()
    }

    /// Does what `name` says.
    pub async fn call(&self, name: &str, arguments: Value) -> Result<Value> {
        match name {
            "connections" => answer(self.store.connections()?),
            "save-connection" => self.save_connection(parse(arguments)?),
            "delete-connection" => self.delete_connection(&parse(arguments)?),
            "connect" => self.connect(parse(arguments)?).await,
            "disconnect" => self.disconnect(&parse(arguments)?).await,
            "tables" => self.tables(parse(arguments)?).await,
            "names" => self.names(parse(arguments)?).await,
            "structure" => self.structure(parse(arguments)?).await,
            "browse" => self.browse(parse(arguments)?).await,
            "turn" => self.turn(&parse(arguments)?).await,
            "cells" => self.cells(&parse(arguments)?).await,
            "value" => self.value(&parse(arguments)?).await,
            "text" => self.text(&parse(arguments)?).await,
            "count" => self.count(&parse(arguments)?).await,
            "plan" => self.plan(&parse(arguments)?).await,
            "apply" => self.apply(&parse(arguments)?).await,
            "close-sheet" => {
                let of: OfSheet = parse(arguments)?;
                let sheet = hold(&self.sheets).remove(&of.sheet);
                drop(sheet);
                Ok(Value::Null)
            }
            "open-query" => self.open_query(parse(arguments)?),
            "close-query" => self.close_query(&parse(arguments)?).await,
            "statements" => self.statements(&parse(arguments)?).await,
            "reach" => self.reach(&parse(arguments)?).await,
            "run" => self.run(parse(arguments)?).await,
            "stop" => self.stop(&parse(arguments)?).await,
            "export" => self.export(parse(arguments)?).await,
            "export-result" => self.export_result(parse(arguments)?).await,
            "import" => self.import(parse(arguments)?).await,
            "look-csv" => self.look_csv(&parse(arguments)?).await,
            "job" => self.job(&parse(arguments)?),
            "stop-job" => self.stop_job(&parse(arguments)?).await,
            "history" => answer(self.store.history()?),
            "clear-history" => answer(self.store.clear_history()?),
            "favourites" => answer(self.store.favourites()?),
            "save-favourites" => {
                let all: Favourites = parse(arguments)?;
                answer(self.store.save_favourites(all.favourites)?)
            }
            "drafts" => self.drafts(parse(arguments)?),
            "answer" => {
                let answer: Answer = parse(arguments)?;
                if let Some(waiting) = hold(&self.questions).remove(&answer.id) {
                    let _ = waiting.send(answer.answer);
                }
                Ok(Value::Null)
            }
            _ => Err(Problem::refused(format!("There is no command {name}"))),
        }
    }

    fn save_connection(&self, saved: Saved) -> Result<Value> {
        let mut connection = saved.connection;
        if connection.id.is_empty() {
            let random: [u8; 8] = crate::wire::auth::random()?;
            connection.id = crate::value::hex(&random).to_lowercase();
        }
        self.store.save_connection(connection.clone())?;
        // The connection is saved, even when there is no place for its password.
        let trouble = match saved.password.as_deref() {
            None => None,
            Some("") => self.secrets.delete(&connection.id).err(),
            Some(password) => self.secrets.set(&connection.id, password).err(),
        };
        Ok(json!({ "connection": connection, "trouble": trouble }))
    }

    fn delete_connection(&self, by: &ById) -> Result<Value> {
        self.store.delete_connection(&by.id)?;
        let trouble = self.secrets.delete(&by.id).err();
        Ok(json!({ "trouble": trouble }))
    }

    async fn connect(&self, saved: Saved) -> Result<Value> {
        let connection = saved.connection;
        let password = match saved.password {
            Some(password) => password,
            None => match self.secrets.get(&connection.id) {
                Ok(Some(password)) => password,
                // Without a password it is still worth trying: the server says when it wants one.
                Ok(None) => String::new(),
                Err(trouble) => return Ok(json!({ "needs": "password", "trouble": trouble })),
            },
        };
        let was_empty = password.is_empty();
        let opened = Workspace::open(connection, password, self.asker.clone()).await;
        let workspace = match opened {
            Err(Problem::Server { code, message })
                if was_empty && (code.starts_with("1045") || code == "28P01") =>
            {
                return Ok(json!({ "needs": "password", "trouble": message }));
            }
            opened => Arc::new(opened?),
        };
        let session = workspace.borrow().await?;
        let schemas = session.schemas().await?;
        let current = session.current_schema().await?;
        let zone = session.time_zone().await?;
        let server = session.server().clone();
        drop(session);
        let id = self.number();
        let connection = workspace.connection.clone();
        hold(&self.workspaces).insert(id, workspace);
        Ok(json!({
            "workspace": id,
            "connection": connection,
            "server": server,
            "schemas": schemas,
            "schema": current,
            "zone": zone,
        }))
    }

    async fn disconnect(&self, at: &InWorkspace) -> Result<Value> {
        let workspace = hold(&self.workspaces)
            .remove(&at.workspace)
            .ok_or_else(gone)?;
        hold(&self.sheets).retain(|_, sheet| match &**sheet {
            Sheet::Table { workspace: of, .. } => !Arc::ptr_eq(of, &workspace),
            Sheet::Result { .. } => true,
        });
        workspace.close().await;
        Ok(Value::Null)
    }

    async fn tables(&self, at: InWorkspace) -> Result<Value> {
        let session = self.workspace(at.workspace)?.borrow().await?;
        answer(session.tables(&at.schema).await?)
    }

    async fn names(&self, at: InWorkspace) -> Result<Value> {
        let session = self.workspace(at.workspace)?.borrow().await?;
        answer(session.names(&at.schema).await?)
    }

    async fn structure(&self, at: InWorkspace) -> Result<Value> {
        let session = self.workspace(at.workspace)?.borrow().await?;
        answer(session.table(&at.schema, &at.table).await?)
    }

    async fn browse(&self, at: InWorkspace) -> Result<Value> {
        let workspace = self.workspace(at.workspace)?;
        let session = workspace.borrow().await?;
        let table = Arc::new(session.table(&at.schema, &at.table).await?);
        let browser = Browser::new(session.dialect(), Arc::clone(&table), at.view)?;
        let locked = if workspace.connection.read_only {
            Some("read-only")
        } else if table.kind != TableKind::Table {
            Some("view")
        } else if browser.identity.is_none() {
            Some("no-key")
        } else {
            None
        };
        let id = self.number();
        let identity = browser.identity.clone();
        let sheet = Sheet::Table {
            workspace,
            browser: Box::new(Lock::new(browser)),
            running: Mutex::new(None),
        };
        hold(&self.sheets).insert(id, Arc::new(sheet));
        Ok(json!({
            "sheet": id,
            "table": *table,
            "identity": identity.unwrap_or_default(),
            "locked": locked,
        }))
    }

    async fn turn(&self, turn: &Turn) -> Result<Value> {
        let sheet = self.sheet(turn.sheet)?;
        let Sheet::Table {
            workspace,
            browser,
            running,
        } = &*sheet
        else {
            return Err(gone());
        };
        let mut browser = browser.lock().await;
        let session = workspace.borrow().await?;
        let _running = Running::new(running, session.share());
        match turn.to {
            Destination::Start => browser.start(&session).await?,
            Destination::End => browser.end(&session).await?,
            Destination::Forward => browser.more(&session, Direction::Forward).await?,
            Destination::Back => browser.more(&session, Direction::Back).await?,
        }
        Ok(extent(&browser))
    }

    async fn cells(&self, window: &Window) -> Result<Value> {
        const MOST_AT_ONCE: usize = 2000;
        let sheet = self.sheet(window.sheet)?;
        let count = window.count.min(MOST_AT_ONCE);
        let rows: Vec<Vec<show::Shown>> = match &*sheet {
            Sheet::Table { browser, .. } => {
                let browser = browser.lock().await;
                let columns = &browser.table.columns;
                (window.from..)
                    .take(count)
                    .take_while(|row| browser.cell(*row, 0).is_some())
                    .map(|row| {
                        columns
                            .iter()
                            .enumerate()
                            .map(|(place, column)| {
                                let (tag, cell) =
                                    browser.cell(row, place).unwrap_or((Tag::Null, None));
                                let is_cut = browser.is_cut(row, place);
                                show::show(column.kind, width(column.length), tag, cell, is_cut)
                            })
                            .collect()
                    })
                    .collect()
            }
            Sheet::Result { columns, rows } => {
                let from = usize::try_from(window.from).unwrap_or(0);
                locate(rows, from)
                    .take(count)
                    .map(|(rows, row)| {
                        columns
                            .iter()
                            .enumerate()
                            .map(|(place, column)| {
                                let (tag, cell) = (rows.tag(row, place), rows.cell(row, place));
                                show::show(column.kind, column.bits(), tag, cell, false)
                            })
                            .collect()
                    })
                    .collect()
            }
        };
        answer(rows)
    }

    async fn value(&self, place: &Place) -> Result<Value> {
        let sheet = self.sheet(place.sheet)?;
        match &*sheet {
            Sheet::Table {
                workspace, browser, ..
            } => {
                let mut browser = browser.lock().await;
                if place.column >= browser.table.columns.len() {
                    return Err(gone());
                }
                let whole = if browser.is_cut(place.row, place.column) {
                    let session = workspace.borrow().await?;
                    browser.whole(&session, place.row, place.column).await?
                } else {
                    let (_, cell) = browser.cell(place.row, place.column).ok_or_else(gone)?;
                    cell.map(<[u8]>::to_vec)
                };
                let (tag, _) = browser.cell(place.row, place.column).ok_or_else(gone)?;
                let column = &browser.table.columns[place.column];
                answer(show::whole(
                    column.kind,
                    width(column.length),
                    tag,
                    whole.as_deref(),
                )?)
            }
            Sheet::Result { columns, rows } => {
                let row = usize::try_from(place.row).map_err(|_| gone())?;
                let (rows, row) = locate(rows, row).next().ok_or_else(gone)?;
                let column = columns.get(place.column).ok_or_else(gone)?;
                let (tag, cell) = (rows.tag(row, place.column), rows.cell(row, place.column));
                answer(show::whole(column.kind, column.bits(), tag, cell)?)
            }
        }
    }

    /// Whole values of some rows as text. All of it or a problem, and never a part without a word.
    async fn text(&self, wanted: &Excerpt) -> Result<Value> {
        const LARGEST: usize = 256 << 20;
        let sheet = self.sheet(wanted.sheet)?;
        let too_large = || Problem::refused("That is too much for the clipboard");
        let is_wanted = |place: &usize| wanted.column.is_none_or(|column| column == *place);
        match &*sheet {
            Sheet::Table {
                workspace, browser, ..
            } => {
                let mut browser = browser.lock().await;
                let session = workspace.borrow().await?;
                let table = Arc::clone(&browser.table);
                let places: Vec<usize> = (0..table.columns.len()).filter(is_wanted).collect();
                let names = places
                    .iter()
                    .map(|place| table.columns[*place].name.clone());
                let dialect = session.dialect();
                let mut writer = Writer::new(
                    wanted.format,
                    dialect,
                    &dialect.name(&table.name),
                    names.collect(),
                );
                for row in wanted.from..=wanted.to {
                    let mut wholes = Vec::with_capacity(places.len());
                    for place in &places {
                        wholes.push(browser.whole(&session, row, *place).await?);
                    }
                    let cells: Vec<Cell<'_>> = places
                        .iter()
                        .zip(&wholes)
                        .map(|(place, whole)| Cell {
                            kind: table.columns[*place].kind,
                            width: width(table.columns[*place].length),
                            tag: browser.cell(row, *place).map_or(Tag::Null, |(tag, _)| tag),
                            bytes: whole.as_deref(),
                        })
                        .collect();
                    writer.row(&cells)?;
                    if writer.len() > LARGEST {
                        return Err(too_large());
                    }
                }
                answer(writer.finish())
            }
            Sheet::Result { columns, rows } => {
                let places: Vec<usize> = (0..columns.len()).filter(is_wanted).collect();
                let names = places
                    .iter()
                    .map(|place| columns[*place].name.clone())
                    .collect();
                let dialect = Dialect::new(Engine::MySql, true);
                let mut writer = Writer::new(wanted.format, dialect, "result", names);
                let from = usize::try_from(wanted.from).map_err(|_| gone())?;
                let count = usize::try_from(wanted.to - wanted.from + 1).map_err(|_| gone())?;
                let mut written = 0;
                for (rows, row) in locate(rows, from).take(count) {
                    let cells: Vec<Cell<'_>> = places
                        .iter()
                        .map(|place| Cell {
                            kind: columns[*place].kind,
                            width: columns[*place].bits(),
                            tag: rows.tag(row, *place),
                            bytes: rows.cell(row, *place),
                        })
                        .collect();
                    writer.row(&cells)?;
                    written += 1;
                    if writer.len() > LARGEST {
                        return Err(too_large());
                    }
                }
                if written != count {
                    return Err(gone());
                }
                answer(writer.finish())
            }
        }
    }

    async fn count(&self, of: &OfSheet) -> Result<Value> {
        let sheet = self.sheet(of.sheet)?;
        let Sheet::Table {
            workspace,
            browser,
            running,
        } = &*sheet
        else {
            return Err(gone());
        };
        let session = workspace.borrow().await?;
        let _running = Running::new(running, session.share());
        let count = browser.lock().await.count(&session).await?;
        answer(count)
    }

    async fn plan(&self, of: &Changes) -> Result<Value> {
        let sheet = self.sheet(of.sheet)?;
        let Sheet::Table {
            workspace, browser, ..
        } = &*sheet
        else {
            return Err(gone());
        };
        let browser = browser.lock().await;
        let session = workspace.borrow().await?;
        answer(browser.plan(&session, &of.changes).await?)
    }

    async fn apply(&self, of: &Changes) -> Result<Value> {
        let sheet = self.sheet(of.sheet)?;
        let Sheet::Table {
            workspace, browser, ..
        } = &*sheet
        else {
            return Err(gone());
        };
        if workspace.connection.read_only {
            return Err(Problem::refused("This connection is only for reading"));
        }
        let mut browser = browser.lock().await;
        let session = workspace.borrow().await?;
        let applied = browser.apply(&session, &of.changes).await?;
        if applied.reload {
            browser.start(&session).await?;
        }
        Ok(json!({ "applied": applied, "extent": extent(&browser) }))
    }

    fn open_query(&self, at: InWorkspace) -> Result<Value> {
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

    async fn close_query(&self, of: &Script) -> Result<Value> {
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
    async fn statements(&self, script: &Script) -> Result<Value> {
        let query = self.query(script.query)?;
        let dialect = match &*query.session.lock().await {
            Some((session, _)) => session.dialect(),
            None => Dialect::new(query.workspace.connection.engine, false),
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
    async fn reach(&self, of: &Reach) -> Result<Value> {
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

    async fn run(&self, run: Run) -> Result<Value> {
        let query = self.query(run.query)?;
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
        let (result, parts) = {
            let _running = Running::new(&query.running, Arc::clone(&session));
            self.collect(&session, &run.statement, limit).await
        };
        let milliseconds = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        if meaning.effect == Effect::Session && result.is_ok() {
            *hold(&query.schema) = session.current_schema().await.unwrap_or_default();
        }
        let schema = hold(&query.schema).clone();
        let kept = self.store.remember(&Entry {
            at: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |time| time.as_secs()),
            connection: query.workspace.connection.name.clone(),
            schema: schema.clone(),
            statement: classify::without_secrets(dialect, &run.statement),
            milliseconds,
            problem: result.as_ref().err().map(ToString::to_string),
        });
        let transaction = session.transaction();
        *slot = Some((session, Instant::now()));
        Ok(json!({
            "parts": parts,
            "problem": result.err().map(|problem| json!({ "text": problem.to_string(), "problem": problem })),
            "milliseconds": milliseconds,
            "transaction": transaction,
            "schema": schema,
            "reconnected": is_new,
            "history": kept.err().map(|problem| problem.to_string()),
        }))
    }

    /// Runs a statement and keeps what comes back. What came before a problem is kept too.
    async fn collect(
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

    fn part(&self, open: Option<(Vec<Column>, Vec<Rows>)>, outcome: Outcome) -> Part {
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

    async fn stop(&self, stop: &Stop) -> Result<Value> {
        let mut running = Vec::new();
        if let Some(id) = stop.query {
            running.extend(hold(&self.query(id)?.running).clone());
        }
        if let Some(id) = stop.sheet
            && let Sheet::Table { running: place, .. } = &*self.sheet(id)?
        {
            running.extend(hold(place).clone());
        }
        for session in running {
            session.stop().await;
        }
        Ok(Value::Null)
    }

    /// Lets the page use a file that somebody chose. It gets a word for it and the name to show.
    pub fn grant(&self, path: PathBuf) -> Result<Value> {
        let word = token()?;
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned());
        hold(&self.files).insert(word.clone(), path);
        Ok(json!({ "file": word, "name": name }))
    }

    fn file(&self, word: &str) -> Result<PathBuf> {
        hold(&self.files).get(word).cloned().ok_or_else(gone)
    }

    /// Starts work that goes on after the answer, and gives its number.
    fn start(
        &self,
        job: Arc<Job>,
        work: impl Future<Output = Result<Value>> + Send + 'static,
    ) -> Result<Value> {
        let id = self.number();
        hold(&self.jobs).insert(id, Arc::clone(&job));
        tokio::spawn(async move { job.finish(work.await) });
        answer(id)
    }

    fn job(&self, by: &ByJob) -> Result<Value> {
        let job = hold(&self.jobs).get(&by.job).cloned().ok_or_else(gone)?;
        let progress = job.progress();
        if progress.done.is_some() || progress.problem.is_some() {
            hold(&self.jobs).remove(&by.job);
        }
        answer(progress)
    }

    async fn stop_job(&self, by: &ByJob) -> Result<Value> {
        let job = hold(&self.jobs).get(&by.job).cloned().ok_or_else(gone)?;
        job.stop().await;
        Ok(Value::Null)
    }

    async fn export(&self, wanted: Export) -> Result<Value> {
        let workspace = self.workspace(wanted.workspace)?;
        let out = Output::create(self.file(&wanted.file)?).await?;
        let session = workspace
            .session(Purpose::Queries, Some(&wanted.schema))
            .await?;
        let job = Arc::new(Job::default());
        job.uses(Arc::clone(&session));
        let known = Arc::clone(&job);
        self.start(job, async move {
            let report = export::sql(
                &session,
                &wanted.schema,
                &wanted.tables,
                &wanted.options,
                out,
                &known,
            );
            let report = report.await;
            session.close().await;
            answer(report?)
        })
    }

    async fn export_result(&self, wanted: ExportResult) -> Result<Value> {
        let path = self.file(&wanted.file)?;
        if let Some(id) = wanted.query {
            return self.export_query(id, wanted.statement, wanted.format, path);
        }
        let sheet = self.sheet(wanted.sheet.ok_or_else(gone)?)?;
        let Sheet::Table {
            workspace, browser, ..
        } = &*sheet
        else {
            return Err(gone());
        };
        let (statement, table) = {
            let browser = browser.lock().await;
            let session = workspace.borrow().await?;
            let statement = browser.everything(session.dialect());
            (statement, Arc::clone(&browser.table))
        };
        let out = Output::create(path).await?;
        let session = workspace
            .session(Purpose::Queries, Some(&table.schema))
            .await?;
        let job = Arc::new(Job::default());
        job.uses(Arc::clone(&session));
        let known = Arc::clone(&job);
        self.start(job, async move {
            let format = wanted.format;
            let report = export::result(&session, &statement, Some(&table), format, out, &known);
            let report = report.await;
            session.close().await;
            answer(report?)
        })
    }

    /// Runs a statement again where it ran before, because variables and an open transaction are only there.
    fn export_query(
        &self,
        id: u32,
        statement: String,
        format: Format,
        path: PathBuf,
    ) -> Result<Value> {
        let query = self.query(id)?;
        let dialect = Dialect::new(query.workspace.connection.engine, false);
        if classify(dialect, &statement).effect != Effect::Read {
            return Err(Problem::refused(
                "Only a statement that changes nothing is run again",
            ));
        }
        let job = Arc::new(Job::default());
        let known = Arc::clone(&job);
        self.start(job, async move {
            let mut slot = query.session.lock().await;
            let session = match &*slot {
                Some((session, since)) if is_answering(session, *since).await => {
                    Arc::clone(session)
                }
                _ => return Err(Problem::lost("run the query again first")),
            };
            known.check()?;
            let out = Output::create(path).await?;
            known.uses(Arc::clone(&session));
            let report = {
                let _running = Running::new(&query.running, Arc::clone(&session));
                export::result(&session, &statement, None, format, out, &known).await
            };
            *slot = Some((session, Instant::now()));
            drop(slot);
            answer(report?)
        })
    }

    async fn import(&self, wanted: Import) -> Result<Value> {
        let workspace = self.workspace(wanted.workspace)?;
        if workspace.connection.read_only {
            return Err(Problem::refused("This connection is only for reading"));
        }
        let path = self.file(&wanted.file)?;
        let purpose = if wanted.plan.is_some() {
            Purpose::Tables
        } else {
            Purpose::Queries
        };
        let session = workspace.session(purpose, Some(&wanted.schema)).await?;
        if session.dialect().engine == Engine::Postgres {
            // Otherwise a file that replaces a table could find one of the same name in another schema.
            let schema = session.dialect().name(&wanted.schema);
            session
                .execute(&format!("SET search_path = {schema}"))
                .await?;
        }
        let table = match &wanted.table {
            Some(name) => Some(session.table(&wanted.schema, name).await?),
            None => None,
        };
        let job = Arc::new(Job::default());
        job.uses(Arc::clone(&session));
        let known = Arc::clone(&job);
        self.start(job, async move {
            let done = match (&table, &wanted.plan) {
                (Some(table), Some(plan)) => import::csv(&session, table, path, plan, known).await,
                _ => import::sql(&session, path, known).await,
            };
            session.close().await;
            answer(done?)
        })
    }

    async fn look_csv(&self, wanted: &LookCsv) -> Result<Value> {
        answer(import::look(self.file(&wanted.file)?, wanted.separator).await?)
    }

    fn drafts(&self, drafts: Drafts) -> Result<Value> {
        match drafts.texts {
            Some(texts) => answer(self.store.save_drafts(&drafts.id, texts)?),
            None => answer(self.store.drafts(&drafts.id)?),
        }
    }
}

fn width(length: Option<u64>) -> usize {
    length
        .and_then(|length| usize::try_from(length).ok())
        .unwrap_or(0)
}

/// The rows from number `from` on, each with the block it is in.
fn locate(blocks: &[Rows], from: usize) -> impl Iterator<Item = (&Rows, usize)> {
    let mut before = 0;
    blocks.iter().flat_map(move |rows| {
        let skip = from.saturating_sub(before).min(rows.len());
        before += rows.len();
        (skip..rows.len()).map(move |row| (rows, row))
    })
}

fn extent(browser: &Browser) -> Value {
    json!({
        "first": browser.first(),
        "count": browser.len(),
        "start": browser.has_start,
        "end": browser.has_end,
    })
}
