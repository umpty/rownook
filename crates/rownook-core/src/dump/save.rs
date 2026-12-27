//! Writes a dump with what was changed in it. Everything else goes over byte for byte.

use super::changes::{Changes, Fate, qualified};
use super::copy::{Dump, Form, Held};
use super::define::{Definition, Later};
use super::load::usual;
use super::read::{Block, Script, Visitor};
use super::value::Stored;
use crate::catalog::Table;
use crate::job::Job;
use crate::session::{Engine, Problem, Result};
use flate2::Compression;
use flate2::read::MultiGzDecoder;
use flate2::write::GzEncoder;
use serde::Serialize;
use std::collections::HashMap;
use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};

const PIECE: u64 = 1 << 18;
/// Servers refuse statements that are much longer.
const LONGEST_INSERT: usize = 1 << 20;

fn trouble(path: &Path, error: impl std::fmt::Display) -> Problem {
    Problem::refused(format!("{}: {error}", path.display()))
}

/// The dump, read by the places in it.
pub(super) struct Source {
    file: BufReader<File>,
    at: u64,
    pub size: u64,
}

impl Source {
    pub(super) fn new(file: File) -> Result<Self> {
        let size = file.metadata().map_err(Problem::refused)?.len();
        Ok(Self {
            file: BufReader::with_capacity(1 << 16, file),
            at: 0,
            size,
        })
    }

    fn go_to(&mut self, place: u64) -> Result<()> {
        if place != self.at {
            let step = place.cast_signed() - self.at.cast_signed();
            self.file.seek_relative(step).map_err(Problem::refused)?;
            self.at = place;
        }
        Ok(())
    }

    pub(super) fn read(&mut self, start: u64, end: u64) -> Result<Vec<u8>> {
        self.go_to(start)?;
        let size = usize::try_from(end.saturating_sub(start)).map_err(Problem::refused)?;
        let mut bytes = vec![0; size];
        self.file.read_exact(&mut bytes).map_err(Problem::refused)?;
        self.at = end;
        Ok(bytes)
    }
}

/// A file that gets its name once all of it is there.
struct Part {
    path: PathBuf,
    /// What it is called until then.
    draft: PathBuf,
    out: Option<Box<dyn Finish>>,
    last: u8,
    is_done: bool,
}

trait Finish: Write {
    fn finish(self: Box<Self>) -> std::io::Result<File>;
}

impl Finish for BufWriter<File> {
    fn finish(self: Box<Self>) -> std::io::Result<File> {
        self.into_inner()
            .map_err(std::io::IntoInnerError::into_error)
    }
}

impl Finish for GzEncoder<BufWriter<File>> {
    fn finish(self: Box<Self>) -> std::io::Result<File> {
        Box::new(GzEncoder::finish(*self)?).finish()
    }
}

fn is_packed(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ending| ending.eq_ignore_ascii_case("gz"))
}

impl Part {
    fn create(path: PathBuf) -> Result<Self> {
        let mut name = path.file_name().map_or_default(ToOwned::to_owned);
        name.push(".part");
        let draft = path.with_file_name(name);
        let mut options = File::options();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let file = options
            .open(&draft)
            .map_err(|error| trouble(&draft, error))?;
        let plain = BufWriter::with_capacity(1 << 18, file);
        let out: Box<dyn Finish> = if is_packed(&path) {
            Box::new(GzEncoder::new(plain, Compression::default()))
        } else {
            Box::new(plain)
        };
        Ok(Self {
            path,
            draft,
            out: Some(out),
            last: b'\n',
            is_done: false,
        })
    }

    fn write(&mut self, bytes: &[u8]) -> Result<()> {
        if let (Some(out), Some(last)) = (&mut self.out, bytes.last()) {
            out.write_all(bytes)
                .map_err(|error| trouble(&self.draft, error))?;
            self.last = *last;
        }
        Ok(())
    }

    /// Ends the line, when something stands on it.
    fn end_line(&mut self) -> Result<()> {
        if self.last == b'\n' {
            Ok(())
        } else {
            self.write(b"\n")
        }
    }

