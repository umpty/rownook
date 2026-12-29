//! What is kept on this machine: connections, history, favourites and texts that are being written. Never a password.

use crate::session::{Engine, Problem, Result};
use crate::sql::classify::without_secrets;
use crate::sql::quote::Dialect;
use crate::wire::target::Endpoint;
use crate::wire::tls::Mode;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Environment {
    #[default]
    None,
    Development,
    Staging,
    Production,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Road {
    #[default]
    Direct,
    Socket,
    Ssh,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum EncryptionChoice {
    #[default]
    Automatic,
    Off,
}

/// A connection as it was saved. The password is somewhere else.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Connection {
    pub id: String,
    pub name: String,
    pub engine: Engine,
    pub environment: Environment,
    pub road: Road,
    pub host: String,
    pub port: u16,
    pub socket: String,
    /// The path of a file of `SQLite`.
    pub file: String,
    pub user: String,
    pub database: String,
    pub ssh_host: String,
    pub ssh_user: String,
    pub ssh_port: Option<u16>,
    pub ssh_key: String,
    pub encryption: EncryptionChoice,
    /// A file with the certificates that may sign the one of the server.
    pub authority: String,
    /// The SHA-256 of a certificate that was trusted by hand.
    pub pinned: Option<String>,
    pub read_only: bool,
    /// The time zone of the session, or that of the server.
    pub time_zone: String,
}

impl Default for Connection {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            engine: Engine::MySql,
            environment: Environment::None,
            road: Road::Direct,
            host: "127.0.0.1".to_owned(),
            port: 3306,
            socket: String::new(),
            file: String::new(),
            user: "root".to_owned(),
            database: String::new(),
            ssh_host: String::new(),
            ssh_user: String::new(),
            ssh_port: None,
            ssh_key: String::new(),
            encryption: EncryptionChoice::Automatic,
            authority: String::new(),
            pinned: None,
            read_only: false,
            time_zone: String::new(),
        }
    }
}

