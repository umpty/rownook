//! Files of `SQLite`, on a thread of their own because the library waits for the disk.

use crate::dump::{Dump, connect};
use crate::session::{
    Engine, Event, Limit, Outcome, Problem, Protection, Result, Server, Transaction,
};
use crate::value::{Column, Kind, Rows, Tag};
use crate::workspace::hold;
use rusqlite::types::ValueRef;
use rusqlite::{Connection, ErrorCode, InterruptHandle, OpenFlags};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};

const PART_OF_ROWS: usize = 1000;
const PART_OF_BYTES: usize = 1 << 20;
const PATIENCE: Duration = Duration::from_secs(5);

struct Job {
    statement: String,
    limit: Limit,
    events: mpsc::Sender<Event>,
    done: oneshot::Sender<Result<()>>,
}

#[derive(Default)]
struct State {
    /// The number of the statement that runs now, or zero.
    running: Mutex<u64>,
    in_transaction: AtomicBool,
}

/// A session with a file.
pub struct Sqlite {
    server: Server,
    jobs: std::sync::mpsc::Sender<Job>,
    interrupt: InterruptHandle,
    state: Arc<State>,
    copy: Option<Arc<Dump>>,
}

impl std::fmt::Debug for Sqlite {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Sqlite")
            .field("server", &self.server)
            .finish_non_exhaustive()
    }
}

/// The kind that follows from a declared type, by the rules of `SQLite`.
pub(crate) fn kind(declared: &str) -> Kind {
    let declared = declared.to_ascii_uppercase();
    let has = |words: &[&str]| words.iter().any(|word| declared.contains(word));
    if has(&["INT"]) {
        Kind::Integer
    } else if has(&["CHAR", "CLOB", "TEXT"]) {
        Kind::Text
    } else if has(&["BLOB"]) {
        Kind::Binary
    } else if has(&["REAL", "FLOA", "DOUB"]) {
        Kind::Double
    } else {
        Kind::Other
    }
}

/// The shortest digits that name exactly this number, in a form that is read as a real again.
pub(crate) fn real(number: f64) -> String {
    if number.is_infinite() {
        return if number > 0.0 { "Inf" } else { "-Inf" }.to_owned();
    }
    let size = number.abs();
    if size != 0.0 && !(1e-5..1e15).contains(&size) {
        return format!("{number:e}");
    }
    let text = number.to_string();
    if text.contains('.') {
        text
    } else {
        format!("{text}.0")
    }
}

pub(crate) fn explain(error: &rusqlite::Error) -> Problem {
    match error {
        rusqlite::Error::SqliteFailure(code, _) if code.code == ErrorCode::OperationInterrupted => {
            Problem::Stopped
        }
        rusqlite::Error::SqliteFailure(code, message) => Problem::Server {
            code: code.extended_code.to_string(),
            message: message.clone().unwrap_or_else(|| error.to_string()),
        },
        rusqlite::Error::SqlInputError {
            error: code, msg, ..
        } => Problem::Server {
            code: code.extended_code.to_string(),
            message: msg.clone(),
        },
        other => Problem::refused(other),
    }
}

fn open(path: &Path, read_only: bool) -> Result<Connection> {
    let access = if read_only {
        OpenFlags::SQLITE_OPEN_READ_ONLY
    } else {
        OpenFlags::SQLITE_OPEN_READ_WRITE
    };
    // Without the right to create, a wrong name is an error and not a new and empty file.
    let connection = Connection::open_with_flags(path, access | OpenFlags::SQLITE_OPEN_NO_MUTEX)
        .map_err(|error| Problem::unreachable(format!("{}: {error}", path.display())))?;
    let prepare = || {
        connection.busy_timeout(PATIENCE)?;
        connection.pragma_update(None, "foreign_keys", true)?;
        // The first read tells whether it is a database at all.
        connection.query_row("SELECT COUNT(*) FROM sqlite_schema", [], |_| Ok(()))
    };
    prepare().map_err(|error| Problem::unreachable(format!("{}: {error}", path.display())))?;
    Ok(connection)
}

