use super::{Entry, Key, Relation, Table, TableColumn, TableKind, Trigger, missing};
use crate::session::{Result, Session};
use crate::sqlite;
use crate::value::Kind;

type Row = Vec<Option<String>>;

fn text(row: &mut Row, at: usize) -> String {
    row.get_mut(at).and_then(Option::take).unwrap_or_default()
}

pub(super) async fn schemas(session: &Session) -> Result<Vec<String>> {
    let rows = session
        .texts("SELECT name FROM pragma_database_list")
        .await?;
    Ok(rows.into_iter().map(|mut row| text(&mut row, 0)).collect())
}

pub(super) async fn tables(session: &Session, schema: &str) -> Result<Vec<Entry>> {
    let rows = session
        .texts(&format!(
            "SELECT name, type FROM pragma_table_list WHERE schema = {} AND type <> 'shadow' AND name NOT LIKE 'sqlite|_%' ESCAPE '|' ORDER BY name COLLATE NOCASE",
            session.dialect().text(schema)?
        ))
        .await?;
    Ok(rows
        .into_iter()
        .map(|mut row| Entry {
            name: text(&mut row, 0),
            kind: if row[1].as_deref() == Some("view") {
                TableKind::View
            } else {
                TableKind::Table
            },
            rows: None,
            bytes: None,
        })
        .collect())
}

pub(super) async fn names(session: &Session, schema: &str) -> Result<Vec<(String, Vec<String>)>> {
    let mut names = Vec::new();
    for entry in tables(session, schema).await? {
        let columns = columns(session, schema, &entry.name).await?;
        names.push((
            entry.name,
            columns.into_iter().map(|(column, _)| column.name).collect(),
        ));
    }
    Ok(names)
}

/// The columns, each with its place in the primary key or zero.
async fn columns(
    session: &Session,
    schema: &str,
    table: &str,
) -> Result<Vec<(TableColumn, usize)>> {
    let dialect = session.dialect();
    let rows = session
        .texts(&format!(
            "SELECT name, type, \"notnull\", dflt_value, pk, hidden FROM pragma_table_xinfo({}, {}) WHERE hidden <> 1 ORDER BY cid",
            dialect.text(table)?,
            dialect.text(schema)?
        ))
        .await?;
    Ok(rows
        .into_iter()
        .map(|mut row| {
            let type_name = text(&mut row, 1);
            let key = row[4]
                .as_deref()
                .and_then(|place| place.parse().ok())
                .unwrap_or(0);
            let generated = row[5].as_deref() != Some("0");
            let column = TableColumn {
                name: text(&mut row, 0),
                kind: sqlite::kind(&type_name),
                type_name,
                length: None,
                nullable: row[2].as_deref() == Some("0"),
                default: row[3].take(),
                extra: if generated {
                    "generated".to_owned()
                } else {
                    String::new()
                },
                generated,
                counts: false,
                choices: Vec::new(),
                collation: None,
                comment: String::new(),
            };
            (column, key)
        })
        .collect())
}

async fn relations(session: &Session, schema: &str, table: &str) -> Result<Vec<Relation>> {
    let dialect = session.dialect();
    let rows = session
        .texts(&format!(
            "SELECT id, \"table\", \"from\", \"to\", on_update, on_delete FROM pragma_foreign_key_list({}, {}) ORDER BY id, seq",
            dialect.text(table)?,
            dialect.text(schema)?
        ))
        .await?;
    let mut relations: Vec<Relation> = Vec::new();
    for mut row in rows {
        let name = text(&mut row, 0);
        if relations.last().is_none_or(|last| last.name != name) {
            relations.push(Relation {
                name,
                schema: schema.to_owned(),
                table: table.to_owned(),
                columns: Vec::new(),
                other_schema: schema.to_owned(),
                other_table: text(&mut row, 1),
                other_columns: Vec::new(),
                on_update: text(&mut row, 4),
                on_delete: text(&mut row, 5),
            });
        }
        if let Some(relation) = relations.last_mut() {
            relation.columns.push(text(&mut row, 2));
            relation.other_columns.extend(row[3].take());
        }
    }
    Ok(relations)
}

/// A relation that names no columns means the primary key of the other table.
async fn complete(session: &Session, schema: &str, relation: &mut Relation) -> Result<()> {
    if relation.other_columns.is_empty() {
        let mut key: Vec<(usize, String)> = columns(session, schema, &relation.other_table)
            .await?
            .into_iter()
            .filter(|(_, place)| *place > 0)
            .map(|(column, place)| (place, column.name))
            .collect();
        key.sort_unstable();
        relation.other_columns = key.into_iter().map(|(_, name)| name).collect();
    }
    Ok(())
}

async fn keys(session: &Session, schema: &str, table: &str) -> Result<Vec<Key>> {
    let dialect = session.dialect();
    let schema_text = dialect.text(schema)?;
    let list = session
        .texts(&format!(
            "SELECT name, \"unique\", origin, partial FROM pragma_index_list({}, {schema_text}) ORDER BY origin <> 'pk', name",
            dialect.text(table)?,
        ))
        .await?;
    let mut keys = Vec::new();
    for mut row in list {
        let name = text(&mut row, 0);
        let parts = session
            .texts(&format!(
                "SELECT name, \"desc\" FROM pragma_index_xinfo({}, {schema_text}) WHERE key = 1 ORDER BY seqno",
                dialect.text(&name)?
            ))
            .await?;
        let is_partial = row[3].as_deref() == Some("1");
        keys.push(Key {
            shown: parts
                .iter()
                .map(|part| {
                    let name = part[0].as_deref().unwrap_or("expression");
                    let descending = part[1].as_deref() == Some("1");
                    format!("{name}{}", if descending { " descending" } else { "" })
                })
                .collect(),
            columns: parts
                .into_iter()
                .map(|part| part.into_iter().next().flatten())
                .collect(),
            // An index over some of the rows says nothing about the others.
            unique: row[1].as_deref() == Some("1") && !is_partial,
            primary: row[2].as_deref() == Some("pk"),
            type_name: if is_partial {
                "partial".to_owned()
            } else {
                String::new()
            },
            name,
        });
    }
    Ok(keys)
}

