//! The protocol of `MySQL` and `MariaDB`. Results arrive as text, so every value is what the server prints.

use crate::session::{
    Engine, Event, Limit, Outcome, Problem, Protection, Result, Server, Transaction,
};
use crate::value::{Column, Kind, Rows};
use crate::wire::auth;
use crate::wire::flow::{Flow, PATIENCE_AFTER_STOP, Turns};
use crate::wire::printable;
pub use crate::wire::target::Login;
use crate::wire::target::{Endpoint, Road};
use crate::wire::tls::{self, Mode};
use std::sync::atomic::{AtomicU16, Ordering};
use tokio::sync::{Mutex, mpsc};

const PLUGIN_AUTH: u32 = 1 << 19;
const TLS: u32 = 1 << 11;
const CONNECT_WITH_DATABASE: u32 = 1 << 3;
/// Long passwords, found rows, long flags, protocol 4.1, transactions, secure connection, several results,
/// plugins and their long answers. Files of this machine and several statements at once are left out.
const WANTED: u32 =
    1 | 1 << 1 | 1 << 2 | 1 << 9 | 1 << 13 | 1 << 15 | 1 << 17 | 1 << 18 | PLUGIN_AUTH | 1 << 21;

const IN_TRANSACTION: u16 = 1;
const MORE_RESULTS: u16 = 8;
const PLAIN_BACKSLASH: u16 = 1 << 9;

const UTF8MB4: u8 = 45;
const QUIT: u8 = 1;
const QUERY: u8 = 3;
const FULL_PACKET: usize = 0xFF_FFFF;
const LARGEST_PACKET: usize = 1 << 30;
const MOST_COLUMNS: u64 = 4096;
const PART_OF_ROWS: usize = 1000;
const PART_OF_BYTES: usize = 1 << 20;
const INTERRUPTED: u16 = 1317;

struct Line {
    flow: Flow,
    sequence: u8,
}

impl Line {
    fn new(road: Box<dyn Road>) -> Self {
        Self {
            flow: Flow::new(road),
            sequence: 0,
        }
    }

    /// Where the next packet is in the buffer, when all of it has arrived. A value of 16 MB and more comes in pieces.
    fn next_whole(&mut self) -> Result<Option<std::ops::Range<usize>>> {
        let mut at = self.flow.start;
        let mut pieces = 0;
        let mut total = 0;
        loop {
            let Some(&[a, b, c, _]) = self.flow.buffer.get(at..at + 4) else {
                return Ok(None);
            };
            let length = usize::from(a) | usize::from(b) << 8 | usize::from(c) << 16;
            total += length;
            if total > LARGEST_PACKET {
                return Err(Problem::garbled("a packet of more than 1 GB"));
            }
            at += 4 + length;
            if self.flow.buffer.len() < at {
                return Ok(None);
            }
            pieces += 1;
            if length < FULL_PACKET {
                break;
            }
        }
        self.sequence = self.flow.buffer[self.flow.start + 3].wrapping_add(pieces);
        let body = self.flow.start + 4;
        if pieces > 1 {
            let mut from = body + FULL_PACKET + 4;
            let mut to = body + FULL_PACKET;
            while from < at {
                let length = FULL_PACKET.min(at - from);
                self.flow.buffer.copy_within(from..from + length, to);
                to += length;
                from += length + 4;
            }
        }
        self.flow.start = at;
        Ok(Some(body..body + total))
    }

    async fn packet(&mut self) -> Result<Vec<u8>> {
        loop {
            if let Some(range) = self.next_whole()? {
                return Ok(self.flow.buffer[range].to_vec());
            }
            self.flow.fill().await?;
        }
    }

    async fn send(&mut self, payload: &[u8]) -> Result<()> {
        let mut bytes = Vec::with_capacity(payload.len() + 4);
        let mut rest = payload;
        loop {
            let (piece, after) = rest.split_at(rest.len().min(FULL_PACKET));
            let length = u32::try_from(piece.len()).unwrap_or(u32::MAX).to_le_bytes();
            bytes.extend_from_slice(&[length[0], length[1], length[2], self.sequence]);
            bytes.extend_from_slice(piece);
            self.sequence = self.sequence.wrapping_add(1);
            rest = after;
            if piece.len() < FULL_PACKET {
                break;
            }
        }
        self.flow.write(&bytes).await
    }

