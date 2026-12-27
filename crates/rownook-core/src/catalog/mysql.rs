use super::{Entry, Key, Relation, Table, TableColumn, TableKind, Trigger, missing};
use crate::session::{Result, Session};
use crate::value::Kind;

type Row = Vec<Option<String>>;

fn text(row: &mut Row, at: usize) -> String {
    row.get_mut(at).and_then(Option::take).unwrap_or_default()
}

fn number(row: &Row, at: usize) -> Option<u64> {
    row.get(at)?.as_deref()?.parse().ok()
}

pub(super) async fn schemas(session: &Session) -> Result<Vec<String>> {
    let rows = session
        .texts("SELECT schema_name FROM information_schema.schemata ORDER BY schema_name")
        .await?;
    Ok(rows.into_iter().map(|mut row| text(&mut row, 0)).collect())
}

fn kind(table_type: &str) -> TableKind {
    match table_type {
        "VIEW" => TableKind::View,
        "SYSTEM VIEW" => TableKind::System,
        _ => TableKind::Table,
    }
}

pub(super) async fn tables(session: &Session, schema: &str) -> Result<Vec<Entry>> {
    let rows = session
        .texts(&format!(
            "SELECT table_name, table_type, table_rows, data_length + index_length FROM information_schema.tables WHERE table_schema = {} ORDER BY table_name",
            session.dialect().text(schema)?
        ))
        .await?;
    Ok(rows
        .into_iter()
        .map(|mut row| Entry {
            rows: number(&row, 2),
            bytes: number(&row, 3),
            kind: kind(&text(&mut row, 1)),
            name: text(&mut row, 0),
        })
        .collect())
}

pub(super) async fn names(session: &Session, schema: &str) -> Result<Vec<(String, Vec<String>)>> {
    let rows = session
        .texts(&format!(
            "SELECT table_name, column_name FROM information_schema.columns WHERE table_schema = {} ORDER BY table_name, ordinal_position",
            session.dialect().text(schema)?
        ))
        .await?;
    let mut tables: Vec<(String, Vec<String>)> = Vec::new();
    for mut row in rows {
        let (table, column) = (text(&mut row, 0), text(&mut row, 1));
        match tables.last_mut() {
            Some((name, columns)) if *name == table => columns.push(column),
            _ => tables.push((table, vec![column])),
        }
    }
    Ok(tables)
}

fn column_kind(data_type: &str) -> Kind {
    match data_type {
        "tinyint" | "smallint" | "mediumint" | "int" | "bigint" => Kind::Integer,
        "decimal" => Kind::Decimal,
        "float" => Kind::Float,
        "double" => Kind::Double,
        "bit" => Kind::Bit,
        "char" | "varchar" | "tinytext" | "text" | "mediumtext" | "longtext" => Kind::Text,
        "binary" | "varbinary" | "tinyblob" | "blob" | "mediumblob" | "longblob" | "vector" => {
            Kind::Binary
        }
        "json" => Kind::Json,
        "date" => Kind::Date,
        "time" => Kind::Time,
        "datetime" => Kind::DateTime,
        "timestamp" => Kind::Timestamp,
        "year" => Kind::Year,
        "enum" | "set" => Kind::Choice,
        "geometry" | "point" | "linestring" | "polygon" | "multipoint" | "multilinestring"
        | "multipolygon" | "geometrycollection" | "geomcollection" => Kind::Spatial,
        _ => Kind::Other,
    }
}

/// The values of `enum('a','it''s')`.
fn choices(column_type: &str) -> Vec<String> {
    let Some(list) = column_type
        .strip_prefix("enum(")
        .or_else(|| column_type.strip_prefix("set("))
        .and_then(|rest| rest.strip_suffix(')'))
    else {
        return Vec::new();
    };
    let mut choices = Vec::new();
    let mut open: Option<String> = None;
    let mut letters = list.chars().peekable();
    while let Some(letter) = letters.next() {
        match (&mut open, letter) {
            (None, '\'') => open = Some(String::new()),
            (None, _) => {}
            (Some(choice), '\'') => {
                if letters.next_if_eq(&'\'').is_some() {
                    choice.push('\'');
                } else {
                    choices.extend(open.take());
                }
            }
            (Some(choice), letter) => choice.push(letter),
        }
    }
    choices
}

async fn columns(session: &Session, place: &str) -> Result<Vec<TableColumn>> {
    let rows = session
        .texts(&format!(
            "SELECT column_name, data_type, column_type, is_nullable, column_default, extra, column_comment, collation_name, COALESCE(character_maximum_length, numeric_precision), generation_expression FROM information_schema.columns WHERE {place} ORDER BY ordinal_position"
        ))
        .await?;
    Ok(rows
        .into_iter()
        .map(|mut row| {
            let length = number(&row, 8);
            let expression = text(&mut row, 9);
            let extra = text(&mut row, 5);
            let type_name = text(&mut row, 2);
            TableColumn {
                kind: column_kind(&text(&mut row, 1)),
                choices: choices(&type_name),
                type_name,
                length,
                nullable: text(&mut row, 3) == "YES",
                default: row[4].take(),
                generated: !expression.is_empty(),
                counts: extra.contains("auto_increment"),
                extra: if expression.is_empty() {
                    extra
                } else {
                    format!("{extra}: {expression}")
                },
                comment: text(&mut row, 6),
                collation: row[7].take(),
                name: text(&mut row, 0),
            }
        })
        .collect())
}

