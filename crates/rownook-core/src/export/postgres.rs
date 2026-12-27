//! A schema of `PostgreSQL` as statements. The server has no statement that shows how something was made, so the pieces
//! are put together here from what its catalogue says.

use super::{Options, Output, Report, rows};
use crate::catalog::postgres::{Making, making};
use crate::catalog::{Table, TableKind};
use crate::job::Job;
use crate::session::{Result, Session};
use crate::wire::printable;

type Row = Vec<Option<String>>;

/// Something that belongs to an extension comes with it.
fn is_own(class: &str, id: &str) -> String {
    format!(
        "NOT EXISTS (SELECT 1 FROM pg_catalog.pg_depend e WHERE e.classid = 'pg_catalog.{class}'::pg_catalog.regclass AND e.objid = {id} AND e.deptype = 'e')"
    )
}

fn text(row: &Row, at: usize) -> &str {
    row.get(at).and_then(Option::as_deref).unwrap_or_default()
}

/// A name without the quotes that the server puts around it where they are needed.
fn bare(name: &str) -> String {
    name.strip_prefix('"')
        .and_then(|name| name.strip_suffix('"'))
        .map_or_else(|| name.to_owned(), |name| name.replace("\"\"", "\""))
}

struct Routine {
    signature: String,
    create: String,
    /// It takes or returns the rows of a table, which has to be there first.
    is_late: bool,
}

struct Type {
    /// The word after `CREATE`.
    word: &'static str,
    name: String,
    create: String,
}

struct Sequence {
    name: String,
    options: String,
    /// The table and column it counts for.
    owner: Option<(String, String)>,
    is_identity: bool,
    value: String,
}

struct Schema {
    name: String,
    tables: Vec<(Table, Making)>,
    views: Vec<(Table, Making)>,
    routines: Vec<Routine>,
    types: Vec<Type>,
    sequences: Vec<Sequence>,
    extensions: Vec<String>,
}

async fn types(session: &Session, place: &str, report: &mut Report) -> Result<Vec<Type>> {
    let own = is_own("pg_type", "t.oid");
    let found = session
        .texts(&format!(
            "SELECT t.typtype, pg_catalog.quote_ident(t.typname), CASE t.typtype WHEN 'e' THEN (SELECT 'ENUM (' || COALESCE(pg_catalog.string_agg(pg_catalog.quote_literal(e.enumlabel), ', ' ORDER BY e.enumsortorder), '') || ')' FROM pg_catalog.pg_enum e WHERE e.enumtypid = t.oid) WHEN 'c' THEN (SELECT '(' || COALESCE(pg_catalog.string_agg(pg_catalog.quote_ident(a.attname) || ' ' || pg_catalog.format_type(a.atttypid, a.atttypmod), ', ' ORDER BY a.attnum), '') || ')' FROM pg_catalog.pg_attribute a WHERE a.attrelid = t.typrelid AND a.attnum > 0 AND NOT a.attisdropped) WHEN 'd' THEN pg_catalog.format_type(t.typbasetype, t.typtypmod) || COALESCE((SELECT ' COLLATE ' || t.typcollation::pg_catalog.regcollation::text FROM pg_catalog.pg_type b WHERE b.oid = t.typbasetype AND b.typcollation <> t.typcollation), '') || COALESCE(' DEFAULT ' || t.typdefault, '') || CASE WHEN t.typnotnull THEN ' NOT NULL' ELSE '' END || COALESCE((SELECT pg_catalog.string_agg(' CONSTRAINT ' || pg_catalog.quote_ident(o.conname) || ' ' || pg_catalog.pg_get_constraintdef(o.oid, true), '' ORDER BY o.conname) FROM pg_catalog.pg_constraint o WHERE o.contypid = t.oid AND o.contype = 'c'), '') END FROM pg_catalog.pg_type t JOIN pg_catalog.pg_namespace n ON n.oid = t.typnamespace LEFT JOIN pg_catalog.pg_class c ON c.oid = t.typrelid WHERE n.nspname = {place} AND (t.typtype IN ('e', 'd', 'r') OR t.typtype = 'c' AND c.relkind = 'c') AND {own} ORDER BY t.oid"
        ))
        .await?;
    let mut types = Vec::new();
    for row in found {
        let name = text(&row, 1).to_owned();
        if text(&row, 0) == "r" {
            report
                .left_out
                .push(format!("{}: a type of ranges", bare(&name)));
            continue;
        }
        let word = if text(&row, 0) == "d" {
            "DOMAIN"
        } else {
            "TYPE"
        };
        types.push(Type {
            word,
            create: format!("CREATE {word} {name} AS {}", text(&row, 2)),
            name,
        });
    }
    Ok(types)
}

