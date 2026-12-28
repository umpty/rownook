//! What a dump says about its tables. What is not understood is passed over, because it stays in the file as it is.

use crate::catalog::{Key, Relation, Table, TableColumn, TableKind, mysql};
use crate::session::Engine;
use crate::sql::lexer::{Piece, Token, tokens};
use crate::sql::quote::Dialect;
use crate::sqlite;
use crate::value::Kind;
use crate::wire::postgres::kind_of;
use std::ops::Range;

/// What a column gets when a new row says nothing about it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Default {
    /// Nothing is said, so it is `NULL` where that is allowed.
    Missing,
    /// The pieces of a value, as the file has them.
    Value(String),
    Now,
    /// The next number.
    Count,
    /// Something that only a server can work out.
    Expression(String),
}

#[derive(Clone, Debug)]
pub(super) struct Definition {
    pub table: Table,
    pub defaults: Vec<Default>,
    /// The sequences behind the columns that count, by the place of the column.
    pub sequences: Vec<(usize, String)>,
}

/// One change to a table by a later statement.
#[derive(Clone, Debug)]
pub(super) enum Later {
    Key(Key),
    Relation(Relation),
    /// A column takes its numbers from a sequence.
    Counts(String, Option<String>),
    Column(Box<TableColumn>, Default),
    Comment(Option<String>, String),
}

pub(super) struct Reader<'a> {
    dialect: Dialect,
    text: &'a str,
    pieces: Vec<Piece>,
    at: usize,
}

type Name = (Option<String>, String);

impl<'a> Reader<'a> {
    pub(super) fn new(dialect: Dialect, text: &'a str) -> Self {
        let mut pieces = tokens(dialect, text);
        pieces.retain(|piece| piece.token != Token::Executed);
        Self {
            dialect,
            text,
            pieces,
            at: 0,
        }
    }

    fn piece(&self) -> Option<Piece> {
        self.pieces.get(self.at).copied()
    }

