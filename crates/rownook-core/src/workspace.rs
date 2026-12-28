//! Everything that is open on one saved connection.

use crate::dump::Dump;
use crate::session::{Engine, Limit, Problem, Result, Session, Transaction};
use crate::sql::quote::Dialect;
use crate::sqlite::Sqlite;
use crate::store::{Connection, Road};
use crate::tunnel::Tunnel;
use crate::wire::mysql::MySql;
use crate::wire::postgres::Postgres;
use crate::wire::target::{Endpoint, Login};
use crate::wire::tls::Encryption;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

const TIMEOUT: Duration = Duration::from_secs(15);
/// A connection that was quiet for this long may be gone without a word, after a sleep for example.
const QUIET: Duration = Duration::from_secs(20);
const PING_TIMEOUT: Duration = Duration::from_secs(4);
const MOST_IDLE: usize = 3;

pub(crate) fn hold<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What a session is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Purpose {
    /// Looking through tables and changing rows, with settings of our own.
    Tables,
    /// What somebody writes, with the settings of the server.
    Queries,
}

#[derive(Debug)]
struct Idle {
    session: Arc<Session>,
    since: Instant,
}

#[derive(Debug)]
enum Target {
    MySql(Box<Login>),
    Postgres(Box<Login>),
    Sqlite(PathBuf),
    Dump(Arc<Dump>),
}

/// The server of one connection, and the sessions with it that wait for work.
#[derive(Debug)]
pub struct Workspace {
    pub connection: Connection,
    target: Target,
    idle: Mutex<Vec<Idle>>,
}

fn endpoint(connection: &Connection, asker: Vec<(String, String)>) -> Endpoint {
    let some = |text: &str| (!text.is_empty()).then(|| text.to_owned());
    match connection.road {
        Road::Socket => Endpoint::Socket(PathBuf::from(&connection.socket)),
        road => Endpoint::Host {
            host: connection.host.trim().to_owned(),
            port: connection.port,
            tunnel: (road == Road::Ssh).then(|| Tunnel {
                host: connection.ssh_host.trim().to_owned(),
                user: some(connection.ssh_user.trim()),
                port: connection.ssh_port,
                key: some(&connection.ssh_key).map(PathBuf::from),
                config: std::env::var_os("ROWNOOK_SSH_CONFIG").map(PathBuf::from),
                asker,
            }),
        },
    }
}

impl Workspace {
    /// Signs in once, so that a mistake shows at the start.
    pub async fn open(
        connection: Connection,
        password: String,
        asker: Vec<(String, String)>,
    ) -> Result<Self> {
        if connection.engine == Engine::Sqlite {
            let target = Target::Sqlite(PathBuf::from(&connection.file));
            return Self::start(connection, target).await;
        }
        let endpoint = endpoint(&connection, asker);
        let authorities =
            if connection.authority.is_empty() {
                None
            } else {
                let read = tokio::fs::read(&connection.authority).await;
                Some(read.map_err(|error| {
                    Problem::refused(format!("{}: {error}", connection.authority))
                })?)
            };
        let login = Login {
            encryption: Encryption {
                mode: connection.mode(&endpoint),
                authorities,
                pinned: connection.pinned.clone(),
            },
            endpoint,
            port: connection.port,
            user: connection.user.clone(),
            password,
            database: (!connection.database.is_empty()).then(|| connection.database.clone()),
            timeout: TIMEOUT,
        };
        let target = if connection.engine == Engine::Postgres {
            Target::Postgres(Box::new(login))
        } else {
            Target::MySql(Box::new(login))
        };
        Self::start(connection, target).await
    }

    /// Works with a dump that was read before.
    pub async fn open_dump(connection: Connection, dump: Arc<Dump>) -> Result<Self> {
        Self::start(connection, Target::Dump(dump)).await
    }

    /// How statements are read before a session is there.
    pub fn dialect(&self) -> Dialect {
        match self.target {
            Target::Dump(_) => Dialect::new(Engine::Sqlite, true),
            _ => Dialect::new(self.connection.engine, false),
        }
    }

    pub fn dump(&self) -> Option<&Arc<Dump>> {
        match &self.target {
            Target::Dump(dump) => Some(dump),
            _ => None,
        }
    }

    async fn start(connection: Connection, target: Target) -> Result<Self> {
        let workspace = Self {
            connection,
            target,
            idle: Mutex::new(Vec::new()),
        };
        let first = workspace.session(Purpose::Tables, None).await?;
        workspace.give_back(first);
        Ok(workspace)
    }