impl Connection {
    /// What is asked of the encryption on the road to this server.
    pub fn mode(&self, endpoint: &Endpoint) -> Mode {
        match self.encryption {
            EncryptionChoice::Off => Mode::Off,
            EncryptionChoice::Automatic
                if (endpoint.is_local() || endpoint.has_tunnel())
                    && self.authority.is_empty()
                    && self.pinned.is_none() =>
            {
                Mode::Offered
            }
            EncryptionChoice::Automatic => Mode::Trusted,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    /// Seconds since 1970.
    pub at: u64,
    pub connection: String,
    #[serde(default)]
    pub schema: Option<String>,
    pub statement: String,
    pub milliseconds: u64,
    #[serde(default)]
    pub problem: Option<String>,
    /// A text in the statement was hidden.
    #[serde(default)]
    pub masked: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Favourite {
    pub name: String,
    pub statement: String,
}

const VERSION: u32 = 1;
const MOST_HISTORY: usize = 5000;

#[derive(Deserialize)]
struct Versioned {
    version: u32,
}

#[derive(Serialize, Deserialize)]
struct File<T> {
    version: u32,
    content: T,
}

/// A directory of small files that only its owner can read.
#[derive(Debug)]
pub struct Store {
    directory: PathBuf,
}

const COPY: &str = "history-before-cleaning.jsonl";

/// What the cleaning of the history did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cleaning {
    /// Entries whose passwords were hidden.
    pub changed: u64,
    /// Lines that could not be read and were left as they were.
    pub unreadable: u64,
}

/// A line that the cleaning changed, as it is in the history now and as it was.
#[derive(Serialize, Deserialize)]
struct Set {
    now: String,
    entry: Entry,
}

/// The statement of an old entry without its passwords, by the rules of both dialects.
fn cleaned(statement: &str) -> String {
    let mut clean = statement.to_owned();
    for engine in [Engine::MySql, Engine::Postgres] {
        clean = without_secrets(Dialect::new(engine, false), &clean);
    }
    clean
}

fn trouble(path: &Path, error: impl std::fmt::Display) -> Problem {
    Problem::refused(format!("{}: {error}", path.display()))
}

fn private(options: &mut fs::OpenOptions) -> &mut fs::OpenOptions {
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(options, 0o600);
    options
}

impl Store {
    pub fn open(directory: PathBuf) -> Result<Self> {
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder
            .create(&directory)
            .map_err(|error| trouble(&directory, error))?;
        let store = Self { directory };
        store.clean_history_once();
        Ok(store)
    }

    /// The history of an older version may hold passwords that its rules did not hide. They are hidden once, by the
    /// rules of this version. The lines that really change are set aside in a file that only the user can read, so
    /// that they can be put back. Lines that cannot be read are left as they are and counted. Only when the work is
    /// done does a record say so, so that an interrupted start does it again and a finished one never does.
    fn clean_history_once(&self) {
        let record = self.path("history-cleaning.json");
        if record.exists() {
            return;
        }
        let path = self.path("history.jsonl");
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(_) => return,
        };
        let (mut kept, mut aside) = (Vec::new(), Vec::new());
        let mut done = Cleaning::default();
        for line in bytes
            .split(|byte| *byte == b'\n')
            .filter(|line| !line.is_empty())
        {
            let parsed = std::str::from_utf8(line)
                .ok()
                .and_then(|text| serde_json::from_str::<Entry>(text).ok());
            kept.push(b'\n');
            let Some(entry) = parsed else {
                done.unreadable += 1;
                kept.extend_from_slice(line);
                continue;
            };
            let clean = cleaned(&entry.statement);
            let mut now = entry.clone();
            if clean != entry.statement {
                now.statement.clone_from(&clean);
                now.masked = true;
                now.problem = now.problem.map(|_| "Not done".to_owned());
                done.changed += 1;
                let set = Set { now: clean, entry };
                aside.push(b'\n');
                if serde_json::to_writer(&mut aside, &set).is_err() {
                    return;
                }
            }
            if serde_json::to_writer(&mut kept, &now).is_err() {
                return;
            }
        }
        if done.changed > 0 && Self::write_private(&self.path(COPY), &aside).is_err() {
            return;
        }
        if done.changed > 0 && Self::write_private(&path, &kept).is_err() {
            return;
        }
        let _ = Self::write_private(&record, &serde_json::to_vec(&done).unwrap_or_default());
    }

    fn write_private(path: &Path, content: &[u8]) -> std::io::Result<()> {
        let next = PathBuf::from(format!("{}.next", path.display()));
        let mut options = fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        let mut file = private(&mut options).open(&next)?;
        file.write_all(content)?;
        file.sync_all()?;
        fs::rename(&next, path)
    }

    /// What the cleaning of the history did, when there is something to tell.
    pub fn cleaning(&self) -> Result<Option<Cleaning>> {
        let record = self.path("history-cleaning.json");
        let Ok(text) = fs::read(&record) else {
            return Ok(None);
        };
        let done: Cleaning =
            serde_json::from_slice(&text).map_err(|error| trouble(&record, error))?;
        Ok((done.changed > 0 || done.unreadable > 0).then_some(done))
    }

    /// Puts the lines back that the cleaning changed, and removes the copy.
    pub fn undo_cleaning(&self) -> Result<()> {
        let copy = self.path(COPY);
        let path = self.path("history.jsonl");
        let sets: Vec<Set> = match fs::read(&copy) {
            Ok(text) => text
                .split(|byte| *byte == b'\n')
                .filter_map(|line| serde_json::from_slice(line).ok())
                .collect(),
            Err(_) => Vec::new(),
        };
        if !sets.is_empty() {
            let bytes = fs::read(&path).map_err(|error| trouble(&path, error))?;
            let mut kept = Vec::new();
            for line in bytes
                .split(|byte| *byte == b'\n')
                .filter(|line| !line.is_empty())
            {
                kept.push(b'\n');
                let entry = serde_json::from_slice::<Entry>(line).ok();
                let back = entry.as_ref().and_then(|now| {
                    sets.iter().find(|set| {
                        set.entry.at == now.at
                            && set.entry.connection == now.connection
                            && set.entry.milliseconds == now.milliseconds
                            && set.now == now.statement
                            && now.masked
                    })
                });
                match back {
                    Some(set) => serde_json::to_writer(&mut kept, &set.entry)
                        .map_err(|error| trouble(&path, error))?,
                    None => kept.extend_from_slice(line),
                }
            }
            Self::write_private(&path, &kept).map_err(|error| trouble(&path, error))?;
        }
        self.remove_copy()
    }

    /// Removes the copy of the lines that the cleaning changed. They cannot be put back after that.
    pub fn remove_copy(&self) -> Result<()> {
        let copy = self.path(COPY);
        match fs::remove_file(&copy) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                return Err(trouble(&copy, error));
            }
            _ => {}
        }
        let record = self.path("history-cleaning.json");
        Self::write_private(
            &record,
            &serde_json::to_vec(&Cleaning::default()).unwrap_or_default(),
        )
        .map_err(|error| trouble(&record, error))
    }

    pub(crate) fn directory(&self) -> &Path {
        &self.directory
    }

    fn path(&self, name: &str) -> PathBuf {
        self.directory.join(name)
    }

    /// Reads a file, or nothing when there is none. A file that cannot be understood is an error and stays as it is.
    fn read<T: DeserializeOwned + Default>(&self, name: &str) -> Result<T> {
        let path = self.path(name);
        let text = match fs::read(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(T::default()),
            Err(error) => return Err(trouble(&path, error)),
        };
        let found: Versioned =
            serde_json::from_slice(&text).map_err(|error| trouble(&path, error))?;
        if found.version > VERSION {
            return Err(trouble(&path, "a newer rownook wrote this file"));
        }
        serde_json::from_slice::<File<T>>(&text)
            .map(|file| file.content)
            .map_err(|error| trouble(&path, error))
    }

    /// Replaces a file in one step, so that a crash leaves the old or the new one.
    fn write<T: Serialize>(&self, name: &str, content: T) -> Result<()> {
        let path = self.path(name);
        let next = self.path(&format!("{name}.next"));
        let file = File {
            version: VERSION,
            content,
        };
        let text = serde_json::to_vec_pretty(&file).map_err(|error| trouble(&path, error))?;
        let write = || {
            let mut options = fs::OpenOptions::new();
            options.write(true).create(true).truncate(true);
            let mut opened = private(&mut options).open(&next)?;
            opened.write_all(&text)?;
            opened.sync_all()?;
            fs::rename(&next, &path)
        };
        write().map_err(|error| trouble(&path, error))
    }

    pub fn connections(&self) -> Result<Vec<Connection>> {
        self.read("connections.json")
    }

    /// Adds a connection, or replaces the one with the same `id`.
    pub fn save_connection(&self, connection: Connection) -> Result<()> {
        let mut all = self.connections()?;
        match all.iter_mut().find(|known| known.id == connection.id) {
            Some(known) => *known = connection,
            None => all.push(connection),
        }
        self.write("connections.json", all)
    }

    pub fn delete_connection(&self, id: &str) -> Result<()> {
        let mut all = self.connections()?;
        all.retain(|known| known.id != id);
        self.write("connections.json", all)
    }

    pub fn favourites(&self) -> Result<Vec<Favourite>> {
        self.read("favourites.json")
    }

    pub fn save_favourites(&self, all: Vec<Favourite>) -> Result<()> {
        self.write("favourites.json", all)
    }

    /// The texts that were being written on a connection.
    pub fn drafts(&self, connection: &str) -> Result<Vec<String>> {
        self.read(&draft(connection)?)
    }

    pub fn save_drafts(&self, connection: &str, texts: Vec<String>) -> Result<()> {
        self.write(&draft(connection)?, texts)
    }

    /// Adds a line to the history. The oldest lines go when there are too many.
    pub fn remember(&self, entry: &Entry) -> Result<()> {
        let path = self.path("history.jsonl");
        // The line break comes first, so that a line that a crash cut off does not take this one along.
        let mut line = b"\n".to_vec();
        serde_json::to_writer(&mut line, entry).map_err(|error| trouble(&path, error))?;
        let mut options = fs::OpenOptions::new();
        options.append(true).create(true);
        private(&mut options)
            .open(&path)
            .and_then(|mut file| file.write_all(&line))
            .map_err(|error| trouble(&path, error))
    }

    /// The history, the newest first. A line that was cut off by a crash is passed over.
    pub fn history(&self) -> Result<Vec<Entry>> {
        let path = self.path("history.jsonl");
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(trouble(&path, error)),
        };
        let mut entries: Vec<Entry> = bytes
            .split(|byte| *byte == b'\n')
            .filter_map(|line| serde_json::from_slice(line).ok())
            .collect();
        if entries.len() > MOST_HISTORY + MOST_HISTORY / 5 {
            entries.drain(..entries.len() - MOST_HISTORY);
            let mut kept = Vec::new();
            for entry in &entries {
                kept.push(b'\n');
                serde_json::to_writer(&mut kept, entry).map_err(|error| trouble(&path, error))?;
            }
            let next = self.path("history.jsonl.next");
            let mut options = fs::OpenOptions::new();
            options.write(true).create(true).truncate(true);
            private(&mut options)
                .open(&next)
                .and_then(|mut file| file.write_all(&kept))
                .and_then(|()| fs::rename(&next, &path))
                .map_err(|error| trouble(&path, error))?;
        }
        entries.reverse();
        Ok(entries)
    }

    pub fn clear_history(&self) -> Result<()> {
        let path = self.path("history.jsonl");
        match fs::remove_file(&path) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                Err(trouble(&path, error))
            }
            _ => Ok(()),
        }
    }
}