    fn slice(&self, piece: Piece) -> &'a str {
        &self.text[piece.start..piece.end]
    }

    fn is(&self, word: &str) -> bool {
        self.piece().is_some_and(|piece| piece.is(self.text, word))
    }

    fn is_symbol(&self, symbol: &str) -> bool {
        self.piece()
            .is_some_and(|piece| piece.is_symbol(self.text, symbol))
    }

    /// Goes over words that all have to be there.
    pub(super) fn take(&mut self, words: &str) -> bool {
        let start = self.at;
        for word in words.split(' ') {
            if !self.is(word) {
                self.at = start;
                return false;
            }
            self.at += 1;
        }
        true
    }

    pub(super) fn names(&mut self) -> Vec<String> {
        let mut names: Vec<String> = self.name().into_iter().collect();
        while self.take_symbol(".") {
            names.extend(self.name());
        }
        names
    }

    pub(super) fn is_done(&self) -> bool {
        self.at >= self.pieces.len() || self.is_symbol(";")
    }

    /// Goes behind the next place where a word stands outside of brackets.
    pub(super) fn go_behind(&mut self, word: &str) -> bool {
        let start = self.at;
        while self.at < self.pieces.len() {
            if self.take(word) {
                return true;
            }
            self.step();
        }
        self.at = start;
        false
    }

    /// Goes behind the first of some words that stands outside of brackets.
    pub(super) fn first_of<'b>(&mut self, words: &[&'b str]) -> Option<&'b str> {
        while self.at < self.pieces.len() {
            if let Some(found) = words.iter().find(|word| self.take(word)) {
                return Some(found);
            }
            self.step();
        }
        None
    }

    /// The word at this place, and goes behind it.
    pub(super) fn word(&mut self) -> String {
        let word = self.piece().map_or("", |piece| self.slice(piece));
        self.at += 1;
        word.to_ascii_uppercase()
    }

    fn take_symbol(&mut self, symbol: &str) -> bool {
        let is_here = self.is_symbol(symbol);
        self.at += usize::from(is_here);
        is_here
    }

    /// A name, without its quotes and in the case that the server gives it.
    fn name(&mut self) -> Option<String> {
        let piece = self.piece()?;
        let text = self.slice(piece);
        let name = match piece.token {
            Token::Name => {
                let quote = text.chars().next()?;
                let inner = text.get(1..text.len().checked_sub(1)?)?;
                match quote {
                    '[' => inner.to_owned(),
                    quote => inner.replace(&format!("{quote}{quote}"), &quote.to_string()),
                }
            }
            Token::Word if self.dialect.engine == Engine::Postgres => text.to_lowercase(),
            Token::Word | Token::Number => text.to_owned(),
            // MySQL takes quotes for texts around names where only a name can be.
            Token::Text => text.trim_matches(['\'', '"']).to_owned(),
            _ => return None,
        };
        self.at += 1;
        Some(name)
    }

    pub(super) fn table_name(&mut self) -> Option<Name> {
        let first = self.name()?;
        if self.take_symbol(".") {
            return Some((Some(first), self.name()?));
        }
        Some((None, first))
    }

    /// Goes over one piece, or over everything in brackets.
    fn step(&mut self) {
        if !self.take_symbol("(") {
            self.at += 1;
            return;
        }
        let mut depth = 1;
        while depth > 0 && self.at < self.pieces.len() {
            if self.is_symbol("(") {
                depth += 1;
            } else if self.is_symbol(")") {
                depth -= 1;
            }
            self.at += 1;
        }
    }

    /// The text from piece `from` up to the one before this one.
    fn since(&self, from: usize) -> &'a str {
        let range: Range<usize> = match (self.pieces.get(from), self.pieces.get(self.at - 1)) {
            (Some(first), Some(last)) if from < self.at => first.start..last.end,
            _ => 0..0,
        };
        &self.text[range]
    }

    fn is_end_of_part(&self) -> bool {
        self.at >= self.pieces.len() || self.is_symbol(",") || self.is_symbol(")")
    }

    fn quoted(&mut self) -> Option<String> {
        let piece = self.piece().filter(|piece| piece.token == Token::Text)?;
        self.at += 1;
        let text = self.slice(piece);
        let inner = text.get(1..text.len().checked_sub(1)?)?;
        let inner = inner.replace("''", "'");
        Some(if self.dialect.plain_backslash {
            inner
        } else {
            inner.replace("\\'", "'").replace("\\\\", "\\")
        })
    }

    /// Names in brackets, with how many letters of them count. An expression has no name.
    pub(super) fn list(&mut self) -> (Vec<Option<String>>, Vec<String>) {
        let (mut names, mut shown) = (Vec::new(), Vec::new());
        if !self.take_symbol("(") {
            return (names, shown);
        }
        while !self.is_symbol(")") && self.at < self.pieces.len() {
            let start = self.at;
            let is_expression = self.is_symbol("(");
            let name = if is_expression { None } else { self.name() };
            let mut is_plain = name.is_some();
            while !self.is_end_of_part() {
                is_plain &= self.is("asc")
                    || self.is("desc")
                    || self.is("nulls")
                    || self.is("last")
                    || self.is("first");
                self.step();
            }
            let whole = self.since(start);
            // A part of a text says nothing about the whole of it.
            shown.push(name.as_deref().map_or_else(
                || whole.to_owned(),
                |name| {
                    let rest = whole.find(['(', ' ']).map_or("", |at| &whole[at..]);
                    format!("{name}{rest}")
                },
            ));
            names.push(name.filter(|_| is_plain));
            self.take_symbol(",");
        }
        self.take_symbol(")");
        (names, shown)
    }

    fn relation(
        &mut self,
        name: String,
        schema: &str,
        table: &str,
        columns: Vec<String>,
    ) -> Option<Relation> {
        let (other_schema, other_table) = self.table_name()?;
        let (other_columns, _) = self.list();
        let mut relation = Relation {
            name,
            schema: schema.to_owned(),
            table: table.to_owned(),
            columns,
            other_schema: other_schema.unwrap_or_else(|| schema.to_owned()),
            other_table,
            other_columns: other_columns.into_iter().flatten().collect(),
            on_update: "NO ACTION".to_owned(),
            on_delete: "NO ACTION".to_owned(),
        };
        while self.is("on")
            || self.is("match")
            || self.is("deferrable")
            || self.is("not")
            || self.is("initially")
        {
            let is_delete = self.take("on delete");
            if !is_delete && !self.take("on update") {
                self.at += 1;
                self.at += usize::from(!self.is_end_of_part() && !self.is("on"));
                continue;
            }
            let rule = [
                "cascade",
                "restrict",
                "set null",
                "set default",
                "no action",
            ]
            .into_iter()
            .find(|rule| self.take(rule));
            let rule = rule.unwrap_or("no action").to_uppercase();
            if is_delete {
                relation.on_delete = rule;
            } else {
                relation.on_update = rule;
            }
        }
        Some(relation)
    }

    /// A key or a relation, as it stands in a definition or after `ADD`.
    fn constraint(&mut self, schema: &str, table: &str) -> Option<Later> {
        let mut name = String::new();
        if self.take("constraint")
            && !self.is("check")
            && !self.is("primary")
            && !self.is("foreign")
            && !self.is("unique")
        {
            name = self.name()?;
        }
        if self.take("foreign key") {
            if !self.is_symbol("(") {
                name = self.name()?;
            }
            let (columns, _) = self.list();
            self.take("references");
            let columns = columns.into_iter().flatten().collect();
            return self
                .relation(name, schema, table, columns)
                .map(Later::Relation);
        }
        let primary = self.take("primary key");
        let unique = primary || self.take("unique");
        // Elsewhere these words are names of columns like all others.
        let is_mysql = self.dialect.engine.is_mysql();
        let special = ["fulltext", "spatial"]
            .into_iter()
            .find(|word| is_mysql && self.take(word));
        let is_key = is_mysql && (self.take("key") || self.take("index"));
        if !(unique || special.is_some() || is_key) {
            return None;
        }
        while !self.is_symbol("(") && !self.is_end_of_part() {
            if self.take("using") {
                self.at += 1;
            } else {
                name = self.name()?;
            }
        }
        let (columns, shown) = self.list();
        let mut type_name = special.unwrap_or_default().to_uppercase();
        while !self.is_end_of_part() {
            if self.take("using") {
                type_name = self.name()?.to_uppercase();
            } else {
                self.step();
            }
        }
        if primary && name.is_empty() {
            "PRIMARY".clone_into(&mut name);
        }
        Some(Later::Key(Key {
            name,
            columns,
            shown,
            unique,
            primary,
            type_name,
        }))
    }

    /// The type of a column, as it is written, and the word that counts in it.
    fn type_of(&mut self) -> (String, String) {
        const FOLLOWERS: [&str; 10] = [
            "unsigned",
            "signed",
            "zerofill",
            "varying",
            "precision",
            "without",
            "with",
            "time",
            "zone",
            "large",
        ];
        const STARTS: [&str; 15] = [
            "not",
            "null",
            "default",
            "primary",
            "unique",
            "references",
            "check",
            "collate",
            "generated",
            "as",
            "constraint",
            "comment",
            "auto_increment",
            "on",
            "character",
        ];
        let start = self.at;
        let is_free = self.dialect.engine == Engine::Sqlite;
        if self.is_end_of_part() || (is_free && STARTS.iter().any(|word| self.is(word))) {
            return (String::new(), String::new());
        }
        let mut word = self.name().unwrap_or_default().to_lowercase();
        while self.take_symbol(".") {
            word = self.name().unwrap_or_default().to_lowercase();
        }
        while !self.is_end_of_part() {
            let goes_on = self.is_symbol("(")
                || self.is_symbol("[")
                || self.is_symbol("]")
                || FOLLOWERS.iter().any(|word| self.is(word))
                || (is_free && !STARTS.iter().any(|word| self.is(word)));
            // `character set` belongs to the column, and `character varying` to the type.
            if !goes_on {
                break;
            }
            for follower in ["varying", "precision"] {
                if self.is(follower) {
                    word = format!("{word} {follower}");
                }
            }
            if self.is("with") {
                word.push_str(" with");
            }
            if self.is_symbol("[") {
                word.push_str("[]");
            }
            self.step();
        }
        (self.since(start).to_owned(), word)
    }

    fn column(
        &mut self,
        inline: &mut Vec<Later>,
        place: (&str, &str),
    ) -> Option<(TableColumn, Default)> {
        let engine = self.dialect.engine;
        let name = self.name()?;
        let (type_name, word) = self.type_of();
        let kind = kind(engine, &word, &type_name);
        let mut column = TableColumn {
            name: name.clone(),
            kind,
            length: length(&type_name, &word, kind),
            choices: if engine.is_mysql() {
                // The server writes the word small, and people do not.
                type_name.split_once('(').map_or_default(|(word, list)| {
                    mysql::choices(&format!("{}({list}", word.trim().to_lowercase()))
                })
            } else {
                Vec::new()
            },
            type_name,
            nullable: true,
            default: None,
            extra: String::new(),
            generated: false,
            counts: false,
            collation: None,
            comment: String::new(),
        };
        if engine.is_mysql() && matches!(word.as_str(), "nvarchar" | "nchar") {
            // The national character set is this one, whatever the table has.
            column.collation = Some("utf8mb3".to_owned());
        }
        let mut default = Default::Missing;
        let key = |primary: bool| {
            Later::Key(Key {
                name: if primary {
                    "PRIMARY".to_owned()
                } else {
                    name.clone()
                },
                columns: vec![Some(name.clone())],
                shown: vec![name.clone()],
                unique: true,
                primary,
                type_name: String::new(),
            })
        };
        while !self.is_end_of_part() {
            if self.take("not null") {
                column.nullable = false;
            } else if self.take("auto_increment") || self.take("autoincrement") {
                "auto_increment".clone_into(&mut column.extra);
                default = Default::Count;
            } else if self.take("primary key") {
                column.nullable = false;
                inline.push(key(true));
            } else if self.take("unique") {
                self.take("key");
                inline.push(key(false));
            } else if self.take("default") {
                default = self.default(&mut column);
            } else if self.take("collate") {
                column.collation = self.name();
            } else if self.take("character set") || self.take("charset") {
                let set = self.name();
                column.collation = column.collation.or(set);
            } else if engine.is_mysql() && self.take("binary") {
                let set = column
                    .collation
                    .as_deref()
                    .and_then(|name| name.split('_').next());
                column.collation =
                    Some(set.map_or("binary".to_owned(), |set| format!("{set}_bin")));
            } else if self.take("comment") {
                column.comment = self.quoted().unwrap_or_default();
            } else if self.take("references") {
                let relation = self.relation(String::new(), place.0, place.1, vec![name.clone()]);
                inline.extend(relation.map(Later::Relation));
            } else if self.is("as")
                || self.take("generated always")
                || self.take("generated by default")
            {
                if self.take("as identity") {
                    "identity".clone_into(&mut column.extra);
                    default = Default::Count;
                } else if self.take("as") {
                    let start = self.at;
                    self.step();
                    column.generated = true;
                    column.extra = format!("generated: {}", self.since(start));
                }
            } else if self.take("on update") {
                let start = self.at;
                self.step();
                column.extra = format!("{} on update {}", column.extra, self.since(start));
            } else {
                self.step();
            }
        }
        if engine == Engine::Sqlite && word == "integer" && inline.iter().any(|later| matches!(later, Later::Key(key) if key.primary && key.columns == [Some(name.clone())])) {
            default = Default::Count;
        }
        column.extra = column.extra.trim().to_owned();
        Some((column, default))
    }

    fn default(&mut self, column: &mut TableColumn) -> Default {
        const STARTS: [&str; 14] = [
            "not",
            "null",
            "auto_increment",
            "primary",
            "unique",
            "references",
            "check",
            "collate",
            "generated",
            "comment",
            "on",
            "constraint",
            "character",
            "invisible",
        ];
        let start = self.at;
        self.step();
        while !self.is_end_of_part() && !STARTS.iter().any(|word| self.is(word)) {
            self.step();
        }
        let text = self.since(start);
        column.default = Some(text.to_owned());
        default_of(self.dialect, text)
    }

    /// Reads what follows `CREATE TABLE`. `schema` is the one that names without one belong to.
    pub(super) fn table(&mut self, schema: &str) -> Option<Definition> {
        self.take("if not exists");
        let (own, name) = self.table_name()?;
        let schema = own.unwrap_or_else(|| schema.to_owned());
        if !self.take_symbol("(") {
            return None;
        }
        let mut columns = Vec::new();
        let mut defaults = Vec::new();
        let mut later = Vec::new();
        while !self.is_symbol(")") && self.at < self.pieces.len() {
            let start = self.at;
            let is_name = self.piece()?.token == Token::Name;
            if !is_name && let Some(found) = self.constraint(&schema, &name) {
                later.push(found);
            } else {
                self.at = start;
                if !is_name
                    && ["check", "exclude using", "period for", "like", "constraint"]
                        .iter()
                        .any(|words| self.take(words))
                {
                    while !self.is_end_of_part() {
                        self.step();
                    }
                } else {
                    let (column, default) = self.column(&mut later, (&schema, &name))?;
                    columns.push(column);
                    defaults.push(default);
                }
            }
            self.take_symbol(",");
        }
        self.take_symbol(")");
        let mut names = std::collections::BTreeSet::new();
        if !columns
            .iter()
            .all(|column| names.insert(column.name.to_lowercase()))
        {
            // A server would refuse it, so nothing of it is built on.
            return None;
        }
        let mut definition = Definition {
            table: Table {
                schema,
                name,
                kind: TableKind::Table,
                storage: String::new(),
                transactional: true,
                rows: None,
                columns,
                keys: Vec::new(),
                outgoing: Vec::new(),
                incoming: Vec::new(),
                triggers: Vec::new(),
                create: self.text.to_owned(),
                comment: String::new(),
            },
            defaults,
            sequences: Vec::new(),
        };
        self.options(&mut definition.table);
        for one in later {
            definition.add(one);
        }
        Some(definition)
    }

    fn options(&mut self, table: &mut Table) {
        let mut collation = None;
        while self.at < self.pieces.len() {
            if self.take("engine") {
                self.take_symbol("=");
                table.storage = self.name().unwrap_or_default();
            } else if self.take("comment") {
                self.take_symbol("=");
                table.comment = self.quoted().unwrap_or_default();
            } else if self.take("collate") {
                self.take_symbol("=");
                collation = self.name().or(collation);
            } else if self.take("charset") {
                self.take_symbol("=");
                let set = self.name();
                collation = collation.or(set);
            } else {
                self.step();
            }
        }
        for column in &mut table.columns {
            if matches!(column.kind, Kind::Text | Kind::Choice) && column.collation.is_none() {
                column.collation.clone_from(&collation);
            }
        }
    }

    /// Reads `ALTER TABLE`, after these words.
    pub(super) fn alter(&mut self, schema: &str) -> Option<(Name, Vec<Later>)> {
        self.take("if exists");
        self.take("only");
        let (own, name) = self.table_name()?;
        let place = own.clone().unwrap_or_else(|| schema.to_owned());
        let mut found = Vec::new();
        while self.at < self.pieces.len() {
            if self.take("add") {
                let start = self.at;
                if let Some(later) = self.constraint(&place, &name) {
                    found.push(later);
                } else {
                    self.at = start;
                }
            } else if self.take("modify") || self.take("change") {
                self.take("column");
                let mut inline = Vec::new();
                if let Some((column, default)) = self.column(&mut inline, (&place, &name)) {
                    found.push(Later::Column(Box::new(column), default));
                }
            } else if self.take("alter column") {
                let column = self.name()?;
                if self.take("add generated") || (self.take("set default") && self.is("nextval")) {
                    found.push(Later::Counts(column, None));
                }
            }
            while self.at < self.pieces.len() && !self.take_symbol(",") {
                self.step();
            }
        }
        Some(((own, name), found))
    }

    /// The sequence that a definition takes its numbers from.
    pub(super) fn sequence(&mut self) -> Option<String> {
        while self.at < self.pieces.len() {
            if self.take("nextval") {
                self.take_symbol("(");
                return Some(self.quoted()?.replace('"', ""));
            }
            if self.take("sequence name") {
                let (schema, name) = self.table_name()?;
                let schema = schema.map_or_else(String::new, |schema| format!("{schema}."));
                return Some(format!("{schema}{name}"));
            }
            self.at += 1;
        }
        None
    }

    /// Reads `CREATE INDEX`, after these words.
    pub(super) fn index(&mut self, unique: bool) -> Option<(Name, Later)> {
        self.take("if not exists");
        let name = if self.is("on") {
            String::new()
        } else {
            self.table_name()?.1
        };
        self.take("on");
        self.take("only");
        let table = self.table_name()?;
        let mut type_name = String::new();
        if self.take("using") {
            type_name = self.name()?;
        }
        let (columns, shown) = self.list();
        // One over some of the rows says nothing about the others.
        let is_whole = self.at >= self.pieces.len();
        let key = Key {
            name,
            columns,
            shown,
            unique: unique && is_whole,
            primary: false,
            type_name,
        };
        Some((table, Later::Key(key)))
    }

    /// Reads `COMMENT ON`, after these words.
    pub(super) fn comment(&mut self) -> Option<(Name, Later)> {
        let is_column = self.take("column");
        if !is_column && !self.take("table") {
            return None;
        }
        let mut names = self.names();
        let column = if is_column { names.pop() } else { None };
        let table = names.pop()?;
        self.take("is");
        let text = self.quoted().unwrap_or_default();
        Some(((names.pop(), table), Later::Comment(column, text)))
    }
}