    fn close(&mut self) -> Result<()> {
        if let Some(out) = self.out.take() {
            let file = out.finish().map_err(|error| trouble(&self.draft, error))?;
            file.sync_all()
                .map_err(|error| trouble(&self.draft, error))?;
        }
        Ok(())
    }

    fn name(&mut self) -> Result<u64> {
        let size = std::fs::metadata(&self.draft).map_or(0, |about| about.len());
        std::fs::rename(&self.draft, &self.path).map_err(|error| trouble(&self.path, error))?;
        self.is_done = true;
        Ok(size)
    }
}

impl Drop for Part {
    fn drop(&mut self) {
        self.out = None;
        if !self.is_done {
            let _ = std::fs::remove_file(&self.draft);
        }
    }
}

/// What stands in the new file in place of a piece of the old one.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum What {
    /// A block of a table, with some of its rows.
    Block {
        held: usize,
    },
    /// The rows of a table that are new, behind what is there of it.
    Added {
        held: usize,
    },
    Text(Vec<u8>),
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Splice {
    start: u64,
    end: u64,
    what: What,
}

/// What was written.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Saved {
    pub bytes: u64,
    pub rows: u64,
}

struct Writer<'a> {
    changes: &'a Changes<'a>,
    source: Source,
    part: Part,
    job: &'a Job,
}

impl Writer<'_> {
    fn copy(&mut self, end: u64) -> Result<()> {
        while self.source.at < end {
            self.job.check()?;
            let next = end.min(self.source.at + PIECE);
            let piece = self.source.read(self.source.at, next)?;
            self.part.write(&piece)?;
            self.job.add_bytes(piece.len() as u64);
        }
        Ok(())
    }

    /// Writes a block again, without the rows that are gone and with new values in those that changed.
    fn rewrite(&mut self, held: &Held, start: u64) -> Result<()> {
        let Some(block) = self.changes.block(held, start)? else {
            return Err(Problem::refused("The copy lost a part of the file"));
        };
        let written = &self.changes.content.forms[block.form];
        let fates = self.changes.fates(held, block.first, block.last)?;
        // The start of the statement waits for the first row that stays. Without one there is no statement.
        let mut opening = None;
        let mut before = block.start;
        let mut next = block.first;
        while next <= block.last {
            self.job.check()?;
            let places = self.changes.places(held, next, block.last)?;
            let Some(last) = places.last() else {
                return Err(Problem::refused("The copy lost the place of a row"));
            };
            next = last.id + 1;
            for spot in places {
                let mut gap = self.source.read(before, spot.start)?;
                let raw = self.source.read(spot.start, spot.end)?;
                before = spot.end;
                if spot.id == block.first {
                    let start = std::mem::take(&mut gap);
                    if written.is_copy {
                        self.part.write(&start)?;
                    } else {
                        opening = Some(start);
                    }
                }
                let fate = fates.binary_search_by_key(&spot.id, |(id, _)| *id);
                let row = match fate.map(|place| fates[place].1) {
                    Ok(Fate::Removed) => continue,
                    Ok(Fate::Changed) => self.changes.changed(held, spot, &raw, written)?.0,
                    Err(_) => raw,
                };
                self.part.write(&opening.take().unwrap_or(gap))?;
                self.part.write(&row)?;
            }
        }
        let tail = self.source.read(before, block.end)?;
        if opening.is_none() {
            self.part.write(&tail)?;
        }
        self.job.add_bytes(block.end - block.start);
        Ok(())
    }

    /// Writes the rows that are new.
    fn add(&mut self, held: &Held) -> Result<()> {
        let back = self.source.at;
        let last = match self.changes.last_block(held)? {
            Some(start) => self.changes.block(held, start)?,
            None => None,
        };
        let engine = self.changes.dump.engine;
        let columns: Vec<usize> = (0..held.table().columns.len())
            .filter(|place| !held.table().columns[*place].generated)
            .collect();
        let usual_form = last
            .as_ref()
            .map(|block| &self.changes.content.forms[block.form]);
        let is_whole =
            usual_form.is_some_and(|form| columns.iter().all(|place| form.columns.contains(place)));
        let mut opening = Vec::new();
        let mut form = Form {
            columns,
            writing: usual(engine),
            is_copy: false,
        };
        if let (Some(form_of_last), Some(block)) = (usual_form, &last) {
            if form_of_last.is_copy && !is_whole {
                return Err(Problem::refused(format!(
                    "{}: its rows in the file leave out a column, so none can be added",
                    held.table().name
                )));
            }
            form.writing = form_of_last.writing;
            if is_whole {
                form = form_of_last.clone();
                if !form.is_copy {
                    let spot = self.changes.places(held, block.first, block.first)?[0];
                    opening = self.source.read(block.start, spot.start)?;
                }
            }
        }
        if opening.is_empty() && !form.is_copy {
            opening = own_head(engine, held, &form);
        }
        if !form.is_copy {
            self.part.end_line()?;
        }
        let mut length = 0;
        let mut after = held.loaded;
        loop {
            self.job.check()?;
            let ids = self.changes.added(held, after)?;
            let Some(last) = ids.last() else {
                break;
            };
            after = *last;
            for id in ids {
                let row = self.changes.added_row(held, id, &form)?;
                if form.is_copy {
                    self.part.write(&row)?;
                    continue;
                }
                if length > 0 && length + row.len() > LONGEST_INSERT {
                    self.part.write(b";\n")?;
                    length = 0;
                }
                self.part.write(if length == 0 { &opening } else { b"," })?;
                self.part.write(&row)?;
                length += row.len();
            }
        }
        if length > 0 {
            self.part.write(b";\n")?;
        }
        self.source.go_to(back)
    }
}

