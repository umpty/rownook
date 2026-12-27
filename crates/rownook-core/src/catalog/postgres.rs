use super::{Entry, Key, Relation, Table, TableColumn, TableKind, Trigger, missing};
use crate::session::{Result, Session};
use crate::sql::quote::Dialect;
use crate::wire::postgres::kind_of;

type Row = Vec<Option<String>>;

fn text(row: &mut Row, at: usize) -> String {
    row.get_mut(at).and_then(Option::take).unwrap_or_default()
}

fn number(row: &Row, at: usize) -> Option<u64> {
    row.get(at)?.as_deref()?.parse().ok()
}

fn is_true(row: &Row, at: usize) -> bool {
    row.get(at).and_then(Option::as_deref) == Some("true")
}

/// The words of a list that the server printed one per line.
fn list(row: &mut Row, at: usize) -> Vec<String> {
    let text = text(row, at);
    if text.is_empty() {
        return Vec::new();
    }
    serde_json::from_str(&text).unwrap_or_default()
}

pub(super) async fn schemas(session: &Session) -> Result<Vec<String>> {
    let rows = session
        .texts(
            "SELECT nspname FROM pg_catalog.pg_namespace WHERE nspname !~ '^pg_(toast|temp)' AND pg_catalog.has_schema_privilege(oid, 'USAGE') ORDER BY nspname",
        )
        .await?;
    Ok(rows.into_iter().map(|mut row| text(&mut row, 0)).collect())
}

fn table_kind(letter: &str) -> TableKind {
    match letter {
        "v" | "m" => TableKind::View,
        _ => TableKind::Table,
    }
}

pub(super) async fn tables(session: &Session, schema: &str) -> Result<Vec<Entry>> {
    // The size comes from what was counted before. Asking for the real one waits for whoever locks a table.
    let rows = session
        .texts(&format!(
            "SELECT c.relname, c.relkind, c.reltuples::bigint, c.relpages::bigint * pg_catalog.current_setting('block_size')::bigint FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace WHERE n.nspname = {} AND c.relkind IN ('r', 'p', 'v', 'm', 'f') ORDER BY c.relname",
            session.dialect().text(schema)?
        ))
        .await?;
    Ok(rows
        .into_iter()
        .map(|mut row| {
            let kind = table_kind(&text(&mut row, 1));
            let is_table = kind == TableKind::Table;
            Entry {
                kind,
                // It is -1 before anybody counted.
                rows: number(&row, 2).filter(|_| is_table),
                bytes: number(&row, 3).filter(|_| is_table),
                name: text(&mut row, 0),
            }
        })
        .collect())
}

pub(super) async fn names(session: &Session, schema: &str) -> Result<Vec<(String, Vec<String>)>> {
    let rows = session
        .texts(&format!(
            "SELECT c.relname, a.attname FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace JOIN pg_catalog.pg_attribute a ON a.attrelid = c.oid WHERE n.nspname = {} AND c.relkind IN ('r', 'p', 'v', 'm', 'f') AND a.attnum > 0 AND NOT a.attisdropped ORDER BY c.relname, a.attnum",
            session.dialect().text(schema)?
        ))
        .await?;
    let mut tables: Vec<(String, Vec<String>)> = Vec::new();
    for mut row in rows {
        let (table, column) = (text(&mut row, 0), text(&mut row, 1));
        match tables.last_mut() {
            Some((last, columns)) if *last == table => columns.push(column),
            _ => tables.push((table, vec![column])),
        }
    }
    Ok(tables)
}