impl Definition {
    pub(super) fn add(&mut self, later: Later) {
        match later {
            Later::Key(key) => {
                if key.primary {
                    for name in key.columns.iter().flatten() {
                        if let Some(place) = self.table.column(name) {
                            self.table.columns[place].nullable = false;
                        }
                    }
                }
                self.table.keys.push(key);
            }
            Later::Relation(relation) => self.table.outgoing.push(relation),
            Later::Counts(name, sequence) => {
                if let Some(place) = self.table.column(&name) {
                    self.defaults[place] = Default::Count;
                    self.sequences
                        .extend(sequence.map(|sequence| (place, sequence)));
                }
            }
            Later::Column(column, default) => {
                if let Some(place) = self.table.column(&column.name) {
                    let nullable = self.table.columns[place].nullable && column.nullable;
                    let collation = column
                        .collation
                        .clone()
                        .or(self.table.columns[place].collation.take());
                    self.table.columns[place] = TableColumn {
                        nullable,
                        collation,
                        ..*column
                    };
                    self.defaults[place] = default;
                }
            }
            Later::Comment(None, text) => self.table.comment = text,
            Later::Comment(Some(name), text) => {
                if let Some(place) = self.table.column(&name) {
                    self.table.columns[place].comment = text;
                }
            }
        }
    }
}