    async fn command(&mut self, code: u8, text: &[u8]) -> Result<()> {
        self.sequence = 0;
        let mut payload = Vec::with_capacity(text.len() + 1);
        payload.push(code);
        payload.extend_from_slice(text);
        self.send(&payload).await
    }
}

/// Takes a packet apart. Every step can find that it ended too early.
struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, length: usize) -> Result<&'a [u8]> {
        if length > self.0.len() {
            return Err(Problem::garbled("a packet that ends too early"));
        }
        let (taken, rest) = self.0.split_at(length);
        self.0 = rest;
        Ok(taken)
    }

    fn byte(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }

    fn short(&mut self) -> Result<u16> {
        let bytes = self.take(2)?;
        Ok(u16::from_le_bytes([bytes[0], bytes[1]]))
    }

    fn long(&mut self) -> Result<u32> {
        let bytes = self.take(4)?;
        Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    /// Text up to a zero byte, or to the end when there is none.
    fn text(&mut self) -> &'a [u8] {
        let end = self.0.iter().position(|byte| *byte == 0);
        let text = &self.0[..end.unwrap_or(self.0.len())];
        self.0 = end.map_or(&[], |end| &self.0[end + 1..]);
        text
    }

    /// A number whose first byte says how long it is, or `None` for `NULL`.
    fn number(&mut self) -> Result<Option<u64>> {
        let length = match self.byte()? {
            0xFB => return Ok(None),
            0xFC => 2,
            0xFD => 3,
            0xFE => 8,
            0xFF => return Err(Problem::garbled("a number that is none")),
            small => return Ok(Some(u64::from(small))),
        };
        let mut bytes = [0; 8];
        bytes[..length].copy_from_slice(self.take(length)?);
        Ok(Some(u64::from_le_bytes(bytes)))
    }

    fn cell(&mut self) -> Result<Option<&'a [u8]>> {
        self.number()?
            .map(|length| self.take(usize::try_from(length).unwrap_or(usize::MAX)))
            .transpose()
    }

    fn name(&mut self) -> Result<String> {
        Ok(String::from_utf8_lossy(self.cell()?.unwrap_or_default()).into_owned())
    }
}

struct Refusal {
    number: u16,
    problem: Problem,
}

fn refusal(packet: &[u8]) -> Refusal {
    let mut reader = Reader(packet.get(1..).unwrap_or_default());
    let number = reader.short().unwrap_or(0);
    let mut text = String::from_utf8_lossy(reader.0).into_owned();
    let mut code = number.to_string();
    if text.starts_with('#') && text.is_char_boundary(6) && text.len() >= 6 {
        code = format!("{number}, {}", &text[1..6]);
        text.drain(..6);
    }
    Refusal {
        number,
        problem: Problem::Server {
            code,
            message: text,
        },
    }
}

struct Greeting {
    version: String,
    thread: u32,
    capabilities: u32,
    seed: Vec<u8>,
    plugin: String,
}

fn greeting(packet: &[u8]) -> Result<Greeting> {
    if packet.first() == Some(&0xFF) {
        return Err(refusal(packet).problem);
    }
    let mut reader = Reader(packet);
    if reader.byte()? != 10 {
        return Err(Problem::garbled("no greeting of MySQL"));
    }
    let version = String::from_utf8_lossy(reader.text()).into_owned();
    let thread = reader.long()?;
    let mut seed = reader.take(8)?.to_vec();
    reader.take(1)?;
    let mut capabilities = u32::from(reader.short()?);
    reader.take(3)?;
    capabilities |= u32::from(reader.short()?) << 16;
    let length = usize::from(reader.byte()?);
    reader.take(10)?;
    seed.extend_from_slice(reader.take(length.saturating_sub(9).max(12))?);
    if reader.0.first() == Some(&0) {
        reader.take(1)?;
    }
    let plugin = String::from_utf8_lossy(reader.text()).into_owned();
    Ok(Greeting {
        version,
        thread,
        capabilities,
        seed,
        plugin,
    })
}