async fn columns(session: &Session, id: &str) -> Result<Vec<TableColumn>> {
    let rows = session
        .texts(&format!(
            "SELECT a.attname, b.typname, pg_catalog.format_type(a.atttypid, a.atttypmod), a.attnotnull OR t.typnotnull, pg_catalog.pg_get_expr(d.adbin, d.adrelid), a.attidentity, a.attgenerated, pg_catalog.col_description(a.attrelid, a.attnum), CASE WHEN a.attcollation <> b.typcollation THEN l.collname END, CASE WHEN b.typname IN ('varchar', 'bpchar') AND a.atttypmod > 4 THEN a.atttypmod - 4 WHEN b.typlen > 0 THEN b.typlen END, CASE WHEN b.typtype = 'e' THEN (SELECT pg_catalog.json_agg(e.enumlabel ORDER BY e.enumsortorder) FROM pg_catalog.pg_enum e WHERE e.enumtypid = b.oid) END, b.typtype FROM pg_catalog.pg_attribute a JOIN pg_catalog.pg_type t ON t.oid = a.atttypid JOIN pg_catalog.pg_type b ON b.oid = CASE WHEN t.typtype = 'd' THEN t.typbasetype ELSE t.oid END LEFT JOIN pg_catalog.pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum LEFT JOIN pg_catalog.pg_collation l ON l.oid = a.attcollation WHERE a.attrelid = {id} AND a.attnum > 0 AND NOT a.attisdropped ORDER BY a.attnum"
        ))
        .await?;
    Ok(rows
        .into_iter()
        .map(|mut row| {
            let base = text(&mut row, 1);
            let default = row[4].take();
            let identity = text(&mut row, 5);
            let generated = !text(&mut row, 6).is_empty();
            let has_sequence = default
                .as_deref()
                .is_some_and(|value| value.starts_with("nextval("));
            let extra = match (identity.as_str(), generated) {
                ("a", _) => "always as identity".to_owned(),
                ("d", _) => "by default as identity".to_owned(),
                (_, true) => format!("generated: {}", default.as_deref().unwrap_or_default()),
                _ => String::new(),
            };
            let mut choices = list(&mut row, 10);
            if base == "bool" {
                choices = vec!["true".to_owned(), "false".to_owned()];
            }
            TableColumn {
                kind: if is_enum(&row) {
                    crate::value::Kind::Choice
                } else {
                    kind_of(&base)
                },
                choices,
                type_name: text(&mut row, 2),
                length: number(&row, 9),
                nullable: !is_true(&row, 3),
                default: default.filter(|_| !generated),
                generated,
                counts: !identity.is_empty() || has_sequence,
                extra,
                comment: text(&mut row, 7),
                collation: row[8].take(),
                name: text(&mut row, 0),
            }
        })
        .collect())
}

fn is_enum(row: &Row) -> bool {
    row[11].as_deref() == Some("e")
}

async fn keys(session: &Session, id: &str) -> Result<Vec<Key>> {
    // A key over some of the rows, or one that is only checked at the end, does not name a row.
    let rows = session
        .texts(&format!(
            "SELECT c.relname, i.indisunique AND i.indpred IS NULL AND i.indimmediate AND i.indisvalid, i.indisprimary, m.amname, a.attname, pg_catalog.pg_get_indexdef(i.indexrelid, k.place::int, true), k.place <= i.indnkeyatts, k.place <= i.indnkeyatts AND i.indoption[(k.place - 1)::int] & 1 = 1, pg_catalog.pg_get_expr(i.indpred, i.indrelid, true) FROM pg_catalog.pg_index i JOIN pg_catalog.pg_class c ON c.oid = i.indexrelid JOIN pg_catalog.pg_am m ON m.oid = c.relam CROSS JOIN LATERAL pg_catalog.unnest(i.indkey::int2[]) WITH ORDINALITY k (number, place) LEFT JOIN pg_catalog.pg_attribute a ON a.attrelid = i.indrelid AND a.attnum = k.number AND k.number > 0 WHERE i.indrelid = {id} ORDER BY NOT i.indisprimary, c.relname, k.place"
        ))
        .await?;
    let mut keys: Vec<Key> = Vec::new();
    for mut row in rows {
        let name = text(&mut row, 0);
        if keys.last().is_none_or(|key| key.name != name) {
            let method = text(&mut row, 3);
            keys.push(Key {
                name,
                columns: Vec::new(),
                shown: Vec::new(),
                unique: is_true(&row, 1),
                primary: is_true(&row, 2),
                type_name: match row[8].take() {
                    Some(condition) => format!("{method}, where {condition}"),
                    None => method,
                },
            });
        }
        let is_key = is_true(&row, 6);
        let is_descending = is_true(&row, 7);
        let mut shown = text(&mut row, 5);
        if is_descending {
            shown.push_str(" descending");
        }
        if let Some(key) = keys.last_mut() {
            if is_key {
                key.columns.push(row[4].take());
                key.shown.push(shown);
            } else {
                key.shown.push(format!("{shown} (included)"));
            }
        }
    }
    Ok(keys)
}

fn rule(letter: &str) -> String {
    match letter {
        "c" => "CASCADE",
        "n" => "SET NULL",
        "d" => "SET DEFAULT",
        "r" => "RESTRICT",
        _ => "NO ACTION",
    }
    .to_owned()
}