/// The relations of a table to others, and of others to it.
async fn all_relations(
    session: &Session,
    schema: &str,
    name: &str,
) -> Result<(Vec<Relation>, Vec<Relation>)> {
    let mut outgoing = relations(session, schema, name).await?;
    for relation in &mut outgoing {
        complete(session, schema, relation).await?;
    }
    let mut incoming = Vec::new();
    for entry in tables(session, schema).await? {
        if entry.kind != TableKind::Table {
            continue;
        }
        for mut relation in relations(session, schema, &entry.name).await? {
            if relation.other_table.eq_ignore_ascii_case(name) {
                complete(session, schema, &mut relation).await?;
                incoming.push(relation);
            }
        }
    }
    Ok((outgoing, incoming))
}

async fn triggers(session: &Session, schema: &str, name: &str) -> Result<Vec<Trigger>> {
    let dialect = session.dialect();
    let rows = session
        .texts(&format!(
            "SELECT name, sql FROM {}.sqlite_schema WHERE type = 'trigger' AND tbl_name = {} COLLATE NOCASE ORDER BY name",
            dialect.name(schema),
            dialect.text(name)?
        ))
        .await?;
    Ok(rows
        .into_iter()
        .map(|mut row| {
            let statement = text(&mut row, 1);
            Trigger {
                name: text(&mut row, 0),
                timing: String::new(),
                event: trigger_event(&statement).to_owned(),
                statement,
            }
        })
        .collect())
}

pub(super) async fn table(session: &Session, schema: &str, name: &str) -> Result<Table> {
    let dialect = session.dialect();
    let place = dialect.name(schema);
    let about = session
        .texts(&format!(
            "SELECT type, sql, (SELECT wr FROM pragma_table_list({0}) WHERE schema = {1}) FROM {place}.sqlite_schema WHERE type IN ('table', 'view') AND name = {0}",
            dialect.text(name)?,
            dialect.text(schema)?
        ))
        .await?;
    let Some(mut about) = about.into_iter().next() else {
        return Err(missing(schema, name));
    };
    let is_table = about[0].as_deref() == Some("table");
    let has_row_number = is_table && about[2].as_deref() == Some("0");
    let mut keys = keys(session, schema, name).await?;
    let found = columns(session, schema, name).await?;
    let mut in_key: Vec<(usize, usize)> = found
        .iter()
        .enumerate()
        .filter(|(_, (_, key))| *key > 0)
        .map(|(at, (_, key))| (*key, at))
        .collect();
    in_key.sort_unstable();
    let mut columns: Vec<TableColumn> = found.into_iter().map(|(column, _)| column).collect();
    if let [(_, only)] = in_key[..]
        && has_row_number
        && columns[only].type_name.eq_ignore_ascii_case("INTEGER")
        && !keys.iter().any(|key| key.primary)
    {
        // This column is the number of the row itself, so it never is NULL, whatever the declaration says.
        let column = &mut columns[only];
        column.nullable = false;
        column.counts = true;
        keys.insert(0, row_number(&column.name));
    }
    let names_a_row = keys.iter().any(|key| {
        key.unique
            && key.columns.iter().all(|name| {
                columns
                    .iter()
                    .any(|column| Some(&column.name) == name.as_ref() && !column.nullable)
            })
    });
    if has_row_number && !names_a_row {
        let hidden = ["rowid", "_rowid_", "oid"].into_iter().find(|name| {
            !columns
                .iter()
                .any(|column| column.name.eq_ignore_ascii_case(name))
        });
        if let Some(hidden) = hidden {
            columns.insert(
                0,
                TableColumn {
                    name: hidden.to_owned(),
                    kind: Kind::Integer,
                    type_name: "INTEGER".to_owned(),
                    length: None,
                    nullable: false,
                    default: None,
                    extra: "number of the row".to_owned(),
                    generated: true,
                    counts: true,
                    choices: Vec::new(),
                    collation: None,
                    comment: String::new(),
                },
            );
            keys.insert(0, row_number(hidden));
        }
    }
    let (outgoing, incoming) = all_relations(session, schema, name).await?;
    let triggers = triggers(session, schema, name).await?;
    Ok(Table {
        schema: schema.to_owned(),
        name: name.to_owned(),
        kind: if is_table {
            TableKind::Table
        } else {
            TableKind::View
        },
        storage: String::new(),
        transactional: true,
        rows: None,
        columns,
        keys,
        outgoing,
        incoming,
        triggers,
        create: text(&mut about, 1),
        comment: String::new(),
    })
}

fn row_number(name: &str) -> Key {
    Key {
        name: String::new(),
        columns: vec![Some(name.to_owned())],
        shown: vec![name.to_owned()],
        unique: true,
        primary: true,
        type_name: "number of the row".to_owned(),
    }
}

/// The word that says when a trigger runs, which stands before the first `ON`.
fn trigger_event(statement: &str) -> &'static str {
    let upper = statement.to_ascii_uppercase();
    let head = upper.split(" ON ").next().unwrap_or_default();
    ["DELETE", "INSERT", "UPDATE"]
        .into_iter()
        .find(|event| head.split_whitespace().any(|word| word == *event))
        .unwrap_or("UPDATE")
}