async fn keys(session: &Session, place: &str) -> Result<Vec<Key>> {
    let rows = session
        .texts(&format!(
            "SELECT index_name, non_unique, column_name, sub_part, index_type, collation FROM information_schema.statistics WHERE {place} ORDER BY index_name <> 'PRIMARY', index_name, seq_in_index"
        ))
        .await?;
    let mut keys: Vec<Key> = Vec::new();
    for mut row in rows {
        let name = text(&mut row, 0);
        let part = number(&row, 3);
        let column = row[2].take();
        let mut shown = column.clone().unwrap_or_else(|| "expression".to_owned());
        if let Some(part) = part {
            shown = format!("{shown}({part})");
        }
        if row[5].as_deref() == Some("D") {
            shown.push_str(" descending");
        }
        if keys.last().is_none_or(|key| key.name != name) {
            keys.push(Key {
                primary: name == "PRIMARY",
                name,
                columns: Vec::new(),
                shown: Vec::new(),
                unique: number(&row, 1) == Some(0),
                type_name: text(&mut row, 4),
            });
        }
        if let Some(key) = keys.last_mut() {
            key.columns.push(column);
            key.shown.push(shown);
        }
    }
    Ok(keys)
}

async fn relations(session: &Session, place: &str) -> Result<Vec<Relation>> {
    let rows = session
        .texts(&format!(
            "SELECT k.constraint_name, k.table_schema, k.table_name, k.column_name, k.referenced_table_schema, k.referenced_table_name, k.referenced_column_name, r.update_rule, r.delete_rule FROM information_schema.key_column_usage k JOIN information_schema.referential_constraints r ON r.constraint_schema = k.constraint_schema AND r.constraint_name = k.constraint_name AND r.table_name = k.table_name WHERE {place} ORDER BY k.table_schema, k.table_name, k.constraint_name, k.ordinal_position"
        ))
        .await?;
    let mut relations: Vec<Relation> = Vec::new();
    for mut row in rows {
        let (name, schema, table) = (text(&mut row, 0), text(&mut row, 1), text(&mut row, 2));
        let is_new = relations
            .last()
            .is_none_or(|last| (&last.name, &last.schema, &last.table) != (&name, &schema, &table));
        if is_new {
            relations.push(Relation {
                name,
                schema,
                table,
                columns: Vec::new(),
                other_schema: text(&mut row, 4),
                other_table: text(&mut row, 5),
                other_columns: Vec::new(),
                on_update: text(&mut row, 7),
                on_delete: text(&mut row, 8),
            });
        }
        if let Some(relation) = relations.last_mut() {
            relation.columns.push(text(&mut row, 3));
            relation.other_columns.push(text(&mut row, 6));
        }
    }
    Ok(relations)
}

pub(super) async fn table(session: &Session, schema: &str, name: &str) -> Result<Table> {
    let dialect = session.dialect();
    let (in_schema, in_table) = (dialect.text(schema)?, dialect.text(name)?);
    let place = format!("table_schema = {in_schema} AND table_name = {in_table}");
    let about = session
        .texts(&format!(
            "SELECT t.table_type, t.engine, t.table_rows, t.table_comment, (SELECT e.transactions FROM information_schema.engines e WHERE e.engine = t.engine) FROM information_schema.tables t WHERE {place}"
        ))
        .await?;
    let Some(mut about) = about.into_iter().next() else {
        return Err(missing(schema, name));
    };
    let kind = kind(&text(&mut about, 0));
    let columns = columns(session, &place).await?;
    let keys = keys(session, &place).await?;
    let outgoing = relations(
        session,
        &format!("k.table_schema = {in_schema} AND k.table_name = {in_table}"),
    )
    .await?;
    let incoming = relations(
        session,
        &format!(
            "k.referenced_table_schema = {in_schema} AND k.referenced_table_name = {in_table}"
        ),
    )
    .await?;
    let triggers = session
        .texts(&format!(
            "SELECT trigger_name, action_timing, event_manipulation, action_statement FROM information_schema.triggers WHERE event_object_schema = {in_schema} AND event_object_table = {in_table} ORDER BY action_timing, event_manipulation, action_order"
        ))
        .await?
        .into_iter()
        .map(|mut row| Trigger {
            name: text(&mut row, 0),
            timing: text(&mut row, 1),
            event: text(&mut row, 2),
            statement: text(&mut row, 3),
        })
        .collect();
    let what = if kind == TableKind::View {
        "VIEW"
    } else {
        "TABLE"
    };
    // Showing it needs a right of its own. Without it the rest is still worth showing.
    let create = session
        .texts(&format!(
            "SHOW CREATE {what} {}",
            dialect.table(Some(schema), name)
        ))
        .await
        .ok()
        .and_then(|rows| rows.into_iter().next()?.into_iter().nth(1)?)
        .unwrap_or_default();
    Ok(Table {
        schema: schema.to_owned(),
        name: name.to_owned(),
        kind,
        transactional: about[4].as_deref() == Some("YES"),
        rows: number(&about, 2),
        storage: text(&mut about, 1),
        comment: text(&mut about, 3),
        columns,
        keys,
        outgoing,
        incoming,
        triggers,
        create,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_choices_of_an_enum() {
        assert_eq!(
            choices("enum('a','it''s','x,y','')"),
            ["a", "it's", "x,y", ""]
        );
        assert_eq!(choices("varchar(3)"), Vec::<String>::new());
    }
}