async fn relations(session: &Session, condition: &str) -> Result<Vec<Relation>> {
    let names = |numbers: &str, table: &str| {
        format!(
            "(SELECT pg_catalog.json_agg(a.attname ORDER BY k.place) FROM pg_catalog.unnest(o.{numbers}) WITH ORDINALITY k (number, place) JOIN pg_catalog.pg_attribute a ON a.attrelid = o.{table} AND a.attnum = k.number)"
        )
    };
    let rows = session
        .texts(&format!(
            "SELECT o.conname, n.nspname, c.relname, {}, m.nspname, f.relname, {}, o.confupdtype, o.confdeltype FROM pg_catalog.pg_constraint o JOIN pg_catalog.pg_class c ON c.oid = o.conrelid JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace JOIN pg_catalog.pg_class f ON f.oid = o.confrelid JOIN pg_catalog.pg_namespace m ON m.oid = f.relnamespace WHERE o.contype = 'f' AND o.conparentid = 0 AND {condition} ORDER BY n.nspname, c.relname, o.conname",
            names("conkey", "conrelid"),
            names("confkey", "confrelid")
        ))
        .await?;
    Ok(rows
        .into_iter()
        .map(|mut row| Relation {
            name: text(&mut row, 0),
            schema: text(&mut row, 1),
            table: text(&mut row, 2),
            columns: list(&mut row, 3),
            other_schema: text(&mut row, 4),
            other_table: text(&mut row, 5),
            other_columns: list(&mut row, 6),
            on_update: rule(&text(&mut row, 7)),
            on_delete: rule(&text(&mut row, 8)),
        })
        .collect())
}

async fn triggers(session: &Session, id: &str) -> Result<Vec<Trigger>> {
    const EVENTS: [(u64, &str); 4] = [
        (4, "INSERT"),
        (8, "DELETE"),
        (16, "UPDATE"),
        (32, "TRUNCATE"),
    ];
    let rows = session
        .texts(&format!(
            "SELECT tgname, tgtype, pg_catalog.pg_get_triggerdef(oid, true) FROM pg_catalog.pg_trigger WHERE tgrelid = {id} AND NOT tgisinternal AND tgenabled <> 'D' ORDER BY tgname"
        ))
        .await?;
    let mut triggers = Vec::new();
    for mut row in rows {
        let bits = number(&row, 1).unwrap_or(0);
        let (name, statement) = (text(&mut row, 0), text(&mut row, 2));
        let timing = match (bits & 2 != 0, bits & 64 != 0) {
            (true, _) => "BEFORE",
            (_, true) => "INSTEAD OF",
            _ => "AFTER",
        };
        for (bit, event) in EVENTS {
            if bits & bit != 0 {
                triggers.push(Trigger {
                    name: name.clone(),
                    timing: timing.to_owned(),
                    event: event.to_owned(),
                    statement: statement.clone(),
                });
            }
        }
    }
    Ok(triggers)
}

/// The statements that make a table again, in the order in which they have to come.
#[derive(Debug, Default)]
pub(crate) struct Making {
    pub(crate) table: String,
    /// Keys, indexes and comments. They are quicker once the rows are there.
    pub(crate) after: Vec<String>,
    /// Relations to other tables, which have to be there first.
    pub(crate) relations: Vec<String>,
    pub(crate) triggers: Vec<String>,
    pub(crate) partition_of: Option<String>,
    /// What these statements do not make, in words.
    pub(crate) missing: Vec<String>,
}

fn column_line(dialect: Dialect, column: &TableColumn, collation: Option<String>) -> String {
    let mut line = format!("  {} {}", dialect.name(&column.name), column.type_name);
    if let Some(collation) = collation {
        line = format!("{line} COLLATE {collation}");
    }
    if column.generated {
        let expression = column.extra.strip_prefix("generated: ").unwrap_or_default();
        line = format!("{line} GENERATED ALWAYS AS ({expression}) STORED");
    } else if column.extra.ends_with("as identity") {
        line = format!("{line} GENERATED {}", column.extra.to_uppercase());
    } else if let Some(default) = &column.default {
        line = format!("{line} DEFAULT {default}");
    }
    if !column.nullable {
        line.push_str(" NOT NULL");
    }
    line
}

async fn flat(session: &Session, statement: &str) -> Result<Vec<String>> {
    let rows = session.texts(statement).await?;
    Ok(rows.into_iter().flatten().flatten().collect())
}

