//! The protocol of `PostgreSQL`. Statements go in the simple form, whose answers are text as the server prints it.

use crate::session::{
    Engine, Event, Limit, Outcome, Problem, Protection, Result, Server, Transaction,
};
use crate::value::{Column, Kind, Rows, hex, unhex};
use crate::wire::flow::{Flow, PATIENCE_AFTER_STOP, Turns};
use crate::wire::printable;
use crate::wire::scram::Scram;
use crate::wire::target::{Endpoint, Login};
use crate::wire::tls::{self, Mode};
use md5::{Digest, Md5};
use std::collections::HashMap;
use std::ops::Range;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::sync::{Mutex, mpsc};

const PROTOCOL: u32 = 3 << 16;
const ASK_FOR_TLS: u32 = 80_877_103;
const CANCEL: u32 = 80_877_102;
const LARGEST_MESSAGE: usize = (1 << 30) + (1 << 20);
const PART_OF_ROWS: usize = 1000;
const PART_OF_BYTES: usize = 1 << 20;
const CANCELED: &str = "57014";
const OLDEST: u32 = 13;
const MOST_NOTES: usize = 20;

struct Line(Flow);

impl std::fmt::Debug for Line {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Line")
    }
}

impl Line {
    /// The next message by its letter and place in the buffer, when all of it has arrived.
    fn next_whole(&mut self) -> Result<Option<(u8, Range<usize>)>> {
        let flow = &mut self.0;
        let Some(&[letter, a, b, c, d]) = flow.buffer.get(flow.start..flow.start + 5) else {
            return Ok(None);
        };
        let length = usize::try_from(u32::from_be_bytes([a, b, c, d])).unwrap_or(usize::MAX);
        if !(4..=LARGEST_MESSAGE).contains(&length) {
            return Err(Problem::garbled("a message of an impossible length"));
        }
        let body = flow.start + 5;
        let end = flow.start + 1 + length;
        if flow.buffer.len() < end {
            return Ok(None);
        }
        flow.start = end;
        Ok(Some((letter, body..end)))
    }

    async fn message(&mut self) -> Result<(u8, Vec<u8>)> {
        loop {
            if let Some((letter, range)) = self.next_whole()? {
                return Ok((letter, self.0.buffer[range].to_vec()));
            }
            self.0.fill().await?;
        }
    }

    async fn send(&mut self, letter: u8, body: &[u8]) -> Result<()> {
        let length = u32::try_from(body.len() + 4)
            .map_err(|_| Problem::refused("The statement is too long"))?;
        let mut bytes = Vec::with_capacity(body.len() + 5);
        bytes.push(letter);
        bytes.extend_from_slice(&length.to_be_bytes());
        bytes.extend_from_slice(body);
        self.0.write(&bytes).await
    }
}

/// Takes a message apart. Every step can find that it ended too early.
struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, length: usize) -> Result<&'a [u8]> {
        let (taken, rest) = self
            .0
            .split_at_checked(length)
            .ok_or_else(|| Problem::garbled("a message that ends too early"))?;
        self.0 = rest;
        Ok(taken)
    }

    fn short(&mut self) -> Result<u16> {
        let bytes = self.take(2)?;
        Ok(u16::from_be_bytes([bytes[0], bytes[1]]))
    }

    fn long(&mut self) -> Result<u32> {
        let bytes = self.take(4)?;
        Ok(u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    fn text(&mut self) -> Result<String> {
        let end = self
            .0
            .iter()
            .position(|byte| *byte == 0)
            .ok_or_else(|| Problem::garbled("a text without an end"))?;
        let text = String::from_utf8_lossy(&self.0[..end]).into_owned();
        self.0 = &self.0[end + 1..];
        Ok(text)
    }

    fn cell(&mut self) -> Result<Option<&'a [u8]>> {
        match self.long()? {
            u32::MAX => Ok(None),
            length => self
                .take(usize::try_from(length).unwrap_or(usize::MAX))
                .map(Some),
        }
    }
}