async fn routines(
    session: &Session,
    schema: &str,
    place: &str,
    report: &mut Report,
) -> Result<Vec<Routine>> {
    let own = is_own("pg_proc", "p.oid");
    let found = session
        .texts(&format!(
            "SELECT p.prokind, p.oid::pg_catalog.regprocedure::text, CASE WHEN p.prokind <> 'a' THEN pg_catalog.pg_get_functiondef(p.oid) END, EXISTS (SELECT 1 FROM pg_catalog.pg_depend d LEFT JOIN pg_catalog.pg_type t ON t.oid = d.refobjid AND d.refclassid = 'pg_catalog.pg_type'::pg_catalog.regclass LEFT JOIN pg_catalog.pg_class c ON c.oid = t.typrelid WHERE d.classid = 'pg_catalog.pg_proc'::pg_catalog.regclass AND d.objid = p.oid AND (d.refclassid = 'pg_catalog.pg_class'::pg_catalog.regclass OR c.relkind <> 'c')) FROM pg_catalog.pg_proc p JOIN pg_catalog.pg_namespace n ON n.oid = p.pronamespace WHERE n.nspname = {place} AND {own} ORDER BY p.oid"
        ))
        .await?;
    let quoted = session
        .texts(&format!("SELECT pg_catalog.quote_ident({place})"))
        .await?;
    let prefix = format!("{}.", quoted.first().map_or(schema, |row| text(row, 0)));
    let mut routines = Vec::new();
    for row in found {
        let signature = text(&row, 1).to_owned();
        if text(&row, 0) == "a" {
            report.left_out.push(format!("{signature}: an aggregate"));
            continue;
        }
        routines.push(Routine {
            // Only the name itself carries its schema.
            create: text(&row, 2).trim_end().replacen(&prefix, "", 1),
            is_late: text(&row, 3) == "true",
            signature,
        });
    }
    Ok(routines)
}

async fn sequences(session: &Session, place: &str) -> Result<Vec<Sequence>> {
    let own = is_own("pg_class", "s.oid");
    let found = session
        .texts(&format!(
            "SELECT s.relname, pg_catalog.format_type(q.seqtypid, NULL), q.seqincrement, q.seqmin, q.seqmax, q.seqstart, q.seqcache, q.seqcycle, o.relname, a.attname, d.deptype FROM pg_catalog.pg_sequence q JOIN pg_catalog.pg_class s ON s.oid = q.seqrelid JOIN pg_catalog.pg_namespace n ON n.oid = s.relnamespace LEFT JOIN pg_catalog.pg_depend d ON d.classid = 'pg_catalog.pg_class'::pg_catalog.regclass AND d.objid = s.oid AND d.refclassid = 'pg_catalog.pg_class'::pg_catalog.regclass AND d.refobjsubid > 0 AND d.deptype IN ('a', 'i') LEFT JOIN pg_catalog.pg_class o ON o.oid = d.refobjid LEFT JOIN pg_catalog.pg_attribute a ON a.attrelid = d.refobjid AND a.attnum = d.refobjsubid WHERE n.nspname = {place} AND {own} ORDER BY s.relname"
        ))
        .await?;
    let dialect = session.dialect();
    let mut sequences = Vec::new();
    for row in found {
        let name = dialect.name(text(&row, 0));
        let is_identity = text(&row, 10) == "i";
        let parts = [
            ("INCREMENT BY", 2),
            ("MINVALUE", 3),
            ("MAXVALUE", 4),
            ("START WITH", 5),
            ("CACHE", 6),
        ];
        let mut options: Vec<String> = parts
            .iter()
            .map(|(word, at)| format!("{word} {}", text(&row, *at)))
            .collect();
        options.push(
            if text(&row, 7) == "true" {
                "CYCLE"
            } else {
                "NO CYCLE"
            }
            .to_owned(),
        );
        let options = if is_identity {
            let options: Vec<String> = options.iter().map(|part| format!("SET {part}")).collect();
            options.join(" ")
        } else {
            format!("AS {} {}", text(&row, 1), options.join(" "))
        };
        let state = session
            .texts(&format!("SELECT last_value, is_called FROM {name}"))
            .await?;
        let state = state.into_iter().next().unwrap_or_default();
        sequences.push(Sequence {
            options,
            owner: row[8].clone().zip(row[9].clone()),
            is_identity,
            value: format!("{}, {}", text(&state, 0), text(&state, 1)),
            name,
        });
    }
    Ok(sequences)
}