/// The start of an `INSERT` for a table of which the file shows none.
fn own_head(engine: Engine, held: &Held, form: &Form) -> Vec<u8> {
    let table = held.table();
    let dialect = crate::sql::quote::Dialect::new(engine, false);
    let names: Vec<String> = form
        .columns
        .iter()
        .map(|place| dialect.name(&table.columns[*place].name))
        .collect();
    let overriding = if table
        .columns
        .iter()
        .any(|column| column.extra == "identity")
    {
        " OVERRIDING SYSTEM VALUE"
    } else {
        ""
    };
    format!(
        "INSERT INTO {} ({}){overriding} VALUES ",
        qualified(engine, held),
        names.join(", ")
    )
    .into_bytes()
}

impl Dump {
    /// Writes the dump with all changes to another file.
    pub fn save(&self, path: PathBuf, job: &Job) -> Result<Saved> {
        let same = |one: &Path| one.canonicalize().ok();
        if same(&path).is_some() && same(&path) == same(&self.path) {
            return Err(Problem::refused(
                "The file that was opened stays as it is. Choose another name",
            ));
        }
        if path
            .extension()
            .is_some_and(|ending| ending.eq_ignore_ascii_case("zip"))
        {
            return Err(Problem::refused("Only .sql and .sql.gz can be written"));
        }
        let revision = self.revision();
        let connection = self.connection()?;
        let changes = Changes::new(self, &connection)?;
        let source = Source::new(self.open_source()?)?;
        job.expect(source.size * 2);
        let splices = self.splices(&changes, &source)?;
        let mut writer = Writer {
            changes: &changes,
            source,
            part: Part::create(path)?,
            job,
        };
        for splice in splices {
            // A statement inside of one that is left out goes with it.
            if splice.start < writer.source.at {
                continue;
            }
            writer.copy(splice.start)?;
            match splice.what {
                What::Block { held } => {
                    writer.rewrite(&changes.content.tables[held], splice.start)?;
                }
                What::Added { held } => writer.add(&changes.content.tables[held])?,
                What::Text(text) => {
                    writer.part.write(&text)?;
                    writer.source.go_to(splice.end)?;
                }
            }
        }
        writer.copy(writer.source.size)?;
        self.append(&mut writer)?;
        writer.part.close()?;
        let rows = check(
            &writer.part.draft,
            is_packed(&writer.part.path),
            &changes,
            job,
        )?;
        let bytes = writer.part.name()?;
        self.saved_at(revision);
        Ok(Saved { bytes, rows })
    }