/// The parts of an error or a notice by their letters.
fn parts(body: &[u8]) -> HashMap<u8, String> {
    let mut reader = Reader(body);
    let mut parts = HashMap::new();
    while let Some((letter, rest)) = reader.0.split_first() {
        reader.0 = rest;
        if *letter == 0 {
            break;
        }
        let Ok(text) = reader.text() else {
            break;
        };
        parts.insert(*letter, text);
    }
    parts
}

fn refusal(body: &[u8], statement: &[u8]) -> Problem {
    let mut parts = parts(body);
    let mut take = |letter: u8| parts.remove(&letter);
    let mut message = take(b'M').unwrap_or_else(|| "The server gave no reason".to_owned());
    let line = take(b'P').and_then(|place| {
        let letters: usize = place.parse().ok()?;
        let statement = std::str::from_utf8(statement).ok()?;
        let before = statement.chars().take(letters.saturating_sub(1));
        Some(before.filter(|letter| *letter == '\n').count() + 1)
    });
    if let Some(line) = line.filter(|_| statement.contains(&b'\n')) {
        message = format!("{message} (line {line})");
    }
    for more in [take(b'D'), take(b'H')].into_iter().flatten() {
        message = format!("{}. {more}", message.trim_end_matches('.'));
    }
    Problem::Server {
        code: take(b'C').unwrap_or_default(),
        message,
    }
}

/// What a type of the server is, by its name in the catalogue.
pub(crate) fn kind_of(name: &str) -> Kind {
    match name {
        "int2" | "int4" | "int8" | "oid" => Kind::Integer,
        "numeric" => Kind::Decimal,
        "float4" => Kind::Float,
        "float8" => Kind::Double,
        "bool" => Kind::Boolean,
        "text" | "varchar" | "bpchar" | "char" | "name" | "citext" => Kind::Text,
        "bytea" => Kind::Binary,
        "json" | "jsonb" => Kind::Json,
        "date" => Kind::Date,
        "time" | "timetz" => Kind::Time,
        "timestamp" => Kind::DateTime,
        "timestamptz" => Kind::Timestamp,
        _ => Kind::Other,
    }
}

/// The types that every server has under the same number.
fn known_type(number: u32) -> &'static str {
    match number {
        16 => "bool",
        17 => "bytea",
        18 => "char",
        19 => "name",
        20 => "int8",
        21 => "int2",
        23 => "int4",
        25 => "text",
        26 => "oid",
        114 => "json",
        142 => "xml",
        700 => "float4",
        701 => "float8",
        790 => "money",
        869 => "inet",
        1042 => "bpchar",
        1043 => "varchar",
        1082 => "date",
        1083 => "time",
        1114 => "timestamp",
        1184 => "timestamptz",
        1186 => "interval",
        1266 => "timetz",
        1560 => "bit",
        1562 => "varbit",
        1700 => "numeric",
        2950 => "uuid",
        3802 => "jsonb",
        1007 => "int4[]",
        1009 => "text[]",
        1016 => "int8[]",
        _ => "",
    }
}

fn columns(body: &[u8]) -> Result<Vec<Column>> {
    let mut reader = Reader(body);
    let count = reader.short()?;
    (0..count)
        .map(|_| {
            let name = reader.text()?;
            reader.take(6)?;
            let type_name = known_type(reader.long()?);
            reader.take(8)?;
            Ok(Column::new(name, kind_of(type_name), type_name))
        })
        .collect()
}