/// The random bytes of a server, without the zero that ends them for some ways to sign in. For others they are any
/// bytes, so a zero at the end can belong to them.
fn seed_of(bytes: &[u8]) -> &[u8] {
    match bytes {
        [seed @ .., 0] if matches!(seed.len(), 20 | 32) => seed,
        seed => seed,
    }
}

/// Whether the password may cross the road as it is.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Privacy {
    /// Encrypted, or it does not leave this machine through a network.
    Kept,
    /// It is encrypted for the server first.
    Open,
}

struct SignIn<'a> {
    line: &'a mut Line,
    password: &'a [u8],
    privacy: Privacy,
    /// The server is certainly the one that was meant.
    is_known: bool,
    /// It goes through `ssh`, so nobody in between can change what comes back.
    is_tunnelled: bool,
}

impl SignIn<'_> {
    fn first_answer(&self, plugin: &str, seed: &[u8]) -> Result<Vec<u8>> {
        let password = self.password;
        let mut plain = password.to_vec();
        plain.push(0);
        Ok(match plugin {
            "mysql_native_password" | "" => auth::native(password, seed),
            "caching_sha2_password" => auth::caching(password, seed),
            "client_ed25519" => auth::ed25519(password, seed),
            "parsec" => Vec::new(),
            "sha256_password" if password.is_empty() => vec![0],
            "sha256_password" if self.privacy == Privacy::Kept => plain,
            "sha256_password" => vec![1],
            "mysql_clear_password" if self.is_known => plain,
            "mysql_clear_password" => {
                return Err(Problem::refused(
                    "The server asks for the password in plain text, and nobody vouches for this server",
                ));
            }
            other => {
                return Err(Problem::refused(format!(
                    "The server wants to be signed in to with {}, which is not supported",
                    printable(other)
                )));
            }
        })
    }

    /// Goes on until the server is satisfied or refuses.
    async fn finish(&mut self, mut plugin: String, mut seed: Vec<u8>) -> Result<u16> {
        const MOST_STEPS: usize = 10;
        for _ in 0..MOST_STEPS {
            let packet = self.line.packet().await?;
            match packet.first() {
                Some(0) => return Ok(outcome(&packet)?.1),
                Some(0xFF) => return Err(refusal(&packet).problem),
                Some(0xFE) => {
                    let mut reader = Reader(&packet[1..]);
                    plugin = String::from_utf8_lossy(reader.text()).into_owned();
                    seed = seed_of(reader.0).to_vec();
                    let answer = self.first_answer(&plugin, &seed)?;
                    self.line.send(&answer).await?;
                }
                Some(1) => {
                    let answer = match (plugin.as_str(), &packet[1..]) {
                        ("caching_sha2_password", [3]) => continue,
                        ("caching_sha2_password", [4]) if self.privacy == Privacy::Kept => {
                            [self.password, &[0]].concat()
                        }
                        ("caching_sha2_password", [4]) => vec![2],
                        ("parsec", salt) => auth::parsec(self.password, &seed, salt)?,
                        ("caching_sha2_password" | "sha256_password", _)
                            if !self.is_known && !self.is_tunnelled =>
                        {
                            return Err(Problem::refused(
                                "The server asks for the password sealed with a key, and nobody vouches for this server. Turn encryption on, or connect by SSH",
                            ));
                        }
                        ("caching_sha2_password" | "sha256_password", key) => {
                            auth::sealed(self.password, &seed, key)?
                        }
                        _ => return Err(Problem::garbled("a question nobody can answer")),
                    };
                    self.line.send(&answer).await?;
                }
                _ => return Err(Problem::garbled("no answer to the password")),
            }
        }
        Err(Problem::garbled("questions without an end"))
    }
}