async fn view_making(session: &Session, id: &str, own: &str, word: &str) -> Result<Making> {
    let query = flat(
        session,
        &format!("SELECT pg_catalog.pg_get_viewdef({id}, true)"),
    )
    .await?
    .concat();
    Ok(Making {
        table: format!("CREATE {word} {own} AS\n{}", query.trim_end_matches(';')),
        ..Making::default()
    })
}

async fn table_making(
    session: &Session,
    table: &Table,
    id: &str,
    mut about: Row,
) -> Result<Making> {
    let dialect = session.dialect();
    let own = dialect.name(&table.name);
    let mut making = Making::default();
    let kind = if about.get(6).and_then(Option::as_deref) == Some("u") {
        "UNLOGGED TABLE"
    } else {
        "TABLE"
    };
    let by = match about.get_mut(3).and_then(Option::take) {
        Some(by) => format!(" PARTITION BY {by}"),
        None => String::new(),
    };
    let parent = about.get_mut(5).and_then(Option::take);
    if let (true, Some(parent)) = (is_true(&about, 1), &parent) {
        let bound = text(&mut about, 4);
        making.table = format!("CREATE {kind} {own} PARTITION OF {parent} {bound}{by}");
        making.partition_of = Some(parent.clone());
        for column in &table.columns {
            if let Some(default) = &column.default {
                making.after.push(format!(
                    "ALTER TABLE {own} ALTER COLUMN {} SET DEFAULT {default}",
                    dialect.name(&column.name)
                ));
            }
        }
    } else {
        let collations = session
            .texts(&format!(
                "SELECT CASE WHEN a.attcollation <> t.typcollation THEN a.attcollation::pg_catalog.regcollation::text END FROM pg_catalog.pg_attribute a JOIN pg_catalog.pg_type t ON t.oid = a.atttypid WHERE a.attrelid = {id} AND a.attnum > 0 AND NOT a.attisdropped ORDER BY a.attnum"
            ))
            .await?;
        let mut lines: Vec<String> = table
            .columns
            .iter()
            .zip(collations)
            .map(|(column, mut collation)| column_line(dialect, column, collation[0].take()))
            .collect();
        lines.extend(
            flat(
                session,
                &format!(
                    "SELECT '  CONSTRAINT ' || pg_catalog.quote_ident(conname) || ' ' || pg_catalog.pg_get_constraintdef(oid, true) FROM pg_catalog.pg_constraint WHERE conrelid = {id} AND contype = 'c' ORDER BY conname"
                ),
            )
            .await?,
        );
        making.table = format!("CREATE {kind} {own} (\n{}\n){by}", lines.join(",\n"));
        if let Some(parent) = parent {
            making
                .missing
                .push(format!("that it inherits from {parent}"));
        }
    }
    if is_true(&about, 2) {
        let missing = "row security and its policies";
        making.missing.push(missing.to_owned());
    }
    if number(&about, 7).unwrap_or(0) > 0 {
        making.missing.push("rules".to_owned());
    }
    Ok(making)
}