/// The bytes of a `bytea`, in either of the two ways a server can print one.
fn bytes_of(text: &[u8]) -> Option<Vec<u8>> {
    if let Some(digits) = text.strip_prefix(b"\\x") {
        return unhex(std::str::from_utf8(digits).ok()?);
    }
    let mut bytes = Vec::with_capacity(text.len());
    let mut rest = text;
    while let Some((byte, after)) = rest.split_first() {
        rest = after;
        if *byte != b'\\' {
            bytes.push(*byte);
        } else if let Some(after) = rest.strip_prefix(b"\\") {
            bytes.push(b'\\');
            rest = after;
        } else {
            let digits = std::str::from_utf8(rest.get(..3)?).ok()?;
            bytes.push(u8::from_str_radix(digits, 8).ok()?);
            rest = &rest[3..];
        }
    }
    Some(bytes)
}

fn push(rows: &mut Rows, kind: Kind, cell: Option<&[u8]>) -> Result<()> {
    match (kind, cell) {
        (Kind::Binary, Some(text)) => {
            let bytes = bytes_of(text).ok_or_else(|| Problem::garbled("bytes that are none"))?;
            rows.push(Some(&bytes));
        }
        (Kind::Boolean, Some(b"t")) => rows.push(Some(b"true")),
        (Kind::Boolean, Some(b"f")) => rows.push(Some(b"false")),
        (_, cell) => rows.push(cell),
    }
    Ok(())
}

/// The end of a statement, such as `INSERT 0 5`.
fn outcome(tag: &str) -> Outcome {
    let word = tag.split(' ').next().unwrap_or_default();
    let changes = ["INSERT", "UPDATE", "DELETE", "MERGE", "COPY"].contains(&word);
    let count = tag.rsplit(' ').next().and_then(|count| count.parse().ok());
    Outcome {
        affected: match word {
            "SELECT" | "FETCH" | "SHOW" | "VALUES" | "EXPLAIN" => None,
            _ if changes => count,
            _ => Some(0),
        },
        ..Outcome::default()
    }
}

/// What stays the same for as long as the connection lives.
struct Greeting {
    version: String,
    process: u32,
    /// Allows to stop a statement of this connection.
    word: Vec<u8>,
    protection: Protection,
    plain_backslash: bool,
}

/// A road to the server, encrypted when that is wanted.
async fn reach(login: &Login) -> Result<(Line, Protection)> {
    let mut endpoint = login.endpoint.clone();
    if let Endpoint::Socket(path) = &mut endpoint
        && path.is_dir()
    {
        path.push(format!(".s.PGSQL.{}", login.port));
    }
    let mut road = endpoint.open(login.timeout).await?;
    let plain = if endpoint.is_local() {
        Protection::Local
    } else {
        Protection::None
    };
    if login.encryption.mode == Mode::Off || matches!(endpoint, Endpoint::Socket(_)) {
        return Ok((Line(Flow::new(road)), plain));
    }
    let question = [8u32.to_be_bytes(), ASK_FOR_TLS.to_be_bytes()].concat();
    tokio::io::AsyncWriteExt::write_all(&mut road, &question)
        .await
        .map_err(Problem::lost)?;
    // Only this one byte. What came after it would not be encrypted, and is no part of the conversation.
    let answer = road.read_u8().await.map_err(Problem::lost)?;
    match answer {
        b'S' => {
            let (road, protection) =
                tls::encrypt(road, &login.endpoint.name(), &login.encryption).await?;
            Ok((Line(Flow::new(road)), protection))
        }
        b'N' if login.encryption.mode == Mode::Trusted => Err(Problem::NoEncryption),
        b'N' => Ok((Line(Flow::new(road)), plain)),
        _ => Err(Problem::garbled("no answer of PostgreSQL")),
    }
}

/// `md5` of the password and the user, and that once more with the salt.
fn digest(user: &str, password: &str, salt: &[u8]) -> String {
    let once = hex(&Md5::digest([password, user].concat())).to_lowercase();
    let twice = Md5::digest([once.as_bytes(), salt].concat());
    format!("md5{}", hex(&twice).to_lowercase())
}

