//! From a file on the disk to a copy that can be used, and what has to be gone again afterwards.

use super::copy::{Dump, about, attach};
use super::load::{Loader, quicken};
use super::read::{Script, engine_of, schema_of};
use crate::job::Job;
use crate::session::{Problem, Result};
use crate::sqlite::explain;
use flate2::read::MultiGzDecoder;
use std::fs::File;
use std::io::{BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

const PIECE: usize = 1 << 18;
const START: &str = "dump-";

/// A directory that nobody else can read, and that is gone with this.
#[derive(Debug)]
pub(super) struct Private {
    path: PathBuf,
    /// Tells other running programs that somebody uses it.
    lock: Option<File>,
}

impl Private {
    pub(super) fn path(&self) -> &Path {
        &self.path
    }

    fn create(parent: &Path) -> Result<Self> {
        let trouble = |error| Problem::refused(format!("{}: {error}", parent.display()));
        std::fs::create_dir_all(parent).map_err(trouble)?;
        let random: [u8; 8] = crate::wire::auth::random()?;
        let path = parent.join(format!(
            "{START}{}",
            crate::value::hex(&random).to_lowercase()
        ));
        #[cfg(unix)]
        let made = {
            use std::os::unix::fs::DirBuilderExt;
            std::fs::DirBuilder::new().mode(0o700).create(&path)
        };
        #[cfg(not(unix))]
        let made = std::fs::create_dir(&path);
        made.map_err(trouble)?;
        let mut private = Self { path, lock: None };
        let lock = File::create(private.path.join("lock")).map_err(trouble)?;
        lock.lock().map_err(trouble)?;
        private.lock = Some(lock);
        Ok(private)
    }
}

impl Drop for Private {
    fn drop(&mut self) {
        // Windows removes no file that is open.
        self.lock = None;
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// Removes what a program left behind that ended without closing its dumps.
pub fn remove_leftovers(parent: &Path) {
    let Ok(entries) = std::fs::read_dir(parent) else {
        return;
    };
    for entry in entries.flatten() {
        if !entry.file_name().to_string_lossy().starts_with(START) {
            continue;
        }
        let path = entry.path();
        // Without a lock the other program may be about to take it, and it finds the directory next time.
        let is_free = File::open(path.join("lock")).is_ok_and(|lock| lock.try_lock().is_ok());
        if is_free {
            let _ = std::fs::remove_dir_all(path);
        }
    }
}

struct Counted<'a, R> {
    inner: R,
    job: &'a Job,
}

impl<R: Read> Read for Counted<'_, R> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let count = self.inner.read(buffer)?;
        self.job.add_bytes(count as u64);
        Ok(count)
    }
}

/// Unpacks into the directory, where the rows can be read again by their place.
fn unpack(mut from: impl Read, to: &Path, job: &Job) -> Result<()> {
    let trouble =
        |error: std::io::Error| Problem::refused(format!("The file cannot be unpacked: {error}"));
    let mut out = File::create(to).map_err(trouble)?;
    let mut piece = vec![0; PIECE];
    loop {
        job.check()?;
        let count = from.read(&mut piece).map_err(trouble)?;
        if count == 0 {
            return out.flush().map_err(trouble);
        }
        out.write_all(&piece[..count]).map_err(trouble)?;
    }
}

/// The one file of statements in an archive.
fn unzip(file: File, to: &Path, job: &Job) -> Result<()> {
    let trouble = |error: zip::result::ZipError| {
        Problem::refused(format!("The archive cannot be read: {error}"))
    };
    let mut archive = zip::ZipArchive::new(BufReader::new(file)).map_err(trouble)?;
    let names: Vec<String> = archive
        .file_names()
        .flatten()
        .filter(|name| {
            let is_dump = Path::new(name.as_ref())
                .extension()
                .is_some_and(|end| end.eq_ignore_ascii_case("sql"));
            // The Mac puts a file with its own notes beside every other.
            is_dump && !name.starts_with("__MACOSX/")
        })
        .map(std::borrow::Cow::into_owned)
        .collect();
    let [name] = names.as_slice() else {
        return Err(Problem::refused(if names.is_empty() {
            "The archive holds no .sql file".to_owned()
        } else {
            format!(
                "The archive holds {} .sql files. Unpack it and open one",
                names.len()
            )
        }));
    };
    let entry = archive.by_name(name).map_err(trouble)?;
    job.restart(entry.compressed_size());
    let total = entry.size();
    job.expect(total);
    unpack(Counted { inner: entry, job }, to, job)
}

/// Looks at what a file is, and makes a plain one of it.
fn plain(path: &Path, directory: &Path, job: &Job) -> Result<PathBuf> {
    let trouble = |error| Problem::refused(format!("{}: {error}", path.display()));
    let mut start = Vec::new();
    File::open(path)
        .and_then(|file| file.take(16).read_to_end(&mut start))
        .map_err(trouble)?;
    if start.starts_with(b"SQLite format 3\0") {
        return Err(Problem::refused(
            "This is a file of SQLite and no dump. Open it with a connection",
        ));
    }
    if start.starts_with(b"PGDMP") {
        return Err(Problem::refused(
            "This is a dump in the own format of PostgreSQL. pg_restore -f file.sql makes a plain one of it",
        ));
    }
    if start.starts_with(&[0xFF, 0xFE]) || start.starts_with(&[0xFE, 0xFF]) {
        return Err(Problem::refused(
            "The file is in UTF-16. Save it as UTF-8 first",
        ));
    }
    let unpacked = directory.join("unpacked.sql");
    let file = File::open(path).map_err(trouble)?;
    if start.starts_with(&[0x1F, 0x8B]) {
        job.expect(file.metadata().map_or(0, |about| about.len()));
        let counted = Counted { inner: file, job };
        unpack(MultiGzDecoder::new(BufReader::new(counted)), &unpacked, job)?;
        return Ok(unpacked);
    }
    if start.starts_with(b"PK\x03\x04") {
        unzip(file, &unpacked, job)?;
        return Ok(unpacked);
    }
    Ok(path.to_owned())
}

impl Dump {
    /// Reads a dump into a copy in `parent`. It waits for the disk, so it runs on a thread of its own.
    pub fn open(path: PathBuf, parent: &Path, job: &Arc<Job>) -> Result<Self> {
        let trouble = |error| Problem::refused(format!("{}: {error}", path.display()));
        let known = about(&path)?;
        let directory = Private::create(parent)?;
        let source = plain(&path, directory.path(), job)?;
        let mut file = File::open(&source).map_err(trouble)?;
        let mut start = Vec::new();
        (&mut file)
            .take(1 << 16)
            .read_to_end(&mut start)
            .map_err(trouble)?;
        let engine = engine_of(&start);
        job.restart(file.metadata().map_or(0, |about| about.len()));
        let connection = attach(directory.path(), &[], None).map_err(|error| explain(&error))?;
        quicken(&connection, "main")?;
        connection
            .execute_batch("PRAGMA temp_store = FILE; BEGIN")
            .map_err(|error| explain(&error))?;
        let mut loader = Loader::new(connection, engine, directory.path().to_owned(), job);
        let schema = schema_of(engine, &start);
        loader.content.first_schema.clone_from(&schema);
        let whole = std::io::Cursor::new(start).chain(file);
        let mut script = Script::new(whole, engine, &schema);
        script.read(&mut loader)?;
        let (last, last_schema) = script.end();
        let content = loader.finish(last, &last_schema)?;
        if content.tables.iter().all(|held| held.is_dropped) {
            return Err(Problem::refused("The file defines no tables"));
        }
        Ok(Self::new(engine, path, source, known, directory, content))
    }
}
