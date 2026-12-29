//! What a statement would do, before it is sent.

use crate::sql::lexer::{Piece, Token, tokens};
use crate::sql::quote::Dialect;
use serde::Serialize;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Effect {
    /// Changes nothing. Stopping it halfway is harmless.
    Read,
    /// Changes something, or nobody can tell.
    Write,
    /// Begins or ends a transaction, or changes only this connection.
    Session,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Danger {
    /// Changes every row.
    Update,
    /// Deletes every row.
    Delete,
    Truncate,
    Drop,
    /// What it does cannot be read, and it could change anything.
    Unsure,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Meaning {
    pub effect: Effect,
    pub danger: Option<Danger>,
    /// What the danger is about, as it was written.
    pub target: Option<String>,
}

const WRITERS: [&str; 14] = [
    "INSERT", "UPDATE", "DELETE", "REPLACE", "MERGE", "CREATE", "ALTER", "DROP", "TRUNCATE",
    "CALL", "DO", "GRANT", "REVOKE", "LOAD",
];

/// The code of a statement, with how deep in brackets each piece is.
struct Code<'a> {
    text: &'a str,
    pieces: Vec<(Piece, usize)>,
}

impl<'a> Code<'a> {
    fn new(dialect: Dialect, text: &'a str) -> Self {
        let mut depth = 0usize;
        let pieces = tokens(dialect, text)
            .into_iter()
            .filter(|piece| piece.token != Token::Executed)
            .map(|piece| {
                if piece.is_symbol(text, ")") {
                    depth = depth.saturating_sub(1);
                }
                let here = depth;
                if piece.is_symbol(text, "(") {
                    depth += 1;
                }
                (piece, here)
            })
            .collect();
        Self { text, pieces }
    }

    fn has(&self, words: &[&str]) -> bool {
        self.pieces
            .iter()
            .any(|(piece, _)| words.iter().any(|word| piece.is(self.text, word)))
    }

    fn outer(&self, word: &str) -> Option<usize> {
        self.pieces
            .iter()
            .position(|(piece, depth)| *depth == 0 && piece.is(self.text, word))
    }

    /// A name with its schema, from piece `at` on.
    fn name(&self, at: usize) -> Option<String> {
        let mut end = None;
        let mut wants_name = true;
        for (piece, _) in self.pieces.get(at..)? {
            let is_name = matches!(piece.token, Token::Word | Token::Name);
            if wants_name != is_name || (!wants_name && !piece.is_symbol(self.text, ".")) {
                break;
            }
            end = Some(piece.end);
            wants_name = !wants_name;
        }
        Some(self.text[self.pieces.get(at)?.0.start..end?].to_owned())
    }

    /// Goes over words that can stand before a name.
    fn after(&self, mut at: usize, words: &[&str]) -> usize {
        while self
            .pieces
            .get(at)
            .is_some_and(|(piece, _)| words.iter().any(|word| piece.is(self.text, word)))
        {
            at += 1;
        }
        at
    }

    /// Every row is meant: there is no condition, or it names no column.
    fn means_every_row(&self) -> bool {
        const ENDS: [&str; 4] = ["ORDER", "LIMIT", "RETURNING", "GROUP"];
        const CONSTANTS: [&str; 5] = ["TRUE", "FALSE", "NOT", "AND", "OR"];
        let Some(start) = self.outer("WHERE") else {
            return true;
        };
        self.pieces[start + 1..]
            .iter()
            .take_while(|(piece, depth)| {
                *depth > 0 || !ENDS.iter().any(|word| piece.is(self.text, word))
            })
            .all(|(piece, _)| match piece.token {
                Token::Name => false,
                Token::Word => CONSTANTS.iter().any(|word| piece.is(self.text, word)),
                _ => true,
            })
    }
}

const STARTS: [&str; 8] = [
    "SELECT", "WITH", "INSERT", "UPDATE", "DELETE", "REPLACE", "TABLE", "VALUES",
];

impl Code<'_> {
    fn word_at(&self, at: usize) -> String {
        self.pieces.get(at).map_or_else(String::new, |(piece, _)| {
            self.text[piece.start..piece.end].to_ascii_uppercase()
        })
    }

    /// For `EXPLAIN`, `ANALYZE` and `SET STATEMENT ... FOR`: where the statement that they wrap begins, and whether
    /// it is carried out.
    fn wrapped(&self, first: &str) -> Option<(usize, bool)> {
        match first {
            "EXPLAIN" => {
                let mut analyses = false;
                for (at, (piece, depth)) in self.pieces.iter().enumerate().skip(1) {
                    if piece.is(self.text, "ANALYZE") || piece.is(self.text, "ANALYSE") {
                        analyses = true;
                    }
                    if *depth == 0 && STARTS.iter().any(|word| piece.is(self.text, word)) {
                        return Some((at, analyses));
                    }
                }
                None
            }
            "ANALYZE" | "ANALYSE" => {
                let mut at = 1;
                if self.word_at(at) == "FORMAT" {
                    at += 3;
                }
                STARTS
                    .contains(&self.word_at(at).as_str())
                    .then_some((at, true))
            }
            "SET" if self.word_at(1) == "STATEMENT" => {
                let at = self.outer("FOR")? + 1;
                (at < self.pieces.len()).then_some((at, true))
            }
            _ => None,
        }
    }

    /// What an `EXPLAIN`, `ANALYZE` or `SET STATEMENT ... FOR` comes to: that of the statement inside when it is run.
    fn through_wrapper(&self, dialect: Dialect) -> Option<Meaning> {
        let (first, _) = self
            .pieces
            .iter()
            .find(|(piece, _)| !piece.is_symbol(self.text, "("))?;
        let first_word = self.text[first.start..first.end].to_ascii_uppercase();
        if !matches!(
            first_word.as_str(),
            "EXPLAIN" | "ANALYZE" | "ANALYSE" | "SET"
        ) {
            return None;
        }
        let at = self
            .pieces
            .first()
            .filter(|(piece, _)| !piece.is_symbol(self.text, "("));
        match (at.and(self.wrapped(&first_word)), first_word.as_str()) {
            (Some((_, false)), _) => Some(Meaning {
                effect: Effect::Read,
                danger: None,
                target: None,
            }),
            (Some((at, true)), _) => Some(classify(dialect, &self.text[self.pieces[at].0.start..])),
            (None, "EXPLAIN") if self.has(&["ANALYZE", "ANALYSE"]) => Some(Meaning {
                effect: Effect::Write,
                danger: Some(Danger::Unsure),
                target: None,
            }),
            _ => None,
        }
    }

    /// The first `DELETE` or `UPDATE` of every bracket in a `WITH` that has a condition on no column.
    fn hidden_danger(&self, dialect: Dialect) -> Option<Meaning> {
        for (at, (piece, depth)) in self.pieces.iter().enumerate() {
            let begins = at > 0 && self.pieces[at - 1].0.is_symbol(self.text, "(");
            if *depth == 0
                || !begins
                || !(piece.is(self.text, "DELETE") || piece.is(self.text, "UPDATE"))
            {
                continue;
            }
            let end = self.pieces[at..]
                .iter()
                .find(|(_, inner)| inner < depth)
                .map_or(self.text.len(), |(closing, _)| closing.start);
            let inner = classify(dialect, &self.text[piece.start..end]);
            if inner.danger.is_some() {
                return Some(inner);
            }
        }
        None
    }
}