async fn prove(line: &mut Line, login: &Login, protection: &Protection) -> Result<()> {
    const MOST_STEPS: usize = 10;
    let is_known = matches!(
        protection,
        Protection::Verified(_) | Protection::Pinned(_) | Protection::Local
    );
    let ended = |text: &str| [text.as_bytes(), &[0]].concat();
    let mut scram: Option<Scram> = None;
    let mut is_checked = false;
    for _ in 0..MOST_STEPS {
        let (letter, body) = line.message().await?;
        let mut reader = Reader(&body);
        match letter {
            b'E' => return Err(refusal(&body, b"")),
            b'N' => continue,
            b'v' => return Err(Problem::refused("The server is too old")),
            b'R' => {}
            _ => return Err(Problem::garbled("no answer to the password")),
        }
        match reader.long()? {
            0 if scram.is_some() && !is_checked => {
                return Err(Problem::garbled("a server that did not prove itself"));
            }
            0 => return Ok(()),
            3 if is_known => line.send(b'p', &ended(&login.password)).await?,
            3 => {
                return Err(Problem::refused(
                    "The server asks for the password in plain text, and nobody vouches for this server",
                ));
            }
            5 => {
                let proof = digest(&login.user, &login.password, reader.take(4)?);
                line.send(b'p', &ended(&proof)).await?;
            }
            10 => {
                let offered = String::from_utf8_lossy(reader.0);
                if !offered.split('\0').any(|name| name == "SCRAM-SHA-256") {
                    return Err(Problem::refused(format!(
                        "The server wants to be signed in to with {}, which is not supported",
                        printable(&offered)
                    )));
                }
                let started = Scram::new()?;
                let first = started.first();
                let mut answer = ended("SCRAM-SHA-256");
                let length = u32::try_from(first.len()).unwrap_or(0);
                answer.extend_from_slice(&length.to_be_bytes());
                answer.extend_from_slice(first.as_bytes());
                line.send(b'p', &answer).await?;
                scram = Some(started);
            }
            11 => {
                let mut started = scram
                    .take()
                    .ok_or_else(|| Problem::garbled("no answer to the password"))?;
                let challenge = String::from_utf8_lossy(reader.0).into_owned();
                let password = login.password.clone();
                let (started, answer) = tokio::task::spawn_blocking(move || {
                    let answer = started.second(&password, &challenge);
                    (started, answer)
                })
                .await
                .map_err(Problem::refused)?;
                line.send(b'p', answer?.as_bytes()).await?;
                scram = Some(started);
            }
            12 => {
                let end = String::from_utf8_lossy(reader.0);
                let started = scram
                    .as_ref()
                    .ok_or_else(|| Problem::garbled("no answer to the password"))?;
                started.check(&end)?;
                is_checked = true;
            }
            other => {
                return Err(Problem::refused(format!(
                    "The server wants to be signed in to in a way that is not supported ({other})"
                )));
            }
        }
    }
    Err(Problem::garbled("questions without an end"))
}

async fn sign_in(login: &Login) -> Result<(Line, Greeting)> {
    let (mut line, protection) = reach(login).await?;
    let database = login.database.as_deref().unwrap_or(&login.user);
    let mut hello = PROTOCOL.to_be_bytes().to_vec();
    for text in [
        "user",
        &login.user,
        "database",
        database,
        "application_name",
        "rownook",
        "client_encoding",
        "UTF8",
        // Every digit, also from servers that would round.
        "extra_float_digits",
        "3",
    ] {
        if text.contains('\0') {
            return Err(Problem::refused("A name cannot hold a zero byte"));
        }
        hello.extend_from_slice(text.as_bytes());
        hello.push(0);
    }
    hello.push(0);
    let length = u32::try_from(hello.len() + 4).unwrap_or(0).to_be_bytes();
    line.0.write(&[&length, &hello[..]].concat()).await?;
    prove(&mut line, login, &protection).await?;
    let mut greeting = Greeting {
        version: String::new(),
        process: 0,
        word: Vec::new(),
        protection,
        plain_backslash: true,
    };
    loop {
        let (letter, body) = line.message().await?;
        let mut reader = Reader(&body);
        match letter {
            b'S' => {
                let (name, value) = (reader.text()?, reader.text()?);
                match name.as_str() {
                    "server_version" => greeting.version = value,
                    "standard_conforming_strings" => greeting.plain_backslash = value == "on",
                    _ => {}
                }
            }
            b'K' => {
                greeting.process = reader.long()?;
                greeting.word = reader.0.to_vec();
            }
            b'Z' => return Ok((line, greeting)),
            b'E' => return Err(refusal(&body, b"")),
            b'N' => {}
            _ => return Err(Problem::garbled("no greeting of PostgreSQL")),
        }
    }
}