    /// Opens a session. `schema` is the one that names without one belong to.
    pub async fn session(&self, purpose: Purpose, schema: Option<&str>) -> Result<Arc<Session>> {
        let mut login = match &self.target {
            Target::Sqlite(path) => {
                let session = Sqlite::open(path.clone(), self.connection.read_only).await?;
                return Ok(Arc::new(Session::Sqlite(session)));
            }
            Target::Dump(dump) => {
                let schema = schema.map(str::to_owned);
                let session = Sqlite::open_copy(Arc::clone(dump), schema).await?;
                return Ok(Arc::new(Session::Sqlite(session)));
            }
            Target::Postgres(login) => return self.postgres(login, purpose, schema).await,
            Target::MySql(login) => Login::clone(login),
        };
        if let Some(schema) = schema {
            login.database = Some(schema.to_owned());
        }
        let session = Session::MySql(Box::new(MySql::open(login).await?));
        let mut settings = Vec::new();
        if purpose == Purpose::Tables {
            // Without the strict mode a value that does not fit would be cut to size and stored.
            settings.push("sql_mode = CONCAT(@@sql_mode, ',STRICT_ALL_TABLES')".to_owned());
            // A second guard on the server: it refuses a change that does not go by a key.
            settings.push("sql_safe_updates = 1".to_owned());
            settings.push("lock_wait_timeout = 10".to_owned());
        }
        if !self.connection.time_zone.is_empty() {
            let zone = session.dialect().text(&self.connection.time_zone)?;
            settings.push(format!("time_zone = {zone}"));
        }
        if !settings.is_empty() {
            session
                .execute(&format!("SET SESSION {}", settings.join(", SESSION ")))
                .await?;
        }
        if purpose == Purpose::Tables {
            // Not every storage engine knows it.
            let _ = session
                .execute("SET SESSION innodb_lock_wait_timeout = 5")
                .await;
        }
        if self.connection.read_only {
            session.execute("SET SESSION TRANSACTION READ ONLY").await?;
        }
        Ok(Arc::new(session))
    }

    async fn postgres(
        &self,
        login: &Login,
        purpose: Purpose,
        schema: Option<&str>,
    ) -> Result<Arc<Session>> {
        let session = Session::Postgres(Box::new(Postgres::open(login.clone()).await?));
        let dialect = session.dialect();
        let mut settings = Vec::new();
        if purpose == Purpose::Tables {
            // Only this form of a date can be read back without a doubt.
            settings.push("DateStyle = ISO".to_owned());
            settings.push("IntervalStyle = postgres".to_owned());
            settings.push("lock_timeout = '5s'".to_owned());
        }
        if !self.connection.time_zone.is_empty() {
            let zone = dialect.text(&self.connection.time_zone)?;
            settings.push(format!("TimeZone = {zone}"));
        }
        if let Some(schema) = schema
            && session.current_schema().await?.as_deref() != Some(schema)
        {
            // What extensions add is in public most of the time.
            let schema = dialect.name(schema);
            settings.push(format!("search_path = {schema}, public"));
        }
        if self.connection.read_only {
            settings.push("default_transaction_read_only = on".to_owned());
        }
        for setting in settings {
            session.execute(&format!("SET {setting}")).await?;
        }
        Ok(Arc::new(session))
    }

    /// A session for tables that is certainly alive: one that waits, or a new one.
    pub async fn borrow(self: &Arc<Self>) -> Result<Borrowed> {
        loop {
            let Some(idle) = hold(&self.idle).pop() else {
                break;
            };
            if is_answering(&idle.session, idle.since).await {
                return Ok(Borrowed {
                    session: idle.session,
                    workspace: Arc::clone(self),
                });
            }
        }
        Ok(Borrowed {
            session: self.session(Purpose::Tables, None).await?,
            workspace: Arc::clone(self),
        })
    }

    fn give_back(&self, session: Arc<Session>) {
        let mut idle = hold(&self.idle);
        if session.is_alive()
            && session.transaction() == Transaction::None
            && idle.len() < MOST_IDLE
        {
            idle.push(Idle {
                session,
                since: Instant::now(),
            });
        }
    }

    pub async fn close(&self) {
        let idle = std::mem::take(&mut *hold(&self.idle));
        for idle in idle {
            idle.session.close().await;
        }
    }
}

/// Whether a session that was quiet since `since` still answers.
pub(crate) async fn is_answering(session: &Session, since: Instant) -> bool {
    if !session.is_alive() {
        return false;
    }
    if since.elapsed() < QUIET {
        return true;
    }
    let ping = session.results("SELECT 1", Limit::EVERYTHING);
    matches!(tokio::time::timeout(PING_TIMEOUT, ping).await, Ok(Ok(_)))
}

/// A session that goes back when this is dropped.
#[derive(Debug)]
pub struct Borrowed {
    session: Arc<Session>,
    workspace: Arc<Workspace>,
}

impl Borrowed {
    pub fn share(&self) -> Arc<Session> {
        Arc::clone(&self.session)
    }
}

impl std::ops::Deref for Borrowed {
    type Target = Session;

    fn deref(&self) -> &Session {
        &self.session
    }
}

impl Drop for Borrowed {
    fn drop(&mut self) {
        self.workspace.give_back(Arc::clone(&self.session));
    }
}