/// What a server says at the end of a statement, and its state.
fn outcome(packet: &[u8]) -> Result<(Outcome, u16)> {
    let mut reader = Reader(packet.get(1..).unwrap_or_default());
    let affected = reader.number()?.unwrap_or(0);
    let last_id = reader.number()?.filter(|id| *id != 0);
    let status = reader.short()?;
    let warnings = reader.short()?;
    let note = String::from_utf8_lossy(reader.0).into_owned();
    Ok((
        Outcome {
            affected: Some(affected),
            last_id,
            warnings,
            note,
            cut: false,
        },
        status,
    ))
}

fn column(packet: &[u8]) -> Result<Column> {
    const BINARY: u16 = 63;
    const UNSIGNED: u16 = 1 << 5;
    const ENUM: u16 = 1 << 8;
    const SET: u16 = 1 << 11;
    let mut reader = Reader(packet);
    for _ in 0..4 {
        reader.cell()?;
    }
    let name = reader.name()?;
    reader.cell()?;
    reader.number()?;
    let charset = reader.short()?;
    let length = reader.long()?;
    let code = reader.byte()?;
    let flags = reader.short()?;
    let bytes = charset == BINARY;
    let (kind, type_name) = match code {
        1 => (Kind::Integer, "tinyint"),
        2 => (Kind::Integer, "smallint"),
        3 => (Kind::Integer, "int"),
        8 => (Kind::Integer, "bigint"),
        9 => (Kind::Integer, "mediumint"),
        0 | 246 => (Kind::Decimal, "decimal"),
        4 => (Kind::Float, "float"),
        5 => (Kind::Double, "double"),
        6 => (Kind::Other, "null"),
        7 | 17 => (Kind::Timestamp, "timestamp"),
        10 | 14 => (Kind::Date, "date"),
        11 | 19 => (Kind::Time, "time"),
        12 | 18 => (Kind::DateTime, "datetime"),
        13 => (Kind::Year, "year"),
        16 => (Kind::Bit, "bit"),
        245 => (Kind::Json, "json"),
        255 => (Kind::Spatial, "geometry"),
        247 => (Kind::Choice, "enum"),
        248 => (Kind::Choice, "set"),
        _ if flags & ENUM != 0 => (Kind::Choice, "enum"),
        _ if flags & SET != 0 => (Kind::Choice, "set"),
        249..=252 if bytes => (Kind::Binary, "blob"),
        249..=252 => (Kind::Text, "text"),
        254 if bytes => (Kind::Binary, "binary"),
        254 => (Kind::Text, "char"),
        _ if bytes => (Kind::Binary, "varbinary"),
        _ => (Kind::Text, "varchar"),
    };
    let type_name = match (kind, flags & UNSIGNED != 0) {
        (Kind::Integer | Kind::Decimal, true) => format!("{type_name} unsigned"),
        (Kind::Bit, _) => format!("bit({length})"),
        _ => type_name.to_owned(),
    };
    Ok(Column {
        name,
        kind,
        type_name,
    })
}