/// Runs something of the beginning, but not forever.
async fn quickly<T>(login: &Login, work: impl Future<Output = Result<T>>) -> Result<T> {
    tokio::time::timeout(login.patience(), work)
        .await
        .map_err(|_| Problem::unreachable("The server did not finish signing in"))?
        .map_err(|problem| match problem {
            Problem::Lost { message } => Problem::Unreachable { message },
            other => other,
        })
}

/// Rows for a `COPY` that reads. An `Err` in place of a piece gives up.
pub type Supply = mpsc::Receiver<Result<Vec<u8>, ()>>;

/// A session with `PostgreSQL`.
#[derive(Debug)]
pub struct Postgres {
    server: Server,
    login: Login,
    process: u32,
    word: Vec<u8>,
    line: Mutex<Option<Line>>,
    state: AtomicU8,
    plain_backslash: AtomicBool,
    turns: Turns,
}

/// What is known so far about the answer to one statement.
struct Answer<'a> {
    statement: &'a [u8],
    limit: Limit,
    events: &'a mpsc::Sender<Event>,
    kinds: Vec<Kind>,
    rows: Rows,
    seen: usize,
    seen_bytes: usize,
    cut: bool,
    notes: Vec<String>,
    warnings: u16,
    problem: Option<Problem>,
}

impl<'a> Answer<'a> {
    fn new(statement: &'a [u8], limit: Limit, events: &'a mpsc::Sender<Event>) -> Self {
        Self {
            statement,
            limit,
            events,
            kinds: Vec::new(),
            rows: Rows::new(0),
            seen: 0,
            seen_bytes: 0,
            cut: false,
            notes: Vec::new(),
            warnings: 0,
            problem: None,
        }
    }

    /// Hands over the rows that are here. Nobody may listen any more, but the rest of the answer still has to be read.
    async fn flush(&mut self) {
        if !self.rows.is_empty() {
            let rows = std::mem::replace(&mut self.rows, Rows::new(self.kinds.len()));
            let _ = self.events.send(Event::Rows(rows)).await;
        }
    }

    async fn end(&mut self, mut outcome: Outcome) {
        self.flush().await;
        outcome.cut = self.cut;
        outcome.warnings = std::mem::take(&mut self.warnings);
        outcome.note = std::mem::take(&mut self.notes).join("\n");
        let _ = self.events.send(Event::Done(outcome)).await;
        self.kinds.clear();
    }

    /// Keeps one row. The answer is whether the server has to be told that this is enough.
    fn row(&mut self, body: &[u8]) -> Result<bool> {
        if self.cut {
            return Ok(false);
        }
        if self.seen >= self.limit.rows || self.seen_bytes >= self.limit.bytes {
            self.cut = true;
            return Ok(self.limit.may_stop);
        }
        let mut reader = Reader(body);
        if usize::from(reader.short()?) != self.kinds.len() {
            return Err(Problem::garbled("a row that does not fit its columns"));
        }
        for at in 0..self.kinds.len() {
            push(&mut self.rows, self.kinds[at], reader.cell()?)?;
        }
        self.rows.end_row();
        self.seen += 1;
        self.seen_bytes += body.len();
        Ok(false)
    }