fn draft(connection: &str) -> Result<String> {
    if connection.is_empty() || !connection.bytes().all(|byte| byte.is_ascii_alphanumeric()) {
        return Err(Problem::refused("That is no connection"));
    }
    Ok(format!("draft-{connection}.json"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> (tempfile::TempDir, Store) {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(directory.path().join("rownook")).unwrap();
        (directory, store)
    }

    #[test]
    fn keeps_connections() {
        let (_directory, store) = store();
        assert_eq!(store.connections().unwrap().len(), 0);
        let mut one = Connection {
            id: "a".to_owned(),
            ..Connection::default()
        };
        store.save_connection(one.clone()).unwrap();
        "shop".clone_into(&mut one.name);
        store.save_connection(one.clone()).unwrap();
        assert_eq!(store.connections().unwrap(), [one]);
        store.delete_connection("a").unwrap();
        assert_eq!(store.connections().unwrap().len(), 0);
    }

    #[test]
    fn leaves_a_file_alone_that_it_cannot_read() {
        let (_directory, store) = store();
        let path = store.path("connections.json");
        for text in ["{", "{\"version\": 2, \"content\": []}", "[]"] {
            fs::write(&path, text).unwrap();
            assert!(
                store.save_connection(Connection::default()).is_err(),
                "{text}"
            );
            assert_eq!(fs::read_to_string(&path).unwrap(), text);
        }
    }

    #[test]
    fn a_name_of_a_draft_is_no_path() {
        let (_directory, store) = store();
        assert!(store.save_drafts("../x", Vec::new()).is_err());
        assert!(store.drafts("").is_err());
        store
            .save_drafts("a1", vec!["SELECT 1".to_owned()])
            .unwrap();
        assert_eq!(store.drafts("a1").unwrap(), ["SELECT 1"]);
    }

    fn old_entry(statement: &str, problem: Option<&str>) -> Entry {
        Entry {
            at: 1,
            connection: "a".to_owned(),
            schema: None,
            statement: statement.to_owned(),
            milliseconds: 1,
            problem: problem.map(str::to_owned),
            masked: false,
        }
    }

    fn lines(entries: &[Entry]) -> Vec<u8> {
        let mut lines = Vec::new();
        for one in entries {
            lines.push(b'\n');
            lines.extend(serde_json::to_vec(one).unwrap());
        }
        lines
    }

    const ORDINARY: &str = "SELECT * FROM logs WHERE url LIKE '%?password=%'";

    #[test]
    fn an_old_history_is_cleaned_once_and_can_be_put_back() {
        let directory = tempfile::tempdir().unwrap();
        let old = [
            old_entry("SET PASSWORD FOR 'a'@'h' = PASSWORD('marker')", None),
            old_entry(
                "ALTER USER 'a'@'%' IDENTIFIED BY 'x' REPLACE 'marker'",
                Some("near 'marker'"),
            ),
            old_entry(ORDINARY, None),
        ];
        let written = lines(&old);
        fs::write(directory.path().join("history.jsonl"), &written).unwrap();
        let store = Store::open(directory.path().to_owned()).unwrap();
        let text = fs::read_to_string(directory.path().join("history.jsonl")).unwrap();
        assert!(!text.contains("marker"), "{text}");
        let history = store.history().unwrap();
        assert_eq!(history.len(), 3);
        assert!(history[1].masked && history[1].problem.as_deref() == Some("Not done"));
        assert!(history[2].masked);
        assert!(!history[0].masked);
        assert_eq!(
            history[0].statement, ORDINARY,
            "an ordinary query is not touched"
        );
        let copy = directory.path().join(COPY);
        let set_aside = fs::read_to_string(&copy).unwrap();
        assert_eq!(
            set_aside.lines().filter(|line| !line.is_empty()).count(),
            2,
            "only the changed lines"
        );
        assert!(!set_aside.contains(ORDINARY));
        assert_eq!(
            store.cleaning().unwrap(),
            Some(Cleaning {
                changed: 2,
                unreadable: 0
            })
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&copy).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        store.undo_cleaning().unwrap();
        let back = store.history().unwrap();
        assert_eq!(back[2].statement, old[0].statement);
        assert_eq!(back[1].problem, old[1].problem);
        assert_eq!(back[0].statement, ORDINARY);
        assert!(!copy.exists());
        assert_eq!(store.cleaning().unwrap(), None);
    }

    #[test]
    fn the_cleaning_runs_once_and_never_again() {
        let directory = tempfile::tempdir().unwrap();
        fs::write(
            directory.path().join("history.jsonl"),
            lines(&[old_entry("CREATE USER a IDENTIFIED BY 'marker'", None)]),
        )
        .unwrap();
        let store = Store::open(directory.path().to_owned()).unwrap();
        let copy = directory.path().join(COPY);
        let first = fs::read(&copy).unwrap();
        store
            .remember(&old_entry("CREATE USER b IDENTIFIED BY 'later'", None))
            .unwrap();
        store.remove_copy().unwrap();
        for _ in 0..3 {
            let again = Store::open(directory.path().to_owned()).unwrap();
            assert!(!copy.exists(), "a second start made the copy again");
            assert!(
                again.history().unwrap()[0].statement.contains("'later'"),
                "a second start cleaned the history again"
            );
        }
        assert_ne!(first.len(), 0);
    }

    #[test]
    fn a_history_with_bytes_that_are_no_text_is_cleaned_and_says_so() {
        let directory = tempfile::tempdir().unwrap();
        let mut bytes = lines(&[old_entry("CREATE USER a IDENTIFIED BY 'marker'", None)]);
        bytes.extend_from_slice(b"\n{\"at\": 1, \"statement\": \"\xff\xfe\"}");
        fs::write(directory.path().join("history.jsonl"), &bytes).unwrap();
        let store = Store::open(directory.path().to_owned()).unwrap();
        assert_eq!(
            store.cleaning().unwrap(),
            Some(Cleaning {
                changed: 1,
                unreadable: 1
            })
        );
        let after = fs::read(directory.path().join("history.jsonl")).unwrap();
        assert!(
            after.windows(2).any(|pair| pair == b"\xff\xfe"),
            "what was not read is left as it was"
        );
        assert!(!String::from_utf8_lossy(&after).contains("marker"));
        store.undo_cleaning().unwrap();
        assert!(
            String::from_utf8_lossy(&fs::read(directory.path().join("history.jsonl")).unwrap())
                .contains("marker")
        );
    }

    #[test]
    fn the_history_is_bounded_and_survives_a_cut_line() {
        let (_directory, store) = store();
        let entry = |at| Entry {
            at,
            connection: "a".to_owned(),
            schema: None,
            statement: "SELECT 1".to_owned(),
            milliseconds: 1,
            problem: None,
            masked: false,
        };
        for at in 0..6100 {
            store.remember(&entry(at)).unwrap();
        }
        let mut file = fs::OpenOptions::new()
            .append(true)
            .open(store.path("history.jsonl"))
            .unwrap();
        file.write_all(b"\n{\"at\": 7").unwrap();
        store.remember(&entry(6100)).unwrap();
        let history = store.history().unwrap();
        assert_eq!(history.len(), MOST_HISTORY);
        assert_eq!(history[0].at, 6100);
        assert_eq!(history[1].at, 6099);
        assert_eq!(store.history().unwrap().len(), MOST_HISTORY);
        store.clear_history().unwrap();
        assert_eq!(store.history().unwrap().len(), 0);
    }

    #[cfg(unix)]
    #[test]
    fn only_the_owner_can_read_it() {
        use std::os::unix::fs::PermissionsExt;
        let (_directory, store) = store();
        store.save_connection(Connection::default()).unwrap();
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&store.directory), 0o700);
        assert_eq!(mode(&store.path("connections.json")), 0o600);
    }

    #[test]
    fn encryption_without_a_certificate_only_where_nobody_listens() {
        let connection = Connection::default();
        let far = |tunnel| Endpoint::Host {
            host: "db.example.com".to_owned(),
            port: 3306,
            tunnel,
        };
        assert_eq!(connection.mode(&far(None)), Mode::Trusted);
        assert_eq!(
            connection.mode(&far(Some(crate::tunnel::Tunnel::default()))),
            Mode::Offered
        );
    }
}