/// Views after those that they look at.
async fn in_order(
    session: &Session,
    place: &str,
    mut views: Vec<(Table, Making)>,
) -> Result<Vec<(Table, Making)>> {
    let pairs = session
        .texts(&format!(
            "SELECT DISTINCT c.relname, o.relname FROM pg_catalog.pg_depend d JOIN pg_catalog.pg_rewrite r ON r.oid = d.objid JOIN pg_catalog.pg_class c ON c.oid = r.ev_class JOIN pg_catalog.pg_class o ON o.oid = d.refobjid JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace AND n.oid = o.relnamespace WHERE d.classid = 'pg_catalog.pg_rewrite'::pg_catalog.regclass AND d.refclassid = 'pg_catalog.pg_class'::pg_catalog.regclass AND o.relkind IN ('v', 'm') AND c.oid <> o.oid AND n.nspname = {place}"
        ))
        .await?;
    let mut ordered = Vec::new();
    while !views.is_empty() {
        let free = views.iter().position(|(view, _)| {
            !pairs.iter().any(|pair| {
                text(pair, 0) == view.name
                    && views.iter().any(|(other, _)| text(pair, 1) == other.name)
            })
        });
        ordered.push(views.remove(free.unwrap_or(0)));
    }
    Ok(ordered)
}

async fn read(
    session: &Session,
    schema: &str,
    names: &[String],
    options: &Options,
    report: &mut Report,
    job: &Job,
) -> Result<Schema> {
    let dialect = session.dialect();
    let place = dialect.text(schema)?;
    let mut tables: Vec<(Table, Making)> = Vec::new();
    let mut views = Vec::new();
    for name in names {
        job.check()?;
        let table = session.table(schema, name).await?;
        let made = making(session, &table).await?;
        if table.storage == "foreign" {
            report
                .left_out
                .push(format!("{name}: a table on another server"));
            continue;
        }
        for missing in &made.missing {
            report.left_out.push(format!("{name}: {missing}"));
        }
        if table.kind == TableKind::View {
            views.push((table, made));
        } else {
            tables.push((table, made));
        }
    }
    // A part of a table comes after the whole, and not without it.
    let mut ordered: Vec<(Table, Making)> = Vec::new();
    while !tables.is_empty() {
        let free = tables.iter().position(|(_, made)| {
            made.partition_of
                .as_deref()
                .is_none_or(|parent| ordered.iter().any(|(table, _)| table.name == bare(parent)))
        });
        let Some(free) = free else {
            break;
        };
        ordered.push(tables.remove(free));
    }
    for (table, made) in &tables {
        let parent = made.partition_of.as_deref().map_or_default(bare);
        report.left_out.push(format!(
            "{}: a part of {parent}, which is not in the file",
            table.name
        ));
    }
    let mut found = Schema {
        name: schema.to_owned(),
        views: in_order(session, &place, views).await?,
        tables: ordered,
        routines: Vec::new(),
        types: types(session, &place, report).await?,
        sequences: sequences(session, &place).await?,
        extensions: Vec::new(),
    };
    if options.routines {
        found.routines = routines(session, schema, &place, report).await?;
        let extensions = session
            .texts(&format!(
                "SELECT pg_catalog.quote_ident(e.extname) FROM pg_catalog.pg_extension e JOIN pg_catalog.pg_namespace n ON n.oid = e.extnamespace WHERE n.nspname = {place} ORDER BY e.oid"
            ))
            .await?;
        found.extensions = extensions.into_iter().flatten().flatten().collect();
    }
    found.keep_what_is_used(options.routines);
    Ok(found)
}