    fn note(&mut self, body: &[u8]) {
        let mut parts = parts(body);
        if parts.get(&b'V').or(parts.get(&b'S')).map(String::as_str) == Some("WARNING") {
            self.warnings = self.warnings.saturating_add(1);
        }
        if let Some(text) = parts.remove(&b'M')
            && self.notes.len() < MOST_NOTES
        {
            self.notes.push(text);
        }
    }
}

impl Postgres {
    pub async fn open(login: Login) -> Result<Self> {
        let (line, greeting) = quickly(&login, sign_in(&login)).await?;
        let main: u32 = greeting
            .version
            .split(|letter: char| !letter.is_ascii_digit())
            .next()
            .and_then(|main| main.parse().ok())
            .unwrap_or(0);
        if main < OLDEST {
            return Err(Problem::refused(format!(
                "The server has version {}, and {OLDEST} is the oldest that works",
                printable(&greeting.version)
            )));
        }
        let version = greeting.version.split(' ').next().unwrap_or_default();
        Ok(Self {
            server: Server {
                engine: Engine::Postgres,
                version: printable(version),
                protection: greeting.protection,
                tunnel: login.endpoint.has_tunnel(),
                local: login.endpoint.is_local(),
            },
            login,
            process: greeting.process,
            word: greeting.word,
            line: Mutex::new(Some(line)),
            state: AtomicU8::new(b'I'),
            plain_backslash: AtomicBool::new(greeting.plain_backslash),
            turns: Turns::new(),
        })
    }

    pub fn server(&self) -> &Server {
        &self.server
    }

    pub fn transaction(&self) -> Transaction {
        if self.state.load(Ordering::SeqCst) == b'I' {
            Transaction::None
        } else {
            Transaction::Open
        }
    }

    pub fn is_alive(&self) -> bool {
        self.turns.is_alive.load(Ordering::SeqCst)
    }

    pub fn has_plain_backslash(&self) -> bool {
        self.plain_backslash.load(Ordering::SeqCst)
    }

    /// Runs one statement. `supply` holds the rows for a `COPY` from the client.
    pub async fn run(
        &self,
        statement: &[u8],
        limit: Limit,
        events: mpsc::Sender<Event>,
        supply: Option<Supply>,
    ) -> Result<()> {
        if statement.contains(&0) {
            return Err(Problem::refused("PostgreSQL has no text with a zero byte"));
        }
        let mut slot = self.line.lock().await;
        // Whoever stops waiting halfway drops the line with it. Another statement would read the rest of this answer.
        let Some(mut line) = slot.take() else {
            return Err(Problem::lost("it was closed"));
        };
        let mut turn = self.turns.begin();
        {
            // An order to stop that came too late has reached the server by now, which ignores it while nothing runs.
            let _nobody_stops = self.turns.stopper.lock().await;
            self.turns.is_stopping.store(false, Ordering::SeqCst);
            self.turns.is_running.store(true, Ordering::SeqCst);
        }
        // In a transaction the server throws everything away when one statement is stopped or fails. Reading alone
        // should not cost anybody what was changed before.
        let is_guarded = limit.may_stop && self.state.load(Ordering::SeqCst) == b'T';
        let mut answer = Answer::new(statement, limit, &events);
        let work = async {
            if is_guarded {
                self.quietly(&mut line, b"SAVEPOINT rownook").await?;
            }
            self.converse(&mut line, &mut answer, supply).await?;
            if is_guarded {
                if self.state.load(Ordering::SeqCst) == b'E' {
                    self.quietly(&mut line, b"ROLLBACK TO SAVEPOINT rownook")
                        .await?;
                }
                self.quietly(&mut line, b"RELEASE SAVEPOINT rownook")
                    .await?;
            }
            Ok(())
        };
        let result = tokio::select! {
            result = work => result,
            () = self.turns.given_up.notified() => Err(Problem::lost("the server did not stop the statement")),
        };
        // Then the line is not whole, and goes with this.
        result?;
        *slot = Some(line);
        turn.is_whole = true;
        match answer.problem {
            None => Ok(()),
            Some(Problem::Server { code, .. })
                if code == CANCELED && self.turns.is_stopping.load(Ordering::SeqCst) =>
            {
                Err(Problem::Stopped)
            }
            Some(problem) => Err(problem),
        }
    }