fn send(events: &mpsc::Sender<Event>, event: Event) -> Result<()> {
    // Nobody waits for the rest, so it is not read.
    events.blocking_send(event).map_err(|_| Problem::Stopped)
}

fn answer(connection: &Connection, copy: Option<&Dump>, job: &Job) -> Result<()> {
    let mut statement = connection
        .prepare(&job.statement)
        .map_err(|error| explain(&error))?;
    let is_read = statement.readonly();
    let before = connection.total_changes();
    let columns: Vec<Column> = statement
        .columns()
        .map(|column| {
            let declared = column.decl_type().unwrap_or_default();
            let (kind, type_name) = copy
                .and_then(|copy| copy.kind(declared))
                .unwrap_or_else(|| (kind(declared), declared.to_owned()));
            Column::new(column.name(), kind, type_name)
        })
        .collect();
    let width = columns.len();
    let kinds: Vec<Kind> = columns.iter().map(|column| column.kind).collect();
    let mut outcome = Outcome::default();
    if width > 0 {
        send(&job.events, Event::Columns(columns))?;
    }
    let mut found = statement.query([]).map_err(|error| explain(&error))?;
    let mut rows = Rows::new(width);
    let (mut seen, mut bytes) = (0, 0);
    while let Some(row) = found.next().map_err(|error| explain(&error))? {
        if seen >= job.limit.rows || bytes >= job.limit.bytes {
            outcome.cut = true;
            break;
        }
        for (place, kind) in kinds.iter().enumerate() {
            match row.get_ref(place).map_err(|error| explain(&error))? {
                ValueRef::Null => rows.push_tagged(Tag::Null, &[]),
                // PostgreSQL has these words, and SQLite only numbers for them.
                ValueRef::Integer(number @ (0 | 1)) if *kind == Kind::Boolean => {
                    rows.push_tagged(Tag::Plain, if number == 1 { b"true" } else { b"false" });
                }
                ValueRef::Integer(number) => {
                    rows.push_tagged(Tag::Integer, number.to_string().as_bytes());
                }
                ValueRef::Real(number) => rows.push_tagged(Tag::Real, real(number).as_bytes()),
                ValueRef::Text(text) => rows.push_tagged(Tag::Text, text),
                ValueRef::Blob(blob) => rows.push_tagged(Tag::Blob, blob),
            }
        }
        rows.end_row();
        seen += 1;
        if rows.len() >= PART_OF_ROWS || rows.size() >= PART_OF_BYTES {
            bytes += rows.size();
            send(
                &job.events,
                Event::Rows(std::mem::replace(&mut rows, Rows::new(width))),
            )?;
        }
    }
    drop(found);
    if !rows.is_empty() {
        send(&job.events, Event::Rows(rows))?;
    }
    if !is_read {
        outcome.affected = Some(connection.total_changes() - before);
        // Changes that follow from others are counted in the total, and not in what was asked for.
        if outcome.affected != Some(0) {
            outcome.affected = Some(connection.changes());
        }
        outcome.last_id = u64::try_from(connection.last_insert_rowid())
            .ok()
            .filter(|id| *id != 0);
    }
    send(&job.events, Event::Done(outcome))
}

impl Sqlite {
    pub async fn open(path: PathBuf, read_only: bool) -> Result<Self> {
        Self::start(None, move || open(&path, read_only)).await
    }

    /// A session with the copy of a dump. Names without a schema belong to `schema`.
    pub async fn open_copy(copy: Arc<Dump>, schema: Option<String>) -> Result<Self> {
        let known = Arc::clone(&copy);
        Self::start(Some(copy), move || connect(&known, schema.as_deref())).await
    }