/// What one statement would do.
pub fn classify(dialect: Dialect, statement: &str) -> Meaning {
    let code = Code::new(dialect, statement);
    if let Some(meaning) = code.through_wrapper(dialect) {
        return meaning;
    }
    let first = code
        .pieces
        .iter()
        .find(|(piece, _)| !piece.is_symbol(statement, "("))
        .map_or_default(|(piece, _)| statement[piece.start..piece.end].to_ascii_uppercase());
    let mut danger = None;
    let mut target = None;
    let effect = match first.as_str() {
        "SELECT" | "TABLE" | "VALUES" if !code.has(&["INTO"]) => Effect::Read,
        "WITH" if !code.has(&WRITERS) && !code.has(&["INTO"]) => Effect::Read,
        "SHOW" | "DESCRIBE" | "DESC" | "HELP" => Effect::Read,
        "EXPLAIN" if !(code.has(&["ANALYZE", "ANALYSE"]) && code.has(&WRITERS)) => Effect::Read,
        "ANALYZE" if code.has(&["SELECT"]) && !code.has(&WRITERS) => Effect::Read,
        "BEGIN" | "START" | "COMMIT" | "ROLLBACK" | "SAVEPOINT" | "RELEASE" | "USE" | "END"
        | "RESET" => Effect::Session,
        "SET" if !code.has(&["GLOBAL", "PERSIST", "PERSIST_ONLY", "PASSWORD"]) => Effect::Session,
        _ => Effect::Write,
    };
    if let Some(at) = code.outer("UPDATE")
        && matches!(first.as_str(), "UPDATE" | "WITH")
        && code.means_every_row()
    {
        danger = Some(Danger::Update);
        target = code.name(code.after(at + 1, &["LOW_PRIORITY", "IGNORE", "ONLY"]));
    }
    if let Some(at) = code.outer("DELETE")
        && matches!(first.as_str(), "DELETE" | "WITH")
        && code.means_every_row()
    {
        danger = Some(Danger::Delete);
        let words = ["LOW_PRIORITY", "QUICK", "IGNORE", "FROM", "ONLY"];
        target = code.name(code.after(at + 1, &words));
    }
    if first == "TRUNCATE" {
        danger = Some(Danger::Truncate);
        target = code.name(code.after(1, &["TABLE", "ONLY"]));
    }
    if first == "DROP" {
        danger = Some(Danger::Drop);
        let words = [
            "TABLE",
            "DATABASE",
            "SCHEMA",
            "VIEW",
            "INDEX",
            "TEMPORARY",
            "MATERIALIZED",
            "IF",
            "EXISTS",
            "PROCEDURE",
            "FUNCTION",
            "TRIGGER",
            "EVENT",
            "USER",
            "ROLE",
        ];
        target = code.name(code.after(1, &words));
    }
    if first == "ALTER" && code.has(&["DROP"]) {
        danger = Some(Danger::Drop);
        target = code.name(code.after(1, &["TABLE", "IGNORE", "ONLINE", "IF", "EXISTS", "ONLY"]));
    }
    if danger.is_none()
        && first == "WITH"
        && let Some(hidden) = code.hidden_danger(dialect)
    {
        danger = hidden.danger;
        target = hidden.target;
    }
    Meaning {
        effect,
        danger,
        target,
    }
}