async fn sign_in(login: &Login) -> Result<(Line, Greeting, Protection, u16)> {
    let road = login.endpoint.open(login.timeout).await?;
    let mut line = Line::new(road);
    let greeting = greeting(&line.packet().await?)?;
    if greeting.capabilities & (1 << 9) == 0 || greeting.capabilities & PLUGIN_AUTH == 0 {
        return Err(Problem::refused("The server is too old"));
    }
    let mut capabilities = WANTED & (greeting.capabilities | 1);
    if login.database.is_some() {
        capabilities |= CONNECT_WITH_DATABASE;
    }
    let offered = greeting.capabilities & TLS != 0;
    let wants = match login.encryption.mode {
        Mode::Trusted => true,
        Mode::Offered => offered && !matches!(login.endpoint, Endpoint::Socket(_)),
        Mode::Off => false,
    };
    if wants && !offered {
        return Err(Problem::NoEncryption);
    }
    let mut protection = if login.endpoint.is_local() {
        Protection::Local
    } else {
        Protection::None
    };
    if wants {
        capabilities |= TLS;
    }
    let mut hello = capabilities.to_le_bytes().to_vec();
    hello.extend_from_slice(
        &u32::try_from(LARGEST_PACKET)
            .unwrap_or(u32::MAX)
            .to_le_bytes(),
    );
    hello.push(UTF8MB4);
    hello.extend_from_slice(&[0; 23]);
    if wants {
        if !line.flow.is_empty() {
            return Err(Problem::garbled(
                "text between the greeting and the encryption",
            ));
        }
        line.send(&hello).await?;
        let sequence = line.sequence;
        let (road, found) =
            tls::encrypt(line.flow.road, &login.endpoint.name(), &login.encryption).await?;
        line = Line::new(road);
        line.sequence = sequence;
        protection = found;
    }
    let privacy = match (&protection, &login.endpoint) {
        // The server does not count an address of this machine as private, and asks for its key.
        (Protection::None, _) | (Protection::Local, Endpoint::Host { .. }) => Privacy::Open,
        _ => Privacy::Kept,
    };
    let is_known = matches!(
        protection,
        Protection::Verified(_) | Protection::Pinned(_) | Protection::Local
    );
    let mut signing = SignIn {
        line: &mut line,
        password: login.password.as_bytes(),
        privacy,
        is_known,
        is_tunnelled: login.endpoint.has_tunnel(),
    };
    let plugin = match greeting.plugin.as_str() {
        plugin @ ("mysql_native_password" | "caching_sha2_password") => plugin.to_owned(),
        _ => "mysql_native_password".to_owned(),
    };
    let answer = signing.first_answer(&plugin, &greeting.seed)?;
    hello.extend_from_slice(login.user.as_bytes());
    hello.push(0);
    hello.push(u8::try_from(answer.len()).unwrap_or(0));
    hello.extend_from_slice(&answer);
    if let Some(database) = &login.database {
        hello.extend_from_slice(database.as_bytes());
        hello.push(0);
    }
    hello.extend_from_slice(plugin.as_bytes());
    hello.push(0);
    signing.line.send(&hello).await?;
    let status = signing.finish(plugin, greeting.seed.clone()).await?;
    Ok((line, greeting, protection, status))
}

async fn sign_in_quickly(login: &Login) -> Result<(Line, Greeting, Protection, u16)> {
    let try_once = async |login: &Login| {
        tokio::time::timeout(login.patience(), sign_in(login))
            .await
            .map_err(|_| Problem::unreachable("The server did not finish signing in"))?
            .map_err(|problem| match problem {
                Problem::Lost { message } => Problem::Unreachable { message },
                other => other,
            })
    };
    match try_once(login).await {
        // MySQL 5.7 only knows ways to encrypt that are no longer used. Where the road is safe, it goes without.
        Err(Problem::Encryption { .. }) if login.encryption.mode == Mode::Offered => {
            let mut plain = login.clone();
            plain.encryption.mode = Mode::Off;
            try_once(&plain).await
        }
        result => result,
    }
}

/// A session with `MySQL` or `MariaDB`.
#[derive(Debug)]
pub struct MySql {
    server: Server,
    login: Login,
    thread: u32,
    line: Mutex<Option<LineBox>>,
    status: AtomicU16,
    turns: Turns,
}

struct LineBox(Line);

impl std::fmt::Debug for LineBox {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Line")
    }
}

struct Progress<'a> {
    limit: Limit,
    seen: usize,
    seen_bytes: usize,
    events: &'a mpsc::Sender<Event>,
}

impl MySql {
    pub async fn open(login: Login) -> Result<Self> {
        let (line, greeting, protection, status) = sign_in_quickly(&login).await?;
        let is_maria = greeting.version.contains("MariaDB");
        let version = greeting
            .version
            .strip_prefix("5.5.5-")
            .unwrap_or(&greeting.version)
            .split("-MariaDB")
            .next()
            .unwrap_or_default();
        let session = Self {
            server: Server {
                engine: if is_maria {
                    Engine::MariaDb
                } else {
                    Engine::MySql
                },
                version: printable(version),
                protection,
                tunnel: login.endpoint.has_tunnel(),
                local: login.endpoint.is_local(),
            },
            login,
            thread: greeting.thread,
            line: Mutex::new(Some(LineBox(line))),
            status: AtomicU16::new(status),
            turns: Turns::new(),
        };
        session.quietly("SET NAMES utf8mb4").await?;
        Ok(session)
    }