    async fn quietly(&self, line: &mut Line, statement: &[u8]) -> Result<()> {
        let (nobody, _) = mpsc::channel(1);
        let mut answer = Answer::new(statement, Limit::EVERYTHING, &nobody);
        self.converse(line, &mut answer, None).await?;
        answer.problem.map_or(Ok(()), Err)
    }

    /// Sends the statement and reads until the server is ready for the next one.
    async fn converse(
        &self,
        line: &mut Line,
        answer: &mut Answer<'_>,
        mut supply: Option<Supply>,
    ) -> Result<()> {
        line.send(b'Q', &[answer.statement, &[0]].concat()).await?;
        loop {
            let Some((letter, range)) = line.next_whole()? else {
                answer.flush().await;
                line.0.fill().await?;
                continue;
            };
            let body = &line.0.buffer[range];
            match letter {
                b'D' => {
                    if answer.row(body)? {
                        self.turns.is_stopping.store(true, Ordering::SeqCst);
                        self.kill().await?;
                    }
                    if answer.rows.len() >= PART_OF_ROWS || answer.rows.size() >= PART_OF_BYTES {
                        answer.flush().await;
                    }
                }
                b'T' => {
                    let columns = columns(body)?;
                    answer.kinds = columns.iter().map(|column| column.kind).collect();
                    answer.rows = Rows::new(columns.len());
                    let _ = answer.events.send(Event::Columns(columns)).await;
                }
                b'C' => {
                    let tag = Reader(body).text()?;
                    let mut outcome = outcome(&tag);
                    if tag == "ROLLBACK" && is_commit(answer.statement) {
                        answer
                            .notes
                            .push("Rolled back, because a statement before failed".to_owned());
                    }
                    if !answer.kinds.is_empty() && outcome.affected == Some(0) {
                        outcome.affected = None;
                    }
                    answer.end(outcome).await;
                }
                b'I' => answer.end(Outcome::default()).await,
                b'E' => {
                    let problem = refusal(body, answer.statement);
                    answer.flush().await;
                    let is_ours =
                        matches!(&problem, Problem::Server { code, .. } if code == CANCELED);
                    if answer.cut && is_ours {
                        answer.end(Outcome::default()).await;
                    } else {
                        answer.problem = Some(problem);
                    }
                }
                b'N' => answer.note(body),
                b'S' => self.parameter(body)?,
                b'G' => {
                    let failed = match &mut supply {
                        Some(supply) => copy(line, supply).await?,
                        None => true,
                    };
                    if failed {
                        line.send(b'f', b"there are no rows to copy here\0").await?;
                    } else {
                        line.send(b'c', &[]).await?;
                    }
                }
                b'H' => {
                    let column = Column::new("copy", Kind::Text, "text");
                    answer.kinds = vec![Kind::Text];
                    answer.rows = Rows::new(1);
                    let _ = answer.events.send(Event::Columns(vec![column])).await;
                }
                b'd' => {
                    if !answer.cut {
                        answer
                            .rows
                            .push(Some(body.strip_suffix(b"\n").unwrap_or(body)));
                        answer.rows.end_row();
                    }
                }
                b'c' | b'A' => {}
                b'Z' => {
                    self.state
                        .store(body.first().copied().unwrap_or(b'I'), Ordering::SeqCst);
                    return Ok(());
                }
                _ => return Err(Problem::garbled("an unknown message")),
            }
        }
    }