/// A statement that a connection for reading may not send: one that could change something, or that gives writing back to the session.
pub fn breaks_read_only(dialect: Dialect, statement: &str) -> bool {
    if classify(dialect, statement).effect == Effect::Write {
        return true;
    }
    if statement.to_ascii_uppercase().contains("U&\"") {
        return true;
    }
    let code = Code::new(dialect, statement);
    let first = code.pieces.first().map(|(piece, _)| piece);
    if first.is_some_and(|piece| piece.is(statement, "RESET")) && code.has(&["ALL"]) {
        return true;
    }
    code.pieces.iter().any(|(piece, _)| {
        let word = statement[piece.start..piece.end].to_ascii_uppercase();
        let is_text = matches!(piece.token, Token::Word | Token::Name | Token::Text);
        (piece.token == Token::Word && word == "WRITE")
            || (is_text
                && ["TRANSACTION_READ_ONLY", "TX_READ_ONLY", "SET_CONFIG"]
                    .iter()
                    .any(|hint| word.contains(hint)))
    })
}

/// A statement as the hiding of passwords reads it.
struct Reading<'a> {
    text: &'a str,
    pieces: Vec<Piece>,
}

impl Reading<'_> {
    /// The piece at `at` in capitals, or nothing.
    fn word(&self, at: usize) -> String {
        self.pieces.get(at).map_or_else(String::new, |piece| {
            self.text[piece.start..piece.end].to_ascii_uppercase()
        })
    }

    fn is_text(&self, at: usize) -> bool {
        self.pieces
            .get(at)
            .is_some_and(|piece| piece.token == Token::Text)
    }

    fn is_symbol(&self, at: usize, symbol: &str) -> bool {
        self.pieces
            .get(at)
            .is_some_and(|piece| piece.is_symbol(self.text, symbol))
    }

    /// The text of the piece without its quotes.
    fn inside(&self, at: usize) -> &str {
        self.pieces.get(at).map_or("", |piece| {
            let whole = &self.text[piece.start..piece.end];
            let start = whole.find(['\'', '"']).map_or(0, |quote| quote + 1);
            whole
                .get(start..whole.len().saturating_sub(1))
                .unwrap_or("")
        })
    }
}

/// A text that is all `key=value` pairs with a password among them, or one address with a password in it.
fn has_password_in_connection(text: &str) -> bool {
    let mut plain = text.trim().to_owned();
    while let Some(at) = plain.find(" =").or_else(|| plain.find("= ")) {
        plain.replace_range(at..=at + 1, "=");
    }
    if let Some((scheme, rest)) = plain.split_once("://") {
        let login = rest.split(['/', '?']).next().unwrap_or("");
        return !scheme.is_empty()
            && !plain.contains(char::is_whitespace)
            && login
                .split_once('@')
                .is_some_and(|(user, _)| user.contains(':'));
    }
    let mut has_password = false;
    for part in plain.split_whitespace() {
        let Some((key, _)) = part.split_once('=') else {
            return false;
        };
        has_password |= ["password", "passwd", "pwd"].contains(&key.to_ascii_lowercase().as_str());
    }
    has_password
}