/// How a table is made. Names of the schema that is searched stand without it.
pub(crate) async fn making(session: &Session, table: &Table) -> Result<Making> {
    let dialect = session.dialect();
    let id = format!(
        "{}::pg_catalog.regclass",
        dialect.text(&dialect.table(Some(&table.schema), &table.name))?
    );
    let own = dialect.name(&table.name);
    let about = session
        .texts(&format!(
            "SELECT c.relkind, c.relispartition, c.relrowsecurity, CASE WHEN c.relkind = 'p' THEN pg_catalog.pg_get_partkeydef(c.oid) END, pg_catalog.pg_get_expr(c.relpartbound, c.oid, true), (SELECT pg_catalog.min(i.inhparent::pg_catalog.regclass::text) FROM pg_catalog.pg_inherits i WHERE i.inhrelid = c.oid), c.relpersistence, (SELECT pg_catalog.count(*) FROM pg_catalog.pg_rewrite r WHERE r.ev_class = c.oid) FROM pg_catalog.pg_class c WHERE c.oid = {id}"
        ))
        .await?;
    let about = about.into_iter().next().unwrap_or_default();
    let word = match about.first().and_then(Option::as_deref) {
        Some("m") => "MATERIALIZED VIEW",
        Some("v") => "VIEW",
        _ => "TABLE",
    };
    let mut making = if word == "TABLE" {
        table_making(session, table, &id, about).await?
    } else {
        view_making(session, &id, &own, word).await?
    };
    let of_parent = if making.partition_of.is_some() {
        " AND conparentid = 0 AND conislocal"
    } else {
        ""
    };
    let constraints = |kinds: &str| {
        format!(
            "SELECT 'ALTER TABLE ' || pg_catalog.quote_ident(c.relname) || ' ADD CONSTRAINT ' || pg_catalog.quote_ident(conname) || ' ' || pg_catalog.pg_get_constraintdef(o.oid, true) FROM pg_catalog.pg_constraint o JOIN pg_catalog.pg_class c ON c.oid = o.conrelid WHERE conrelid = {id} AND contype IN ({kinds}){of_parent} ORDER BY contype = 'f', contype <> 'p', conname"
        )
    };
    let kinds = if making.partition_of.is_some() {
        "'p', 'u', 'x', 'c'"
    } else {
        "'p', 'u', 'x'"
    };
    making
        .after
        .extend(flat(session, &constraints(kinds)).await?);
    making.relations = flat(session, &constraints("'f'")).await?;
    // Those of a parent come with it.
    making.after.extend(
        flat(
            session,
            &format!(
                "SELECT pg_catalog.pg_get_indexdef(i.indexrelid, 0, true) FROM pg_catalog.pg_index i WHERE i.indrelid = {id} AND NOT EXISTS (SELECT 1 FROM pg_catalog.pg_constraint o WHERE o.conindid = i.indexrelid AND o.contype IN ('p', 'u', 'x')) AND NOT EXISTS (SELECT 1 FROM pg_catalog.pg_inherits h WHERE h.inhrelid = i.indexrelid) ORDER BY i.indexrelid"
            ),
        )
        .await?,
    );
    making.triggers = flat(
        session,
        &format!(
            "SELECT pg_catalog.pg_get_triggerdef(oid, true) FROM pg_catalog.pg_trigger WHERE tgrelid = {id} AND NOT tgisinternal AND tgparentid = 0 ORDER BY tgname"
        ),
    )
    .await?;
    if !table.comment.is_empty() {
        let comment = dialect.text(&table.comment)?;
        making
            .after
            .push(format!("COMMENT ON {word} {own} IS {comment}"));
    }
    for column in table.columns.iter().filter(|one| !one.comment.is_empty()) {
        making.after.push(format!(
            "COMMENT ON COLUMN {own}.{} IS {}",
            dialect.name(&column.name),
            dialect.text(&column.comment)?
        ));
    }
    Ok(making)
}

pub(super) async fn table(session: &Session, schema: &str, name: &str) -> Result<Table> {
    let dialect = session.dialect();
    let about = session
        .texts(&format!(
            "SELECT c.oid, c.relkind, c.reltuples::bigint, pg_catalog.obj_description(c.oid, 'pg_class'), m.amname FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace LEFT JOIN pg_catalog.pg_am m ON m.oid = c.relam WHERE n.nspname = {} AND c.relname = {} AND c.relkind IN ('r', 'p', 'v', 'm', 'f')",
            dialect.text(schema)?,
            dialect.text(name)?
        ))
        .await?;
    let Some(mut about) = about.into_iter().next() else {
        return Err(missing(schema, name));
    };
    let id = text(&mut about, 0);
    let letter = text(&mut about, 1);
    let mut table = Table {
        schema: schema.to_owned(),
        name: name.to_owned(),
        kind: table_kind(&letter),
        storage: match letter.as_str() {
            "p" => "partitioned".to_owned(),
            "m" => "materialized".to_owned(),
            "f" => "foreign".to_owned(),
            _ => text(&mut about, 4),
        },
        // One on another server may not be able to take a change back, and has no key here anyway.
        transactional: letter != "f",
        rows: number(&about, 2),
        columns: columns(session, &id).await?,
        keys: keys(session, &id).await?,
        outgoing: relations(session, &format!("o.conrelid = {id}")).await?,
        incoming: relations(session, &format!("o.confrelid = {id}")).await?,
        triggers: triggers(session, &id).await?,
        create: String::new(),
        comment: text(&mut about, 3),
    };
    let made = making(session, &table).await?;
    let mut all = vec![made.table];
    all.extend(made.after);
    all.extend(made.relations);
    all.extend(made.triggers);
    table.create = all.join(";\n\n");
    Ok(table)
}