    /// Everything that differs, in the order of the file.
    fn splices(&self, changes: &Changes<'_>, source: &Source) -> Result<Vec<Splice>> {
        let mut splices = Vec::new();
        let cut = |start: u64, end: u64| Splice {
            start,
            end,
            what: What::Text(Vec::new()),
        };
        for held in changes
            .content
            .tables
            .iter()
            .filter(|held| held.added.is_none())
        {
            if held.is_left_out {
                splices.extend(held.statements.iter().map(|(start, end)| cut(*start, *end)));
                for (start, end, form) in changes.blocks(held)? {
                    // The line that ends the rows goes too.
                    let is_copy = changes.content.forms[form].is_copy;
                    let end = if is_copy { self.end_of_copy(end)? } else { end };
                    splices.push(cut(start, end));
                }
                continue;
            }
            if held.is_dropped {
                continue;
            }
            for start in changes.touched_blocks(held)? {
                splices.push(Splice {
                    start,
                    end: start,
                    what: What::Block { held: held.number },
                });
            }
            if !changes.added(held, held.loaded)?.is_empty() {
                let last = match changes.last_block(held)? {
                    Some(start) => changes.block(held, start)?,
                    None => None,
                };
                let end = last.map_or(held.end, |block| block.end);
                splices.push(Splice {
                    start: end,
                    end,
                    what: What::Added { held: held.number },
                });
            }
            splices.extend(self.counters(changes, held)?);
        }
        splices.sort();
        debug_assert!(splices.iter().all(|splice| splice.end <= source.size));
        Ok(splices)
    }

    fn end_of_copy(&self, at: u64) -> Result<u64> {
        let mut source = Source::new(self.open_source()?)?;
        let end = source.size.min(at + 4);
        let line = source.read(at, end)?;
        let length = line
            .iter()
            .position(|byte| *byte == b'\n')
            .map_or(line.len(), |place| place + 1);
        Ok(at + length as u64)
    }

    /// Sequences that would give a number that a new row has already.
    fn counters(&self, changes: &Changes<'_>, held: &Held) -> Result<Vec<Splice>> {
        let mut splices = Vec::new();
        for (place, sequence) in &held.definition.sequences {
            let all = &changes.content.counters;
            let bare = |name: &str| name.rsplit('.').next().map(str::to_owned);
            let counter = all
                .iter()
                .find(|one| one.sequence == *sequence)
                .or_else(|| all.iter().find(|one| bare(&one.sequence) == bare(sequence)));
            let Some(counter) = counter else {
                continue;
            };
            let Some(highest) = changes.highest(held, *place)? else {
                continue;
            };
            let mut source = Source::new(self.open_source()?)?;
            let digits = source.read(counter.start, counter.end)?;
            let now: i64 = String::from_utf8_lossy(&digits).parse().unwrap_or(i64::MAX);
            let rest = source.read(counter.end, source.size.min(counter.end + 8))?;
            // With `false` the number itself comes next.
            let is_next = String::from_utf8_lossy(&rest)
                .replace([' ', ','], "")
                .starts_with('f');
            let wanted = if is_next {
                highest.saturating_add(1)
            } else {
                highest
            };
            if wanted > now {
                splices.push(Splice {
                    start: counter.start,
                    end: counter.end,
                    what: What::Text(wanted.to_string().into_bytes()),
                });
            }
        }
        Ok(splices)
    }

    /// Tables that are new go to the end.
    fn append(&self, writer: &mut Writer<'_>) -> Result<()> {
        let content = &writer.changes.content;
        let dialect = crate::sql::quote::Dialect::new(self.engine, false);
        for held in &content.tables {
            let Some(text) = held.added.as_ref().filter(|_| !held.is_dropped) else {
                continue;
            };
            writer.part.end_line()?;
            let schema = dialect.name(&held.table().schema);
            let place = match self.engine {
                Engine::Postgres => format!("SET search_path = {schema};\n"),
                Engine::MySql | Engine::MariaDb if held.table().schema != content.last_schema => {
                    format!("USE {schema};\n")
                }
                _ => String::new(),
            };
            writer
                .part
                .write(format!("\n{place}{text};\n").as_bytes())?;
            if !writer.changes.added(held, 0)?.is_empty() {
                writer.add(held)?;
            }
            if self.engine.is_mysql() && !place.is_empty() && !content.last_schema.is_empty() {
                let back = format!("USE {};\n", dialect.name(&content.last_schema));
                writer.part.write(back.as_bytes())?;
            }
        }
        Ok(())
    }
}