/// What the words after `DEFAULT` mean.
pub(super) fn default_of(dialect: Dialect, text: &str) -> Default {
    let bare = text.split("::").next().unwrap_or(text);
    let lower = text.to_lowercase();
    let pieces = tokens(dialect, bare);
    let is_value = match pieces.as_slice() {
        [one] => {
            matches!(one.token, Token::Text | Token::Number)
                || one.is(bare, "true")
                || one.is(bare, "false")
        }
        [sign, digits] => {
            (sign.is_symbol(bare, "-") && digits.token == Token::Number)
                || (sign.token == Token::Word && digits.token == Token::Text)
        }
        _ => false,
    };
    if lower.starts_with("nextval(") {
        Default::Count
    } else if bare.eq_ignore_ascii_case("null") {
        Default::Missing
    } else if ["current_timestamp", "now()", "current_date", "current_time"]
        .iter()
        .any(|word| lower.starts_with(word))
    {
        Default::Now
    } else if is_value {
        Default::Value(bare.to_owned())
    } else {
        Default::Expression(text.to_owned())
    }
}

fn kind(engine: Engine, word: &str, whole: &str) -> Kind {
    match engine {
        Engine::Sqlite => sqlite::kind(whole),
        Engine::Postgres => {
            let short = match word {
                "smallint" => "int2",
                "integer" => "int4",
                "bigint" => "int8",
                "real" => "float4",
                "double precision" => "float8",
                "boolean" => "bool",
                "character varying" => "varchar",
                "character" => "bpchar",
                "timestamp with" => "timestamptz",
                "time with" => "timetz",
                other => other,
            };
            kind_of(short)
        }
        _ => mysql::column_kind(match word {
            "integer" => "int",
            "numeric" | "dec" | "fixed" => "decimal",
            "double precision" | "real" => "double",
            "bool" | "boolean" => "tinyint",
            "nvarchar" | "character varying" => "varchar",
            "nchar" | "character" => "char",
            other => other,
        }),
    }
}

