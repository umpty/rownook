//! The one door for a window: a name of a command, what it needs, and what it answers. There is nothing else to reach.

mod dumps;
mod files;
mod queries;
mod tables;

use crate::browse::{Browser, View};
use crate::job::Job;
use crate::session::{Problem, Result, Session};
use crate::store::{Connection, Favourite, Road, Store};
use crate::value::{Column, Rows};
use crate::workspace::{Workspace, hold};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;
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

type Workspaces = Arc<Mutex<HashMap<u32, Arc<Workspace>>>>;
/// The passphrases of keys and the passwords, by the question of `ssh`. Every tab has a connection of its own, and nobody wants to type the
/// same one for each. They are only in memory, and only while something is open through SSH.
#[derive(Default)]
struct Phrases {
    /// Not proven yet: the connection is still being opened.
    typed: HashMap<String, String>,
    known: HashMap<String, String>,
}

type Waiting = HashMap<u32, oneshot::Sender<Option<String>>>;

/// Everything the program holds. One for the whole program.
pub struct Core {
    store: Store,
    secrets: Box<dyn Secrets>,
    /// The environment for `ssh`, so that its questions come here.
    asker: Vec<(String, String)>,
    next: AtomicU32,
    workspaces: Workspaces,
    /// Where the copies of files are while they are open.
    copies: PathBuf,
    sheets: Mutex<HashMap<u32, Arc<Sheet>>>,
    queries: Mutex<HashMap<u32, Arc<Query>>>,
    questions: Mutex<Waiting>,
    phrases: Mutex<Phrases>,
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
struct Drafts {
    id: String,
    texts: Option<Vec<String>>,
}

#[derive(Deserialize)]
struct Favourites {
    favourites: Vec<Favourite>,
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

/// What a window has to know about a workspace that was opened.
async fn welcome(workspaces: &Workspaces, id: u32, workspace: Arc<Workspace>) -> Result<Value> {
    let session = workspace.borrow().await?;
    let schemas = session.schemas().await?;
    let current = session.current_schema().await?;
    let zone = session.time_zone().await?;
    let server = session.server().clone();
    drop(session);
    let connection = workspace.connection.clone();
    let remarks = workspace.dump().map(|dump| dump.remarks());
    hold(workspaces).insert(id, workspace);
    Ok(json!({
        "workspace": id,
        "connection": connection,
        "server": server,
        "schemas": schemas,
        "schema": current,
        "zone": zone,
        "remarks": remarks,
    }))
}

impl Core {
    pub fn new(
        store: Store,
        secrets: Box<dyn Secrets>,
        asker: Vec<(String, String)>,
    ) -> (Arc<Self>, mpsc::UnboundedReceiver<Notice>) {
        let (notices, receiver) = mpsc::unbounded_channel();
        let copies = store.directory().join("copies");
        crate::dump::remove_leftovers(&copies);
        let core = Self {
            store,
            copies,
            secrets,
            asker,
            next: AtomicU32::new(1),
            workspaces: Workspaces::default(),
            sheets: Mutex::default(),
            queries: Mutex::default(),
            questions: Mutex::default(),
            phrases: Mutex::default(),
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
        // Codes that are used once are asked for in other words.
        let is_phrase = secret
            && (text.starts_with("Enter passphrase for ")
                || text.trim_end().ends_with("'s password:"));
        if is_phrase && let Some(known) = hold(&self.phrases).known.get(&text) {
            return Some(known.clone());
        }
        let id = self.number();
        let (sender, receiver) = oneshot::channel();
        hold(&self.questions).insert(id, sender);
        let question = text.clone();
        let _ = self.notices.send(Notice::Question { id, text, secret });
        let answer = receiver.await.ok().flatten()?;
        if is_phrase {
            hold(&self.phrases).typed.insert(question, answer.clone());
        }
        Some(answer)
    }

    /// Keeps the passphrases that opened a connection, and forgets those that did not.
    fn settle(&self, is_open: bool) {
        let mut phrases = hold(&self.phrases);
        let typed = std::mem::take(&mut phrases.typed);
        if is_open {
            phrases.known.extend(typed);
        }
    }

    /// Does what `name` says.
    pub async fn call(&self, name: &str, arguments: Value) -> Result<Value> {
        match name {
            "connections" => answer(self.store.connections()?),
            "save-connection" => self.save_connection(parse(arguments)?),
            "delete-connection" => self.delete_connection(&parse(arguments)?),
            "connect" => self.connect(parse(arguments)?).await,
            "disconnect" => self.disconnect(&parse(arguments)?).await,
            "open-dump" => self.open_dump(&parse(arguments)?),
            "dump-changes" => self.changes(&parse(arguments)?).await,
            "dump-unsaved" => self.is_unsaved(&parse(arguments)?),
            "save-dump" => self.save_dump(&parse(arguments)?),
            "drop-table" => self.drop_table(parse(arguments)?).await,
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
            "history-cleaning" => answer(self.store.cleaning()?),
            "undo-history-cleaning" => answer(self.store.undo_cleaning()?),
            "remove-history-copy" => answer(self.store.remove_copy()?),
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
        self.settle(opened.is_ok());
        let workspace = match opened {
            Err(Problem::Server { code, message })
                if was_empty && (code.starts_with("1045") || code == "28P01") =>
            {
                return Ok(json!({ "needs": "password", "trouble": message }));
            }
            opened => Arc::new(opened?),
        };
        welcome(&self.workspaces, self.number(), workspace).await
    }

    async fn disconnect(&self, at: &InWorkspace) -> Result<Value> {
        let workspace = hold(&self.workspaces)
            .remove(&at.workspace)
            .ok_or_else(gone)?;
        hold(&self.sheets).retain(|_, sheet| match &**sheet {
            Sheet::Table { workspace: of, .. } => !Arc::ptr_eq(of, &workspace),
            Sheet::Result { .. } => true,
        });
        hold(&self.queries).retain(|_, query| !Arc::ptr_eq(&query.workspace, &workspace));
        workspace.close().await;
        let is_ssh = |one: &Arc<Workspace>| one.connection.road == Road::Ssh;
        if !hold(&self.workspaces).values().any(is_ssh) {
            hold(&self.phrases).known.clear();
        }
        Ok(Value::Null)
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

    fn drafts(&self, drafts: Drafts) -> Result<Value> {
        match drafts.texts {
            Some(texts) => answer(self.store.save_drafts(&drafts.id, texts)?),
            None => answer(self.store.drafts(&drafts.id)?),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Nothing;

    impl Secrets for Nothing {
        fn get(&self, _: &str) -> Result<Option<String>, String> {
            Ok(None)
        }

        fn set(&self, _: &str, _: &str) -> Result<(), String> {
            Ok(())
        }

        fn delete(&self, _: &str) -> Result<(), String> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn a_passphrase_is_asked_for_until_it_opened_a_connection() {
        let directory = tempfile::tempdir().expect("a directory for tests");
        let store = Store::open(directory.path().to_owned()).expect("a store");
        let (core, mut notices) = Core::new(store, Box::new(Nothing), Vec::new());
        let key = "Enter passphrase for key 'a': ";
        let mut asked = async |text: &str, reply: &str| {
            let question = core.ask(text.to_owned(), true);
            let person = async {
                let Some(Notice::Question { id, .. }) = notices.recv().await else {
                    return;
                };
                let answer = json!({ "id": id, "answer": reply });
                core.call("answer", answer).await.expect("an answer");
            };
            tokio::join!(question, person).0
        };
        assert_eq!(asked(key, "wrong").await.as_deref(), Some("wrong"));
        core.settle(false);
        assert_eq!(asked(key, "right").await.as_deref(), Some("right"));
        assert_eq!(
            asked("Verification code: ", "1").await.as_deref(),
            Some("1")
        );
        core.settle(true);
        assert_eq!(
            asked("Verification code: ", "2").await.as_deref(),
            Some("2")
        );
        // Nobody is asked any more.
        assert_eq!(
            core.ask(key.to_owned(), true).await.as_deref(),
            Some("right")
        );
        let other = "me@host's password: ";
        assert_eq!(asked(other, "b").await.as_deref(), Some("b"));
    }
}