    fn parameter(&self, body: &[u8]) -> Result<()> {
        let mut reader = Reader(body);
        let (name, value) = (reader.text()?, reader.text()?);
        match name.as_str() {
            "standard_conforming_strings" => {
                self.plain_backslash.store(value == "on", Ordering::SeqCst);
            }
            // Everything here is read and written as UTF-8.
            "client_encoding" if value != "UTF8" => {
                return Err(Problem::lost(
                    "client_encoding was changed, and only UTF8 works here",
                ));
            }
            _ => {}
        }
        Ok(())
    }

    /// Asks the server on a second connection to end the statement of this one.
    async fn kill(&self) -> Result<()> {
        let (mut line, _) = quickly(&self.login, reach(&self.login)).await?;
        let mut order = Vec::new();
        let length = u32::try_from(12 + self.word.len()).unwrap_or(0);
        for number in [length, CANCEL, self.process] {
            order.extend_from_slice(&number.to_be_bytes());
        }
        order.extend_from_slice(&self.word);
        line.0.write(&order).await?;
        // The server closes once the order was given on.
        let _ = tokio::time::timeout(PATIENCE_AFTER_STOP, line.0.fill()).await;
        Ok(())
    }

    pub async fn stop(&self) {
        self.turns.stop(self.kill()).await;
    }

    pub async fn close(&self) {
        self.turns.is_alive.store(false, Ordering::SeqCst);
        if self.turns.is_running.load(Ordering::SeqCst) {
            self.stop().await;
        }
        let taken = tokio::time::timeout(PATIENCE_AFTER_STOP, self.line.lock()).await;
        if let Ok(mut slot) = taken
            && let Some(mut line) = slot.take()
        {
            let _ = tokio::time::timeout(Duration::from_secs(1), line.send(b'X', &[])).await;
        }
    }
}

/// Sends the rows of a `COPY`. The answer is whether they broke off.
async fn copy(line: &mut Line, supply: &mut Supply) -> Result<bool> {
    while let Some(piece) = supply.recv().await {
        let Ok(piece) = piece else {
            return Ok(true);
        };
        line.send(b'd', &piece).await?;
    }
    Ok(false)
}

fn is_commit(statement: &[u8]) -> bool {
    let word: Vec<u8> = statement
        .iter()
        .copied()
        .skip_while(u8::is_ascii_whitespace)
        .take_while(u8::is_ascii_alphabetic)
        .collect();
    word.eq_ignore_ascii_case(b"COMMIT") || word.eq_ignore_ascii_case(b"END")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_bytes_however_they_are_printed() {
        assert_eq!(bytes_of(b"\\x00fF"), Some(vec![0, 255]));
        assert_eq!(
            bytes_of(b"a\\\\b\\000\\377"),
            Some(vec![b'a', b'\\', b'b', 0, 255])
        );
        assert_eq!(bytes_of(b""), Some(Vec::new()));
        assert_eq!(bytes_of(b"\\x0"), None);
        assert_eq!(bytes_of(b"\\9"), None);
        assert_eq!(bytes_of(b"\\777"), None);
    }

    #[test]
    fn counts_what_a_statement_changed() {
        assert_eq!(outcome("INSERT 0 5").affected, Some(5));
        assert_eq!(outcome("UPDATE 0").affected, Some(0));
        assert_eq!(outcome("SELECT 7").affected, None);
        assert_eq!(outcome("CREATE TABLE").affected, Some(0));
    }

    #[test]
    fn an_error_names_its_line() {
        let body = b"SERROR\0C42703\0Mno such column\0P12\0HPerhaps b.\0\0";
        let problem = refusal(body, b"SELECT 1,\n  a");
        assert_eq!(
            problem,
            Problem::Server {
                code: "42703".to_owned(),
                message: "no such column (line 2). Perhaps b.".to_owned()
            }
        );
    }

    #[test]
    fn the_older_proof_is_what_servers_expect() {
        assert_eq!(
            digest("user", "password", &[1, 2, 3, 4]),
            "md5a3576f1ae039b8996bc4fc2720f9c71a"
        );
    }
}