    pub fn server(&self) -> &Server {
        &self.server
    }

    pub fn transaction(&self) -> Transaction {
        if self.status.load(Ordering::SeqCst) & IN_TRANSACTION == 0 {
            Transaction::None
        } else {
            Transaction::Open
        }
    }

    pub fn is_alive(&self) -> bool {
        self.turns.is_alive.load(Ordering::SeqCst)
    }

    pub fn has_plain_backslash(&self) -> bool {
        self.status.load(Ordering::SeqCst) & PLAIN_BACKSLASH != 0
    }

    async fn quietly(&self, statement: &str) -> Result<()> {
        let (sender, mut events) = mpsc::channel(1);
        let (ran, ()) = tokio::join!(
            self.run(statement.as_bytes(), Limit::EVERYTHING, sender),
            async { while events.recv().await.is_some() {} }
        );
        ran
    }

    pub async fn run(
        &self,
        statement: &[u8],
        limit: Limit,
        events: mpsc::Sender<Event>,
    ) -> Result<()> {
        let mut slot = self.line.lock().await;
        // Whoever stops waiting halfway drops the line with it. Another statement would read the rest of this answer.
        let Some(LineBox(mut line)) = slot.take() else {
            return Err(Problem::lost("it was closed"));
        };
        let mut turn = self.turns.begin();
        {
            let _nobody_stops = self.turns.stopper.lock().await;
            if self.turns.is_stopping.swap(false, Ordering::SeqCst) {
                // An order to stop can arrive after the end of its statement. It is caught here, and not by the next one.
                let (nobody, _) = mpsc::channel(1);
                match self
                    .statement(&mut line, b"DO 0", Limit::EVERYTHING, &nobody)
                    .await
                {
                    Err(problem) if problem.is_connection_gone() => return Err(problem),
                    _ => {}
                }
            }
            self.turns.is_running.store(true, Ordering::SeqCst);
        }
        let result = tokio::select! {
            result = self.statement(&mut line, statement, limit, &events) => result,
            () = self.turns.given_up.notified() => Err(Problem::lost("the server did not stop the statement")),
        };
        if let Err(problem) = &result
            && problem.is_connection_gone()
        {
            return result;
        }
        *slot = Some(LineBox(line));
        turn.is_whole = true;
        match result {
            Err(Problem::Server { code, .. })
                if self.turns.is_stopping.load(Ordering::SeqCst)
                    && code.starts_with(&INTERRUPTED.to_string()) =>
            {
                Err(Problem::Stopped)
            }
            other => other,
        }
    }

    async fn statement(
        &self,
        line: &mut Line,
        statement: &[u8],
        limit: Limit,
        events: &mpsc::Sender<Event>,
    ) -> Result<()> {
        line.command(QUERY, statement).await?;
        loop {
            let packet = line.packet().await?;
            let (outcome, status) = match packet.first() {
                Some(0) => outcome(&packet)?,
                Some(0xFF) => return Err(refusal(&packet).problem),
                Some(0xFB) => {
                    // The server asks for a file of this machine. It gets an empty one.
                    line.send(&[]).await?;
                    line.packet().await?;
                    return Err(Problem::refused(
                        "The server asked for a file of this machine, and did not get it",
                    ));
                }
                Some(_) => {
                    let count = Reader(&packet).number()?.unwrap_or(0);
                    let mut progress = Progress {
                        limit,
                        seen: 0,
                        seen_bytes: 0,
                        events,
                    };
                    self.result(line, count, &mut progress).await?
                }
                None => return Err(Problem::garbled("an empty packet")),
            };
            self.status.store(status, Ordering::SeqCst);
            // Nobody listens any more, but the rest of the answer still has to be read.
            let _ = events.send(Event::Done(outcome)).await;
            if status & MORE_RESULTS == 0 {
                return Ok(());
            }
        }
    }