impl Schema {
    fn has(&self, name: &str) -> bool {
        self.tables.iter().any(|(table, _)| table.name == name)
    }

    /// Leaves out the types and sequences that belong to tables which are not wanted.
    fn keep_what_is_used(&mut self, everything: bool) {
        let columns: Vec<(String, String)> = self
            .tables
            .iter()
            .flat_map(|(table, _)| &table.columns)
            .map(|column| {
                let whole = column.type_name.trim_end_matches("[]").to_owned();
                (whole, column.default.clone().unwrap_or_default())
            })
            .collect();
        if !everything {
            self.types
                .retain(|one| columns.iter().any(|(name, _)| *name == one.name));
        }
        let mut sequences = std::mem::take(&mut self.sequences);
        sequences.retain(|sequence| {
            if let Some((table, _)) = &sequence.owner {
                return self.has(table);
            }
            let name = bare(&sequence.name);
            everything || columns.iter().any(|(_, default)| default.contains(&name))
        });
        self.sequences = sequences;
    }

    /// Removes what is there, all tables at once because they can refer to each other.
    fn removal(&self, session: &Session) -> Vec<String> {
        let dialect = session.dialect();
        let of = |word: &str, list: Option<String>| {
            list.map(|list| format!("DROP {word} IF EXISTS {list}"))
        };
        let views = |is_kept: bool| {
            list(
                self.views
                    .iter()
                    .filter(|(view, _)| (view.storage == "materialized") == is_kept)
                    .map(|(view, _)| dialect.name(&view.name)),
            )
        };
        let tables = list(self.tables.iter().map(|(one, _)| dialect.name(&one.name)));
        let sequences = self
            .sequences
            .iter()
            .filter(|sequence| sequence.owner.is_none());
        let mut all = Vec::new();
        all.extend(of("MATERIALIZED VIEW", views(true)));
        all.extend(of("VIEW", views(false)));
        // Those that take a row of a table hold it, and a table holds those that its defaults call.
        let routines = |is_late: bool| {
            self.routines
                .iter()
                .filter(move |routine| routine.is_late == is_late)
                .filter_map(move |routine| of("ROUTINE", Some(routine.signature.clone())))
        };
        all.extend(routines(true));
        all.extend(of("TABLE", tables));
        all.extend(of(
            "SEQUENCE",
            list(sequences.map(|sequence| sequence.name.clone())),
        ));
        all.extend(routines(false));
        for one in self.types.iter().rev() {
            all.extend(of(one.word, Some(one.name.clone())));
        }
        all
    }

    async fn write_start(
        &self,
        session: &Session,
        options: &Options,
        out: &mut Output,
    ) -> Result<()> {
        let mut all = Vec::new();
        for name in &self.extensions {
            all.push(format!("CREATE EXTENSION IF NOT EXISTS {name}"));
        }
        if options.replace {
            all.extend(self.removal(session));
        }
        all.extend(self.types.iter().map(|one| one.create.clone()));
        for sequence in self.sequences.iter().filter(|one| !one.is_identity) {
            all.push(format!(
                "CREATE SEQUENCE {} {}",
                sequence.name, sequence.options
            ));
        }
        let routines = |is_late: bool| {
            self.routines
                .iter()
                .filter(move |routine| routine.is_late == is_late)
                .map(|routine| routine.create.clone())
        };
        all.extend(routines(false));
        all.extend(self.tables.iter().map(|(_, made)| made.table.clone()));
        all.extend(routines(true));
        let dialect = session.dialect();
        for sequence in &self.sequences {
            if let Some((table, column)) = &sequence.owner {
                let (table, column) = (dialect.name(table), dialect.name(column));
                all.push(if sequence.is_identity {
                    format!(
                        "ALTER TABLE {table} ALTER COLUMN {column} {}",
                        sequence.options
                    )
                } else {
                    format!("ALTER SEQUENCE {} OWNED BY {table}.{column}", sequence.name)
                });
            }
        }
        write(out, all).await
    }