impl Reading<'_> {
    /// `PASSWORD ( 'x' )` from `at`: the place of the text.
    fn in_brackets(&self, at: usize) -> Option<usize> {
        (self.is_symbol(at, "(") && self.is_text(at + 1) && self.is_symbol(at + 2, ")"))
            .then_some(at + 1)
    }

    /// The text that a password is, after `BY`, `AS`, `USING` or `REPLACE`: also after `PASSWORD`, or in its brackets.
    fn given(&self, at: usize) -> Option<usize> {
        if self.is_text(at) {
            return Some(at);
        }
        if matches!(self.word(at).as_str(), "PASSWORD" | "OLD_PASSWORD") {
            return if self.is_text(at + 1) {
                Some(at + 1)
            } else {
                self.in_brackets(at + 1)
            };
        }
        None
    }

    fn account(&self, start: usize, places: &mut Vec<usize>) {
        let mut is_identified = false;
        for at in start..self.pieces.len() {
            let word = self.word(at);
            match word.as_str() {
                "IDENTIFIED" => is_identified = true,
                "BY" | "AS" | "USING" | "REPLACE" if is_identified => {
                    places.extend(self.given(at + 1));
                }
                "PASSWORD" if self.is_text(at + 1) => places.push(at + 1),
                _ => {}
            }
        }
    }

    fn set_password(&self, places: &mut Vec<usize>) {
        let Some(equals) = (2..self.pieces.len()).find(|at| self.is_symbol(*at, "=")) else {
            return;
        };
        places.extend(self.given(equals + 1));
        for at in equals + 1..self.pieces.len() {
            if self.word(at) == "REPLACE" {
                places.extend(self.given(at + 1));
            }
        }
    }

    fn options(&self, places: &mut Vec<usize>) {
        for at in 0..self.pieces.len() {
            if self.word(at) == "PASSWORD" && self.is_text(at + 1) {
                places.push(at + 1);
            }
        }
    }

    fn connection(&self, places: &mut Vec<usize>) {
        for at in 0..self.pieces.len() {
            if self.word(at) != "CONNECTION" {
                continue;
            }
            let text = if self.is_symbol(at + 1, "=") {
                at + 2
            } else {
                at + 1
            };
            if self.is_text(text) && has_password_in_connection(self.inside(text)) {
                places.push(text);
            }
        }
    }

    fn replication(&self, places: &mut Vec<usize>) {
        for at in 0..self.pieces.len() {
            if matches!(
                self.word(at).as_str(),
                "MASTER_PASSWORD" | "SOURCE_PASSWORD" | "PASSWORD"
            ) && self.is_symbol(at + 1, "=")
                && self.is_text(at + 2)
            {
                places.push(at + 2);
            }
        }
    }

    /// Functions that take a password, in any statement.
    fn functions(&self, places: &mut Vec<usize>) {
        for at in 0..self.pieces.len() {
            match self.word(at).as_str() {
                "PASSWORD" | "OLD_PASSWORD" => places.extend(self.in_brackets(at + 1)),
                "DBLINK_CONNECT" | "DBLINK_CONNECT_U" | "DBLINK" if self.is_symbol(at + 1, "(") => {
                    for text in [at + 2, at + 4] {
                        if self.is_text(text) && has_password_in_connection(self.inside(text)) {
                            places.push(text);
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

/// The statement for the history, without the passwords. Only a text that stands where the grammar of a statement
/// that sets a password puts one is hidden: after `IDENTIFIED BY`, `PASSWORD`, `USING`, `REPLACE` and `AS` in
/// `CREATE USER`, `ALTER USER`, `CREATE ROLE`, `ALTER ROLE` and `GRANT`; in `SET PASSWORD`; in the options of a
/// server or a user mapping; after `MASTER_PASSWORD` and `SOURCE_PASSWORD`; in the address of a subscription or a
/// federated table, and in the brackets of `PASSWORD()` and `dblink_connect()`. Whatever else a statement holds
/// stays as it is.
pub fn without_secrets(dialect: Dialect, statement: &str) -> String {
    let reading = Reading {
        text: statement,
        pieces: tokens(dialect, statement),
    };
    let mut places = Vec::new();
    let mut at = 1;
    match reading.word(0).as_str() {
        "CREATE" | "ALTER" => {
            if reading.word(at) == "OR" && reading.word(at + 1) == "REPLACE" {
                at += 2;
            }
            match (reading.word(at).as_str(), reading.word(at + 1).as_str()) {
                ("USER", "MAPPING") | ("SERVER", _) => reading.options(&mut places),
                ("USER" | "ROLE" | "GROUP", _) => reading.account(at + 1, &mut places),
                ("SUBSCRIPTION" | "TABLE", _) => reading.connection(&mut places),
                _ => {}
            }
        }
        "SET" if reading.word(1) == "PASSWORD" => reading.set_password(&mut places),
        "GRANT" => reading.account(1, &mut places),
        "CHANGE" if matches!(reading.word(1).as_str(), "MASTER" | "REPLICATION") => {
            reading.replication(&mut places);
        }
        "START" if matches!(reading.word(1).as_str(), "REPLICA" | "SLAVE") => {
            reading.replication(&mut places);
        }
        _ => {}
    }
    reading.functions(&mut places);
    places.sort_unstable();
    places.dedup();
    let mut clean = String::with_capacity(statement.len());
    let mut done = 0;
    for place in places {
        let piece = reading.pieces[place];
        clean.push_str(&statement[done..piece.start]);
        clean.push_str("'***'");
        done = piece.end;
    }
    clean.push_str(&statement[done..]);
    clean
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::Engine;

    fn of(statement: &str) -> Meaning {
        classify(Dialect::new(Engine::MySql, false), statement)
    }

    fn of_in(dialect: Dialect, statement: &str) -> Meaning {
        classify(dialect, statement)
    }

    #[test]
    fn finds_changes_of_every_row() {
        for (statement, danger, target) in [
            ("UPDATE a SET x = 1", Danger::Update, "a"),
            (
                "update low_priority `a b`.c set x = (SELECT 1 FROM d WHERE e = 1)",
                Danger::Update,
                "`a b`.c",
            ),
            ("DELETE FROM a", Danger::Delete, "a"),
            ("DELETE FROM a WHERE 1", Danger::Delete, "a"),
            (
                "DELETE FROM a WHERE (1 = 1) OR 'x' ORDER BY id LIMIT 5",
                Danger::Delete,
                "a",
            ),
            (
                "DELETE /* WHERE id = 1 */ FROM a -- WHERE id = 1",
                Danger::Delete,
                "a",
            ),
            ("/*!50000 DELETE FROM a */", Danger::Delete, "a"),
            (
                "WITH x AS (SELECT 1 FROM b WHERE c = 1) DELETE FROM a",
                Danger::Delete,
                "a",
            ),
            ("TRUNCATE a", Danger::Truncate, "a"),
            ("TRUNCATE TABLE a.b", Danger::Truncate, "a.b"),
            ("DROP TABLE IF EXISTS a", Danger::Drop, "a"),
            ("ALTER TABLE a DROP COLUMN b", Danger::Drop, "a"),
        ] {
            let meaning = of(statement);
            assert_eq!(meaning.danger, Some(danger), "{statement}");
            assert_eq!(meaning.target.as_deref(), Some(target), "{statement}");
            assert_eq!(meaning.effect, Effect::Write, "{statement}");
        }
    }

    #[test]
    fn looks_past_what_wraps_a_statement() {
        for engine in [Engine::MySql, Engine::Postgres] {
            let dialect = Dialect::new(engine, false);
            for (statement, danger, target) in [
                (
                    "EXPLAIN ANALYZE DELETE FROM ea",
                    Some(Danger::Delete),
                    Some("ea"),
                ),
                (
                    "explain (analyze, buffers) delete from ea",
                    Some(Danger::Delete),
                    Some("ea"),
                ),
                (
                    "EXPLAIN /* c */ ANALYZE /* d */ UPDATE ea SET a = 1",
                    Some(Danger::Update),
                    Some("ea"),
                ),
                ("ANALYZE DELETE FROM t", Some(Danger::Delete), Some("t")),
                (
                    "ANALYZE FORMAT=JSON DELETE FROM t",
                    Some(Danger::Delete),
                    Some("t"),
                ),
                (
                    "SET STATEMENT max_statement_time=1 FOR DELETE FROM t",
                    Some(Danger::Delete),
                    Some("t"),
                ),
                (
                    "WITH x AS (DELETE FROM t RETURNING *) SELECT * FROM x",
                    Some(Danger::Delete),
                    Some("t"),
                ),
                (
                    "WITH x AS /* c */ ( /* d */ DELETE FROM t RETURNING *) SELECT 1",
                    Some(Danger::Delete),
                    Some("t"),
                ),
                (
                    "WITH a AS (SELECT 1), x AS (UPDATE t SET b = 1 RETURNING *) SELECT 1",
                    Some(Danger::Update),
                    Some("t"),
                ),
                (
                    "WITH a AS (WITH b AS (DELETE FROM t RETURNING *) SELECT 1) SELECT 1",
                    Some(Danger::Delete),
                    Some("t"),
                ),
                ("EXPLAIN ANALYZE", Some(Danger::Unsure), None),
                ("EXPLAIN DELETE FROM ea", None, None),
                ("EXPLAIN ANALYZE DELETE FROM ea WHERE id = 1", None, None),
                (
                    "WITH x AS (DELETE FROM t WHERE id = 1 RETURNING *) SELECT 1",
                    None,
                    None,
                ),
                (
                    "WITH x AS (SELECT * FROM t FOR UPDATE) SELECT 1",
                    None,
                    None,
                ),
            ] {
                let meaning = of_in(dialect, statement);
                assert_eq!(meaning.danger, danger, "{statement}");
                assert_eq!(meaning.target.as_deref(), target, "{statement}");
            }
            assert_eq!(
                of_in(dialect, "EXPLAIN DELETE FROM ea").effect,
                Effect::Read
            );
            assert_eq!(
                of_in(dialect, "ANALYZE DELETE FROM t").effect,
                Effect::Write
            );
            assert_eq!(
                of_in(dialect, "SET STATEMENT a=1 FOR DELETE FROM t").effect,
                Effect::Write
            );
        }
    }

    #[test]
    fn leaves_ordinary_changes_alone() {
        for statement in [
            "UPDATE a SET x = 1 WHERE id = 1",
            "DELETE FROM a WHERE `id` IN (1, 2)",
            "DELETE a FROM a JOIN b ON a.id = b.id WHERE b.x = 1",
            "INSERT INTO a VALUES ('DELETE FROM a')",
            "INSERT INTO a (x) VALUES (1) ON DUPLICATE KEY UPDATE x = 2",
            "CREATE TABLE a (b INT)",
        ] {
            assert_eq!(of(statement).danger, None, "{statement}");
            assert_eq!(of(statement).effect, Effect::Write, "{statement}");
        }
    }

    #[test]
    fn only_calls_a_read_what_certainly_is_one() {
        for statement in [
            "SELECT 1",
            "(SELECT 1) UNION (SELECT 2)",
            "with a as (select 1) select * from a",
            "SHOW TABLES",
            "EXPLAIN DELETE FROM a",
        ] {
            assert_eq!(of(statement).effect, Effect::Read, "{statement}");
        }
        for statement in [
            "SELECT 1 INTO OUTFILE '/tmp/x'",
            "WITH a AS (DELETE FROM b RETURNING *) SELECT * FROM a",
            "EXPLAIN ANALYZE DELETE FROM a",
            "CALL p()",
            "SET GLOBAL x = 1",
            "",
            "SOMETHING NEW",
        ] {
            assert_eq!(of(statement).effect, Effect::Write, "{statement}");
        }
        assert_eq!(of("START TRANSACTION").effect, Effect::Session);
    }

    #[test]
    fn a_connection_for_reading_stays_one() {
        for engine in [Engine::MySql, Engine::Postgres] {
            let dialect = Dialect::new(engine, false);
            for statement in [
                "UPDATE a SET n = 1",
                "SET GLOBAL x = 1",
                "SET SESSION TRANSACTION READ WRITE",
                "START TRANSACTION READ WRITE",
                "BEGIN /* a */ READ WRITE",
                "SET @@session.transaction_read_only = 0",
                "SET SESSION tx_read_only = OFF",
                "SET default_transaction_read_only = off",
                "SET \"Default_Transaction_Read_Only\" TO off",
                "RESET default_transaction_read_only",
                "RESET ALL",
                "SELECT set_config('default_transaction_read_only', 'off', false)",
                "SELECT \"set_config\"('x', 'off', false)",
                "SET U&\"default_transaction_read\\005fonly\" TO off",
                "set u&\"x\" = 1",
                "SET SESSION CHARACTERISTICS AS TRANSACTION READ WRITE",
            ] {
                assert!(breaks_read_only(dialect, statement), "{statement}");
            }
            for statement in [
                "SELECT * FROM a WHERE mode = 'write'",
                "SELECT @@global.read_only",
                "SHOW VARIABLES LIKE 'read_only'",
                "START TRANSACTION READ ONLY",
                "BEGIN",
                "COMMIT",
                "USE a",
                "SET search_path = b",
                "SET NAMES utf8mb4",
            ] {
                assert!(!breaks_read_only(dialect, statement), "{statement}");
            }
        }
    }

    /// Every statement of the documentation of the three servers that can hold a password. The second field says
    /// which dialect reads it: 1 for both, 2 for `PostgreSQL` only.
    const WITH_PASSWORDS: [(&str, u8); 58] = [
        ("CREATE USER 'a'@'h' IDENTIFIED BY 'marker'", 1),
        (
            "CREATE USER IF NOT EXISTS 'a'@'h' IDENTIFIED BY 'marker'",
            1,
        ),
        ("CREATE USER 'a'@'h' IDENTIFIED BY PASSWORD '*marker'", 1),
        (
            "CREATE USER 'a'@'h' IDENTIFIED WITH caching_sha2_password BY 'marker'",
            1,
        ),
        (
            "CREATE USER 'a'@'h' IDENTIFIED WITH mysql_native_password AS '*marker'",
            1,
        ),
        (
            "CREATE USER 'a'@'h' IDENTIFIED WITH x INITIAL AUTHENTICATION IDENTIFIED BY 'marker'",
            1,
        ),
        (
            "CREATE USER 'a'@'h' IDENTIFIED BY 'marker' AND IDENTIFIED WITH x AS 'marker'",
            1,
        ),
        (
            "ALTER USER 'a'@'h' IDENTIFIED BY 'marker' REPLACE 'marker' RETAIN CURRENT PASSWORD",
            1,
        ),
        ("ALTER USER USER() IDENTIFIED BY 'marker'", 1),
        (
            "ALTER USER 'a'@'h' IDENTIFIED WITH x BY 'marker' PASSWORD EXPIRE",
            1,
        ),
        (
            "ALTER USER 'a'@'h' 2 FACTOR IDENTIFIED WITH x AS 'marker'",
            1,
        ),
        ("SET PASSWORD = 'marker'", 1),
        ("SET PASSWORD FOR 'a'@'h' = 'marker'", 1),
        ("SET PASSWORD FOR 'a'@'h' = 'marker' REPLACE 'marker'", 1),
        ("SET PASSWORD = PASSWORD('marker')", 1),
        ("SET PASSWORD FOR 'a'@'h' = PASSWORD('marker')", 1),
        ("SET PASSWORD FOR a = OLD_PASSWORD('marker')", 1),
        ("GRANT ALL ON *.* TO 'a'@'h' IDENTIFIED BY 'marker'", 1),
        (
            "GRANT USAGE ON *.* TO a IDENTIFIED BY PASSWORD '*marker'",
            1,
        ),
        (
            "CREATE USER 'a'@'%' IDENTIFIED VIA ed25519 USING PASSWORD('marker')",
            1,
        ),
        (
            "CREATE USER 'a'@'%' IDENTIFIED VIA mysql_native_password USING '*marker'",
            1,
        ),
        (
            "CREATE USER a IDENTIFIED VIA unix_socket OR mysql_native_password USING PASSWORD('marker')",
            1,
        ),
        (
            "ALTER USER a IDENTIFIED VIA parsec USING PASSWORD('marker')",
            1,
        ),
        ("CREATE OR REPLACE USER a IDENTIFIED BY 'marker'", 1),
        (
            "CHANGE MASTER TO MASTER_HOST='h', MASTER_USER='u', MASTER_PASSWORD='marker'",
            1,
        ),
        ("CHANGE REPLICATION SOURCE TO SOURCE_PASSWORD='marker'", 1),
        (
            "START REPLICA USER='u' PASSWORD='marker' DEFAULT_AUTH='x'",
            1,
        ),
        ("START SLAVE USER='u' PASSWORD='marker'", 1),
        (
            "CREATE SERVER s FOREIGN DATA WRAPPER mysql OPTIONS (HOST 'h', USER 'u', PASSWORD 'marker')",
            1,
        ),
        ("ALTER SERVER s OPTIONS (PASSWORD 'marker')", 1),
        (
            "CREATE TABLE t (a INT) ENGINE=FEDERATED CONNECTION='mysql://u:marker@h:3306/db/t'",
            1,
        ),
        ("ALTER TABLE t CONNECTION='mysql://u:marker@h/db/t'", 1),
        (
            "CREATE TABLE t (a INT) ENGINE=CONNECT TABLE_TYPE=MYSQL CONNECTION='mysql://u:marker@h/db/t'",
            1,
        ),
        (
            "UPDATE mysql.user SET authentication_string = PASSWORD('marker') WHERE User = 'a'",
            1,
        ),
        (
            "INSERT INTO mysql.user (Host, User, Password) VALUES ('h', 'a', PASSWORD('marker'))",
            1,
        ),
        ("SELECT PASSWORD('marker')", 1),
        ("CREATE ROLE a LOGIN PASSWORD 'marker'", 1),
        ("CREATE USER a WITH PASSWORD 'marker'", 1),
        ("CREATE USER a WITH ENCRYPTED PASSWORD 'marker'", 1),
        ("CREATE GROUP g PASSWORD 'marker'", 1),
        ("ALTER ROLE a UNENCRYPTED PASSWORD 'marker'", 1),
        ("ALTER ROLE a WITH PASSWORD $$marker$$", 2),
        ("ALTER USER a PASSWORD E'marker'", 2),
        ("ALTER ROLE a PASSWORD $x$marker$x$", 2),
        (
            "CREATE USER MAPPING FOR a SERVER s OPTIONS (user 'u', password 'marker')",
            1,
        ),
        (
            "ALTER USER MAPPING FOR a SERVER s OPTIONS (SET password 'marker')",
            1,
        ),
        (
            "CREATE SERVER s FOREIGN DATA WRAPPER postgres_fdw OPTIONS (host 'h', password 'marker')",
            1,
        ),
        (
            "CREATE SUBSCRIPTION s CONNECTION 'host=h user=u password=marker dbname=d' PUBLICATION p",
            1,
        ),
        (
            "ALTER SUBSCRIPTION s CONNECTION 'host=h password=marker'",
            1,
        ),
        ("SELECT dblink_connect('host=h user=u password=marker')", 1),
        ("SELECT dblink_connect('c', 'host=h password = marker')", 1),
        (
            "SELECT * FROM dblink('host=h password=marker', 'select 1') AS t(a int)",
            1,
        ),
        ("SET PASSWORD FOR 'a'@'h' = PASSWORD('marker')", 1),
        (
            "ALTER USER 'm1'@'%' IDENTIFIED BY '***' REPLACE 'marker'",
            1,
        ),
        (
            "CREATE USER 'a'@'h' IDENTIFIED BY 'marker' PASSWORD EXPIRE INTERVAL 30 DAY",
            1,
        ),
        (
            "ALTER USER 'a'@'h' IDENTIFIED WITH sha256_password BY 'marker'",
            1,
        ),
        (
            "ALTER USER a IDENTIFIED BY 'marker' DISCARD OLD PASSWORD",
            1,
        ),
        (
            "CREATE SUBSCRIPTION s CONNECTION 'postgresql://u:marker@h/db' PUBLICATION p",
            1,
        ),
    ];

    #[test]
    fn hides_the_password_of_every_statement_that_can_hold_one() {
        for engine in [Engine::MySql, Engine::Postgres] {
            let dialect = Dialect::new(engine, false);
            for (statement, readers) in WITH_PASSWORDS {
                if readers == 2 && engine != Engine::Postgres {
                    continue;
                }
                let clean = without_secrets(dialect, statement);
                assert!(!clean.contains("marker"), "{statement}");
                assert!(clean.contains("'***'"), "{statement}");
            }
        }
        let dialect = Dialect::new(Engine::MySql, false);
        let clean = without_secrets(dialect, "SET PASSWORD FOR 'a'@'h' = PASSWORD('marker')");
        assert_eq!(clean, "SET PASSWORD FOR 'a'@'h' = PASSWORD('***')");
        let clean = without_secrets(
            dialect,
            "ALTER USER 'm1'@'%' IDENTIFIED BY 'x' REPLACE 'marker'",
        );
        assert!(clean.starts_with("ALTER USER 'm1'@'%' IDENTIFIED BY"));
    }

    #[test]
    fn leaves_ordinary_statements_alone() {
        let queries = include_str!("../../tests/ordinary-queries.txt");
        let lines: Vec<&str> = queries.lines().collect();
        assert!(lines.len() >= 200, "{}", lines.len());
        for engine in [Engine::MySql, Engine::Postgres] {
            let dialect = Dialect::new(engine, false);
            for statement in &lines {
                assert_eq!(
                    without_secrets(dialect, statement),
                    *statement,
                    "{statement}"
                );
            }
        }
    }
}