    async fn start(
        copy: Option<Arc<Dump>>,
        open: impl FnOnce() -> Result<Connection> + Send + 'static,
    ) -> Result<Self> {
        let state = Arc::new(State::default());
        let known = Arc::clone(&state);
        let dump = copy.clone();
        let (jobs, waiting) = std::sync::mpsc::channel::<Job>();
        let (ready, opened) = oneshot::channel();
        std::thread::Builder::new()
            .name("sqlite".to_owned())
            .spawn(move || {
                let connection = match open() {
                    Ok(connection) => connection,
                    Err(problem) => {
                        let _ = ready.send(Err(problem));
                        return;
                    }
                };
                if ready.send(Ok(connection.get_interrupt_handle())).is_err() {
                    return;
                }
                for (number, job) in (1..).zip(waiting) {
                    *hold(&known.running) = number;
                    let before = connection.total_changes();
                    let result = answer(&connection, dump.as_deref(), &job);
                    if let Some(dump) = dump
                        .as_ref()
                        .filter(|_| connection.total_changes() > before)
                    {
                        dump.touch();
                    }
                    *hold(&known.running) = 0;
                    known
                        .in_transaction
                        .store(!connection.is_autocommit(), Ordering::SeqCst);
                    let Job { events, done, .. } = job;
                    drop(events);
                    let _ = done.send(result);
                }
            })
            .map_err(Problem::unreachable)?;
        let interrupt = opened.await.map_err(Problem::lost)??;
        Ok(Self {
            server: Server {
                engine: Engine::Sqlite,
                version: rusqlite::version().to_owned(),
                protection: Protection::Local,
                tunnel: false,
                local: true,
            },
            jobs,
            interrupt,
            state,
            copy,
        })
    }

    pub fn server(&self) -> &Server {
        &self.server
    }

    /// The dump behind this session, when there is one.
    pub(crate) fn copy(&self) -> Option<&Arc<Dump>> {
        self.copy.as_ref()
    }

    pub fn transaction(&self) -> Transaction {
        if self.state.in_transaction.load(Ordering::SeqCst) {
            Transaction::Open
        } else {
            Transaction::None
        }
    }

    pub async fn run(
        &self,
        statement: &[u8],
        limit: Limit,
        events: mpsc::Sender<Event>,
    ) -> Result<()> {
        let statement = String::from_utf8(statement.to_vec())
            .map_err(|_| Problem::refused("The statement is not UTF-8"))?;
        let (done, result) = oneshot::channel();
        let job = Job {
            statement,
            limit,
            events,
            done,
        };
        self.jobs
            .send(job)
            .map_err(|_| Problem::lost("the file was closed"))?;
        result
            .await
            .map_err(|_| Problem::lost("the file was closed"))?
    }

    pub async fn stop(&self) {
        let number = *hold(&self.state.running);
        while self.interrupt(number) {
            // An order that comes before the first step is forgotten, so it is given until it was heard.
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    /// Interrupts one statement and never the one after it. False when it is no longer there.
    fn interrupt(&self, number: u64) -> bool {
        let running = hold(&self.state.running);
        if number == 0 || *running != number {
            return false;
        }
        self.interrupt.interrupt();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_real_stays_a_real() {
        for (number, text) in [
            (1.0, "1.0"),
            (0.1, "0.1"),
            (-0.0, "-0.0"),
            (1e300, "1e300"),
            (1e-7, "1e-7"),
            (f64::INFINITY, "Inf"),
        ] {
            assert_eq!(real(number), text);
        }
    }

    #[test]
    fn follows_the_rules_for_types() {
        for (declared, expected) in [
            ("BIGINT", Kind::Integer),
            ("varchar(20)", Kind::Text),
            ("", Kind::Other),
            ("BLOB", Kind::Binary),
            ("double precision", Kind::Double),
            ("DECIMAL(10,2)", Kind::Other),
        ] {
            assert_eq!(kind(declared), expected, "{declared}");
        }
    }
}