/// Counts the rows of a file.
struct Count<'a> {
    tables: Vec<Definition>,
    rows: HashMap<(String, String), u64>,
    job: &'a Job,
    seen: u64,
}

impl Count<'_> {
    fn place(&self, schema: &str, name: &str) -> Option<usize> {
        self.tables
            .iter()
            .rposition(|one| one.table.schema == schema && one.table.name == name)
    }
}

impl Visitor for Count<'_> {
    fn table(&mut self, definition: Definition, _: u64, _: u64) -> Result<()> {
        if self
            .place(&definition.table.schema, &definition.table.name)
            .is_none()
        {
            self.tables.push(definition);
        }
        Ok(())
    }

    fn later(&mut self, _: &str, _: &str, _: Later) -> Result<()> {
        Ok(())
    }

    fn other(&mut self, kind: &str, schema: &str, name: &str) -> Result<()> {
        let key = (schema.to_owned(), name.to_owned());
        if kind == "view" && !self.rows.contains_key(&key) {
            self.dropped(schema, name)?;
        }
        Ok(())
    }

    fn find(&self, schema: &str, name: &str) -> Option<&Table> {
        self.place(schema, name)
            .map(|place| &self.tables[place].table)
    }

    fn row(
        &mut self,
        schema: &str,
        name: &str,
        _: &[usize],
        _: Vec<Stored>,
        _: (u64, u64),
    ) -> Result<()> {
        let key = (schema.to_owned(), name.to_owned());
        *self.rows.entry(key).or_default() += 1;
        Ok(())
    }

    fn end_of_rows(&mut self, _: &str, _: &str, _: Block) -> Result<()> {
        Ok(())
    }

    fn concerns(&mut self, _: &str, _: &str, _: u64, _: u64) -> Result<()> {
        Ok(())
    }

    fn dropped(&mut self, schema: &str, name: &str) -> Result<()> {
        if let Some(place) = self.place(schema, name) {
            self.tables.remove(place);
            self.rows.remove(&(schema.to_owned(), name.to_owned()));
        }
        Ok(())
    }

    fn counter(&mut self, _: String, _: u64, _: u64) -> Result<()> {
        Ok(())
    }

    fn remark(&mut self, _: String) -> Result<()> {
        Ok(())
    }

    fn progress(&mut self, place: u64) -> Result<()> {
        self.job.check()?;
        self.job.add_bytes(place.saturating_sub(self.seen));
        self.seen = self.seen.max(place);
        Ok(())
    }
}

/// Reads what was written once more, and compares it with the copy.
fn check(path: &Path, is_packed: bool, changes: &Changes<'_>, job: &Job) -> Result<u64> {
    let file = File::open(path).map_err(|error| trouble(path, error))?;
    let file = BufReader::with_capacity(1 << 18, file);
    let input: Box<dyn Read> = if is_packed {
        Box::new(MultiGzDecoder::new(file))
    } else {
        Box::new(file)
    };
    let mut count = Count {
        tables: Vec::new(),
        rows: HashMap::new(),
        job,
        seen: 0,
    };
    let engine = changes.dump.engine;
    let schema = &changes.content.first_schema;
    Script::new(input, engine, schema).read(&mut count)?;
    let mut all = 0;
    for held in changes
        .content
        .tables
        .iter()
        .filter(|held| !held.is_dropped)
    {
        let table = held.table();
        let key = (table.schema.clone(), table.name.clone());
        let written = count.rows.get(&key).copied().unwrap_or(0);
        let wanted = changes.count(held)?;
        if written != wanted || count.place(&key.0, &key.1).is_none() {
            return Err(Problem::refused(format!(
                "{}: {written} rows were written in place of {wanted}, so nothing was saved",
                table.name
            )));
        }
        all += written;
    }
    Ok(all)
}