    async fn result(
        &self,
        line: &mut Line,
        count: u64,
        progress: &mut Progress<'_>,
    ) -> Result<(Outcome, u16)> {
        if count == 0 || count > MOST_COLUMNS {
            return Err(Problem::garbled(format!("{count} columns")));
        }
        let mut columns = Vec::new();
        for _ in 0..count {
            columns.push(column(&line.packet().await?)?);
        }
        let end = line.packet().await?;
        if end.first() != Some(&0xFE) {
            return Err(Problem::garbled("no end after the columns"));
        }
        let width = columns.len();
        let _ = progress.events.send(Event::Columns(columns)).await;
        let mut rows = Rows::new(width);
        let mut cut = false;
        loop {
            let Some(range) = line.next_whole()? else {
                if !rows.is_empty() {
                    let part = std::mem::replace(&mut rows, Rows::new(width));
                    let _ = progress.events.send(Event::Rows(part)).await;
                }
                line.flow.fill().await?;
                continue;
            };
            let packet = &line.flow.buffer[range];
            match packet.first() {
                Some(0xFE) if packet.len() < 9 => {
                    let mut reader = Reader(&packet[1..]);
                    let warnings = reader.short()?;
                    let status = reader.short()?;
                    if !rows.is_empty() {
                        let _ = progress.events.send(Event::Rows(rows)).await;
                    }
                    let outcome = Outcome {
                        warnings,
                        cut,
                        ..Outcome::default()
                    };
                    return Ok((outcome, status));
                }
                Some(0xFF) => {
                    let refusal = refusal(packet);
                    if !rows.is_empty() {
                        let _ = progress.events.send(Event::Rows(rows)).await;
                    }
                    if cut && refusal.number == INTERRUPTED {
                        let status = self.status.load(Ordering::SeqCst) & !MORE_RESULTS;
                        let outcome = Outcome {
                            cut,
                            ..Outcome::default()
                        };
                        return Ok((outcome, status));
                    }
                    return Err(refusal.problem);
                }
                _ => {}
            }
            if cut {
                continue;
            }
            if progress.seen >= progress.limit.rows || progress.seen_bytes >= progress.limit.bytes {
                cut = true;
                if progress.limit.may_stop {
                    self.turns.is_stopping.store(true, Ordering::SeqCst);
                    self.kill().await?;
                }
                continue;
            }
            let mut reader = Reader(packet);
            for _ in 0..width {
                rows.push(reader.cell()?);
            }
            rows.end_row();
            progress.seen += 1;
            progress.seen_bytes += packet.len();
            if rows.len() >= PART_OF_ROWS || rows.size() >= PART_OF_BYTES {
                let part = std::mem::replace(&mut rows, Rows::new(width));
                let _ = progress.events.send(Event::Rows(part)).await;
            }
        }
    }

    /// Asks the server on a second connection to end the statement of this one.
    async fn kill(&self) -> Result<()> {
        let mut login = self.login.clone();
        login.database = None;
        let (mut line, ..) = sign_in_quickly(&login).await?;
        let order = format!("KILL QUERY {}", self.thread);
        line.command(QUERY, order.as_bytes()).await?;
        let answer = line.packet().await?;
        let _ = line.command(QUIT, &[]).await;
        if answer.first() == Some(&0xFF) {
            return Err(refusal(&answer).problem);
        }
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
            && let Some(LineBox(mut line)) = slot.take()
        {
            let _ = line.command(QUIT, &[]).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_zero_can_belong_to_the_random_bytes() {
        let mut bytes = [7; 33];
        bytes[31] = 0;
        assert_eq!(seed_of(&bytes[..32]), &bytes[..32]);
        bytes[32] = 0;
        assert_eq!(seed_of(&bytes), &bytes[..32]);
        assert_eq!(seed_of(&[&[7; 20][..], &[0]].concat()), &[7; 20]);
    }
}
