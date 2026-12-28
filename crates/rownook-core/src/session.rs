//! One connection to a server or a file, whatever speaks at the other end.

use crate::sqlite::Sqlite;
use crate::value::{Column, Rows};
use crate::wire::mysql::MySql;
use crate::wire::postgres::Postgres;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Engine {
    #[serde(rename = "mysql")]
    MySql,
    #[serde(rename = "mariadb")]
    MariaDb,
    Postgres,
    Sqlite,
}

impl Engine {
    /// `MySQL` or `MariaDB`.
    pub fn is_mysql(self) -> bool {
        matches!(self, Self::MySql | Self::MariaDb)
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::MySql => "MySQL",
            Self::MariaDb => "MariaDB",
            Self::Postgres => "PostgreSQL",
            Self::Sqlite => "SQLite",
        }
    }
}

/// How the bytes travel between this machine and the server.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "state", content = "version", rename_all = "kebab-case")]
pub enum Protection {
    /// TLS, and the certificate belongs to the server.
    Verified(String),
    /// TLS, and the certificate is the one that was trusted by hand.
    Pinned(String),
    /// TLS with a certificate that nobody vouches for.
    Unverified(String),
    /// Not encrypted, and it does not leave this machine.
    Local,
    None,
}

#[derive(Clone, Debug, Serialize)]
pub struct Server {
    pub engine: Engine,
    pub version: String,
    pub protection: Protection,
    /// It is reached through SSH.
    pub tunnel: bool,
    /// It is on this machine.
    pub local: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Serialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum Problem {
    /// The server refused the statement.
    #[error("{message}")]
    Server { code: String, message: String },
    #[error("Stopped")]
    Stopped,
    /// The connection is gone. What the statement did is not known.
    #[error("Connection lost: {message}")]
    Lost { message: String },
    #[error("{message}")]
    Unreachable { message: String },
    /// Nobody vouches for the certificate of the server.
    #[error("The certificate of {name} is not trusted: {reason}")]
    Certificate {
        fingerprint: String,
        name: String,
        reason: String,
    },
    #[error("The server does not offer encryption")]
    NoEncryption,
    /// Both sides want to encrypt and found no way that both know.
    #[error("The encryption failed: {message}")]
    Encryption { message: String },
    /// The server says something that does not follow the protocol.
    #[error("The server sent something unexpected: {message}")]
    Garbled { message: String },
    /// The request itself makes no sense or is not allowed.
    #[error("{message}")]
    Refused { message: String },
}

impl Problem {
    #[expect(clippy::needless_pass_by_value, reason = "it is handed to map_err")]
    pub fn lost(message: impl ToString) -> Self {
        Self::Lost {
            message: message.to_string(),
        }
    }

    #[expect(clippy::needless_pass_by_value, reason = "it is handed to map_err")]
    pub fn garbled(message: impl ToString) -> Self {
        Self::Garbled {
            message: message.to_string(),
        }
    }

    #[expect(clippy::needless_pass_by_value, reason = "it is handed to map_err")]
    pub fn refused(message: impl ToString) -> Self {
        Self::Refused {
            message: message.to_string(),
        }
    }

    #[expect(clippy::needless_pass_by_value, reason = "it is handed to map_err")]
    pub fn unreachable(message: impl ToString) -> Self {
        Self::Unreachable {
            message: message.to_string(),
        }
    }

    /// What may be kept of a problem when the statement had a secret in it: a server repeats the text near the mistake.
    pub fn without_words(&self) -> String {
        match self {
            Self::Server { code, .. } => format!("Error {code}"),
            _ => "Not done".to_owned(),
        }
    }

    pub fn is_connection_gone(&self) -> bool {
        matches!(self, Self::Lost { .. } | Self::Garbled { .. })
    }
}

pub type Result<T, E = Problem> = std::result::Result<T, E>;

/// What a statement did.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Outcome {
    /// The rows it changed, or `None` for a statement that returns rows.
    pub affected: Option<u64>,
    pub last_id: Option<u64>,
    pub warnings: u16,
    pub note: String,
    /// There are more rows than the limit let through.
    pub cut: bool,
}

#[derive(Debug)]
pub enum Event {
    Columns(Vec<Column>),
    Rows(Rows),
    Done(Outcome),
}

/// How much of a result is wanted.
#[derive(Clone, Copy, Debug)]
pub struct Limit {
    pub rows: usize,
    pub bytes: usize,
    /// Stopping a statement that also changes something would undo it. Such a statement is read to its end.
    pub may_stop: bool,
}