    async fn write_counters(&self, session: &Session, out: &mut Output) -> Result<()> {
        let dialect = session.dialect();
        let mut all = Vec::new();
        for sequence in &self.sequences {
            let place = match &sequence.owner {
                Some((table, column)) if sequence.is_identity => format!(
                    "pg_catalog.pg_get_serial_sequence({}, {})",
                    dialect.text(&dialect.name(table))?,
                    dialect.text(column)?
                ),
                _ => dialect.text(&sequence.name)?,
            };
            all.push(format!(
                "SELECT pg_catalog.setval({place}, {})",
                sequence.value
            ));
        }
        write(out, all).await
    }

    async fn write_end(&self, out: &mut Output) -> Result<()> {
        let making = || self.tables.iter().map(|(_, made)| made);
        let mut all: Vec<String> = making().flat_map(|made| made.after.clone()).collect();
        all.extend(making().flat_map(|made| made.relations.clone()));
        for (_, made) in &self.views {
            all.push(made.table.clone());
            all.extend(made.after.clone());
        }
        all.extend(making().flat_map(|made| made.triggers.clone()));
        all.extend(
            self.views
                .iter()
                .flat_map(|(_, made)| made.triggers.clone()),
        );
        write(out, all).await
    }
}

fn list(names: impl Iterator<Item = String>) -> Option<String> {
    let names: Vec<String> = names.collect();
    (!names.is_empty()).then(|| names.join(", "))
}

async fn write(out: &mut Output, statements: Vec<String>) -> Result<()> {
    for statement in statements {
        out.write(format!("{statement};\n").as_bytes()).await?;
    }
    out.write(b"\n").await
}

pub(super) async fn sql(
    session: &Session,
    schema: &str,
    names: &[String],
    options: &Options,
    mut out: Output,
    job: &Job,
) -> Result<Report> {
    let dialect = session.dialect();
    // Then the server leaves out this schema in front of a name, and the file fits into any other.
    session
        .execute(&format!("SET search_path TO {}", dialect.name(schema)))
        .await?;
    session
        .execute("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .await?;
    let mut report = Report::default();
    let found = read(session, schema, names, options, &mut report, job).await?;
    let head = format!(
        "-- rownook, PostgreSQL {}, {}\nSET client_encoding = 'UTF8';\nSET standard_conforming_strings = on;\nSET check_function_bodies = false;\nBEGIN;\n",
        session.server().version,
        printable(&found.name)
    );
    out.write(head.as_bytes()).await?;
    if options.has_structure() {
        found.write_start(session, options, &mut out).await?;
    }
    job.expect(
        found
            .tables
            .iter()
            .filter_map(|(table, _)| table.rows)
            .sum(),
    );
    if options.has_data() {
        for (table, made) in &found.tables {
            // The rows of a part come with those of the whole.
            if made.partition_of.is_none() {
                report.rows += rows(session, table, &mut out, job).await?;
            }
        }
        found.write_counters(session, &mut out).await?;
    }
    if options.has_structure() {
        found.write_end(&mut out).await?;
        report.views = found.views.len();
    }
    report.tables = found.tables.len();
    let end = format!(
        "COMMIT;\n-- complete: {} tables, {} rows\n",
        report.tables, report.rows
    );
    out.write(end.as_bytes()).await?;
    session.execute("COMMIT").await?;
    report.bytes = out.finish().await?;
    Ok(report)
}