/// How much fits, for the types that say so.
fn length(whole: &str, word: &str, kind: Kind) -> Option<u64> {
    let inside = whole
        .split_once('(')
        .and_then(|(_, rest)| rest.split([',', ')']).next());
    let said = inside.and_then(|digits| digits.trim().parse().ok());
    match (kind, word) {
        (Kind::Bit, _) | (Kind::Text | Kind::Binary, "char" | "binary" | "character") => {
            said.or(Some(1))
        }
        (Kind::Text | Kind::Binary, "tinytext" | "tinyblob") => Some(255),
        (Kind::Text | Kind::Binary, _) => said,
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn define(engine: Engine, text: &str) -> Definition {
        let mut reader = Reader::new(Dialect::new(engine, false), text);
        assert!(reader.take("create table"));
        reader.table("shop").expect("a table")
    }

    #[test]
    fn reads_a_table_of_mysql() {
        let found = define(
            Engine::MySql,
            "CREATE TABLE `a``b` (
              `id` bigint unsigned NOT NULL AUTO_INCREMENT,
              `price` decimal(12,2) DEFAULT '0.00' COMMENT 'it''s, (net)',
              `state` enum('new','it''s','a,b') CHARACTER SET latin1 COLLATE latin1_bin NOT NULL DEFAULT 'new',
              `at` timestamp NULL DEFAULT CURRENT_TIMESTAMP ON UPDATE CURRENT_TIMESTAMP,
              `twice` int GENERATED ALWAYS AS ((`id` * 2)) VIRTUAL,
              `data` longblob,
              `key` varchar(20) DEFAULT (concat('a','b')),
              `p` int NOT NULL,
              PRIMARY KEY (`id`),
              UNIQUE KEY `part` (`key`(5),`p` DESC),
              KEY `other` ((lower(`key`))) USING BTREE,
              CONSTRAINT `fk,1` FOREIGN KEY (`p`) REFERENCES `parent` (`id`) ON DELETE CASCADE ON UPDATE SET NULL,
              CONSTRAINT `c` CHECK (json_valid(`key`))
            ) ENGINE=InnoDB AUTO_INCREMENT=5 DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_0900_ai_ci COMMENT='all, of them'",
        );
        let table = &found.table;
        assert_eq!(
            (table.schema.as_str(), table.name.as_str()),
            ("shop", "a`b")
        );
        let names: Vec<&str> = table
            .columns
            .iter()
            .map(|column| column.name.as_str())
            .collect();
        assert_eq!(
            names,
            ["id", "price", "state", "at", "twice", "data", "key", "p"]
        );
        assert_eq!(table.columns[0].type_name, "bigint unsigned");
        assert_eq!(table.columns[1].comment, "it's, (net)");
        assert_eq!(table.columns[2].choices, ["new", "it's", "a,b"]);
        assert_eq!(table.columns[2].collation.as_deref(), Some("latin1_bin"));
        assert_eq!(
            table.columns[6].collation.as_deref(),
            Some("utf8mb4_0900_ai_ci")
        );
        assert!(
            table.columns[4].generated && !table.columns[0].nullable && table.columns[3].nullable
        );
        assert_eq!(found.defaults[0], Default::Count);
        assert_eq!(found.defaults[1], Default::Value("'0.00'".to_owned()));
        assert_eq!(found.defaults[3], Default::Now);
        assert!(matches!(found.defaults[6], Default::Expression(_)));
        assert_eq!(table.identity(), Some(vec![0]));
        assert_eq!(
            table.keys[1].columns,
            [None, Some("p".to_owned())],
            "a part of a text names no row"
        );
        let relation = &table.outgoing[0];
        assert_eq!(
            (relation.name.as_str(), relation.other_table.as_str()),
            ("fk,1", "parent")
        );
        assert_eq!(
            (relation.on_delete.as_str(), relation.on_update.as_str()),
            ("CASCADE", "SET NULL")
        );
        assert_eq!(
            (table.storage.as_str(), table.comment.as_str()),
            ("InnoDB", "all, of them")
        );
    }

    #[test]
    fn reads_what_people_write() {
        let found = define(
            Engine::MySql,
            "CREATE TABLE a (b ENUM ('X','y'), c NVARCHAR(9) BINARY, d TEXT COLLATE utf8mb4_bin CHARACTER SET utf8mb4) COLLATE=utf8mb4_bin CHARSET=utf8mb4",
        );
        let columns = &found.table.columns;
        assert_eq!(columns[0].choices, ["X", "y"]);
        assert_eq!((columns[1].kind, columns[1].length), (Kind::Text, Some(9)));
        let collations: Vec<Option<&str>> = columns
            .iter()
            .map(|column| column.collation.as_deref())
            .collect();
        assert_eq!(
            collations,
            [
                Some("utf8mb4_bin"),
                Some("utf8mb3_bin"),
                Some("utf8mb4_bin")
            ]
        );
    }

    #[test]
    fn reads_what_comes_later() {
        let dialect = Dialect::new(Engine::MySql, false);
        let mut found = define(Engine::MySql, "CREATE TABLE a (id int(11) NOT NULL, b int)");
        for text in [
            "ALTER TABLE `a` ADD PRIMARY KEY (`id`), ADD KEY `b` (`b`)",
            "ALTER TABLE `a` MODIFY `id` int(11) NOT NULL AUTO_INCREMENT, AUTO_INCREMENT=4",
            "ALTER TABLE a ADD CONSTRAINT f FOREIGN KEY (b) REFERENCES c (id)",
        ] {
            let mut reader = Reader::new(dialect, text);
            assert!(reader.take("alter table"));
            let (_, all) = reader.alter("shop").expect("a change");
            for one in all {
                found.add(one);
            }
        }
        assert_eq!(found.table.identity(), Some(vec![0]));
        assert_eq!((found.table.keys.len(), found.table.outgoing.len()), (2, 1));
        assert_eq!(found.defaults[0], Default::Count);
    }

    #[test]
    fn reads_a_table_of_postgres() {
        let found = define(
            Engine::Postgres,
            "CREATE TABLE public.\"Odd\" (
                id integer NOT NULL,
                Name character varying(60) DEFAULT 'x'::character varying,
                at timestamp(3) with time zone DEFAULT now(),
                list text[] DEFAULT '{}'::text[],
                mood public.mood,
                d double precision,
                b bit varying(5),
                CONSTRAINT small CHECK ((id < 100))
            )",
        );
        let table = &found.table;
        assert_eq!(
            (table.schema.as_str(), table.name.as_str()),
            ("public", "Odd")
        );
        let kinds: Vec<Kind> = table.columns.iter().map(|column| column.kind).collect();
        assert_eq!(
            kinds,
            [
                Kind::Integer,
                Kind::Text,
                Kind::Timestamp,
                Kind::Other,
                Kind::Other,
                Kind::Double,
                Kind::Other
            ]
        );
        assert_eq!(
            (table.columns[1].name.as_str(), table.columns[1].length),
            ("name", Some(60))
        );
        assert_eq!(table.columns[2].type_name, "timestamp(3) with time zone");
        assert_eq!(found.defaults[1], Default::Value("'x'".to_owned()));
        let mut reader = Reader::new(
            Dialect::new(Engine::Postgres, true),
            "CREATE UNIQUE INDEX i ON public.\"Odd\" USING btree (lower(name), id DESC) WHERE (id > 5)",
        );
        assert!(reader.take("create unique index"));
        let (name, later) = reader.index(true).expect("an index");
        assert_eq!(name, (Some("public".to_owned()), "Odd".to_owned()));
        let Later::Key(key) = later else {
            panic!("a key")
        };
        assert!(!key.unique);
        assert_eq!(key.columns, [None, Some("id".to_owned())]);
    }

    #[test]
    fn reads_a_table_of_sqlite() {
        let found = define(
            Engine::Sqlite,
            "CREATE TABLE a (id INTEGER PRIMARY KEY, b, c VARCHAR(5) NOT NULL REFERENCES d, [e f] numeric(5,2))",
        );
        let names: Vec<&str> = found
            .table
            .columns
            .iter()
            .map(|column| column.name.as_str())
            .collect();
        assert_eq!(names, ["id", "b", "c", "e f"]);
        assert_eq!(found.defaults[0], Default::Count);
        assert_eq!(found.table.identity(), Some(vec![0]));
        assert_eq!(found.table.outgoing[0].other_table, "d");
    }
}