impl Limit {
    pub const EVERYTHING: Self = Self {
        rows: usize::MAX,
        bytes: usize::MAX,
        may_stop: false,
    };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Transaction {
    None,
    Open,
}

/// A result that is held in memory.
#[derive(Clone, Debug, Default)]
pub struct ResultSet {
    pub columns: Vec<Column>,
    pub rows: Vec<Rows>,
    pub outcome: Outcome,
}

impl ResultSet {
    pub fn len(&self) -> usize {
        self.rows.iter().map(Rows::len).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Every row as text, for the answers of the server to questions of our own.
    pub fn texts(&self) -> Vec<Vec<Option<String>>> {
        self.rows
            .iter()
            .flat_map(|rows| {
                (0..rows.len()).map(|row| {
                    (0..rows.width())
                        .map(|column| {
                            rows.cell(row, column)
                                .map(|cell| String::from_utf8_lossy(cell).into_owned())
                        })
                        .collect()
                })
            })
            .collect()
    }
}

/// Reads to the end of an answer of which only the effect of the last statement matters.
pub(crate) async fn last_outcome(mut events: mpsc::Receiver<Event>) -> Outcome {
    let mut last = Outcome::default();
    while let Some(event) = events.recv().await {
        if let Event::Done(outcome) = event {
            last = outcome;
        }
    }
    last
}

/// Events that fit between the connection and whoever reads them. A slow reader slows the server down.
const WAITING_EVENTS: usize = 4;

/// One connection. Statements that arrive while another one runs wait for it.
#[derive(Debug)]
pub enum Session {
    MySql(Box<MySql>),
    Postgres(Box<Postgres>),
    Sqlite(Sqlite),
}

impl Session {
    pub fn server(&self) -> &Server {
        match self {
            Self::MySql(session) => session.server(),
            Self::Postgres(session) => session.server(),
            Self::Sqlite(session) => session.server(),
        }
    }

    pub fn transaction(&self) -> Transaction {
        match self {
            Self::MySql(session) => session.transaction(),
            Self::Postgres(session) => session.transaction(),
            Self::Sqlite(session) => session.transaction(),
        }
    }

    pub fn is_alive(&self) -> bool {
        match self {
            Self::MySql(session) => session.is_alive(),
            Self::Postgres(session) => session.is_alive(),
            Self::Sqlite(_) => true,
        }
    }

    /// A backslash in a string is an ordinary character.
    pub fn has_plain_backslash(&self) -> bool {
        match self {
            Self::MySql(session) => session.has_plain_backslash(),
            Self::Postgres(session) => session.has_plain_backslash(),
            Self::Sqlite(_) => true,
        }
    }

    /// Sends one statement and hands over what comes back, in order.
    pub async fn run(
        &self,
        statement: &[u8],
        limit: Limit,
        events: mpsc::Sender<Event>,
    ) -> Result<()> {
        match self {
            Self::MySql(session) => session.run(statement, limit, events).await,
            Self::Postgres(session) => session.run(statement, limit, events, None).await,
            Self::Sqlite(session) => session.run(statement, limit, events).await,
        }
    }

    /// Stops what runs now, on the server too. Returns when it ended.
    pub async fn stop(&self) {
        match self {
            Self::MySql(session) => session.stop().await,
            Self::Postgres(session) => session.stop().await,
            Self::Sqlite(session) => session.stop().await,
        }
    }

    pub async fn close(&self) {
        match self {
            Self::MySql(session) => session.close().await,
            Self::Postgres(session) => session.close().await,
            // The file closes when the last one who holds the session lets go.
            Self::Sqlite(session) => session.stop().await,
        }
    }

    /// Runs a statement and returns its results.
    pub async fn results(&self, statement: &str, limit: Limit) -> Result<Vec<ResultSet>> {
        let (sender, mut events) = mpsc::channel(WAITING_EVENTS);
        let collect = async {
            let mut results = Vec::new();
            let mut open = ResultSet::default();
            while let Some(event) = events.recv().await {
                match event {
                    Event::Columns(columns) => open.columns = columns,
                    Event::Rows(rows) => open.rows.push(rows),
                    Event::Done(outcome) => {
                        open.outcome = outcome;
                        results.push(std::mem::take(&mut open));
                    }
                }
            }
            results
        };
        let (ran, results) = tokio::join!(self.run(statement.as_bytes(), limit, sender), collect);
        ran.map(|()| results)
    }

    /// The first result of a statement, as text.
    pub async fn texts(&self, statement: &str) -> Result<Vec<Vec<Option<String>>>> {
        let results = self.results(statement, Limit::EVERYTHING).await?;
        Ok(results.first().map_or_default(ResultSet::texts))
    }

    /// Runs a statement of which only the effect matters.
    pub async fn execute(&self, statement: &str) -> Result<Outcome> {
        let results = self.results(statement, Limit::EVERYTHING).await?;
        Ok(results
            .into_iter()
            .last()
            .map_or_default(|result| result.outcome))
    }
}
