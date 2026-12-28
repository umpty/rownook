//! What a statement would do, before it is sent.

use crate::session::Engine;
use crate::sql::lexer::{Piece, Token, tokens};
use crate::sql::quote::Dialect;
use crate::sql::split::split;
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

/// A text of a tab without the secrets of its statements, for the file in which unfinished texts are kept. The
/// dialect of the connection is not known there, so both are tried.
pub fn draft_without_secrets(text: &str) -> String {
    let mut text = text.to_owned();
    for engine in [Engine::MySql, Engine::Postgres] {
        let dialect = Dialect::new(engine, false);
        let mut clean = String::with_capacity(text.len());
        let mut at = 0;
        for span in split(dialect, &text) {
            clean.push_str(&text[at..span.start]);
            clean.push_str(&without_secrets(dialect, &text[span.start..span.end]));
            at = span.end;
        }
        clean.push_str(&text[at..]);
        text = clean;
    }
    text
}

/// The statement without anything that could be a password, for the history.
pub fn without_secrets(dialect: Dialect, statement: &str) -> String {
    const HINTS: [&str; 10] = [
        "IDENTIFIED",
        "OPTIONS",
        "PASSWORD",
        "MASTER_PASSWORD",
        "SOURCE_PASSWORD",
        "ENCRYPTED",
        "AES_ENCRYPT",
        "AES_DECRYPT",
        "SECRET",
        "CREDENTIAL",
    ];
    const OBJECTS: [&str; 6] = ["USER", "ROLE", "GROUP", "SERVER", "SUBSCRIPTION", "LOGIN"];
    let pieces = tokens(dialect, statement);
    let starts: Vec<String> = pieces
        .iter()
        .filter(|piece| piece.token == Token::Word)
        .take(5)
        .map(|piece| statement[piece.start..piece.end].to_ascii_uppercase())
        .collect();
    let about_accounts = matches!(starts.first().map(String::as_str), Some("CREATE" | "ALTER"))
        && starts[1..]
            .iter()
            .any(|word| OBJECTS.contains(&word.as_str()))
        || starts.first().is_some_and(|word| word == "SET")
            && starts.get(1).is_some_and(|word| word.starts_with("PASS"));
    let has_hint = about_accounts
        || pieces.iter().any(|piece| {
            let word = statement[piece.start..piece.end].to_ascii_uppercase();
            match piece.token {
                Token::Word => HINTS.iter().any(|hint| word.contains(hint)),
                Token::Text => ["PASSWORD", "PASSWD", "PWD"]
                    .iter()
                    .any(|hint| word.contains(hint)),
                _ => false,
            }
        });
    if !has_hint {
        return statement.to_owned();
    }
    let mut clean = String::with_capacity(statement.len());
    let mut at = 0;
    for piece in pieces.iter().filter(|piece| piece.token == Token::Text) {
        clean.push_str(&statement[at..piece.start]);
        clean.push_str("'***'");
        at = piece.end;
    }
    clean.push_str(&statement[at..]);
    clean
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn keeps_passwords_out() {
        let dialect = Dialect::new(Engine::MySql, false);
        for statement in [
            "CREATE USER a IDENTIFIED BY 'marker'",
            "ALTER USER a IDENTIFIED WITH x BY \"marker\"",
            "SET PASSWORD FOR a = 'marker'",
            "CHANGE MASTER TO MASTER_PASSWORD='marker'",
            "SELECT AES_ENCRYPT(a, 'marker')",
        ] {
            let clean = without_secrets(dialect, statement);
            assert!(!clean.contains("marker"), "{statement}");
        }
        let plain = "SELECT 'marker' FROM a";
        assert_eq!(without_secrets(dialect, plain), plain);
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

    #[test]
    fn masks_every_text_of_a_statement_about_accounts() {
        for engine in [Engine::MySql, Engine::Postgres] {
            let dialect = Dialect::new(engine, false);
            for statement in [
                "ALTER USER root IDENTFED BY 'marker'",
                "CREATE USER zz IDENTIFIED WITH nope 'marker'",
                "create role r with logn 'marker'",
                "CREATE SERVER s FOREIGN DATA WRAPPER x OPTIONS (user 'a', pass 'marker')",
                "CREATE USER MAPPING FOR a SERVER s OPTIONS (user 'a', pass 'marker')",
                "ALTER SERVER s OPTIONS (SET pass 'marker')",
                "CREATE OR REPLACE SERVER s FOREIGN DATA WRAPPER x OPTIONS (pass 'marker')",
                "CREATE SUBSCRIPTION s CONNECTION 'host=h pw=marker' PUBLICATION p",
                "SET PASSWRD FOR a = 'marker'",
                "SELECT 1 FROM x OPTIONS (pass 'marker')",
            ] {
                let clean = without_secrets(dialect, statement);
                assert!(!clean.contains("marker"), "{statement}");
            }
            for statement in [
                "SELECT 'marker'",
                "CREATE TABLE a (b TEXT DEFAULT 'marker')",
            ] {
                assert_eq!(without_secrets(dialect, statement), statement);
            }
        }
    }

    #[test]
    fn keeps_passwords_out_of_other_places() {
        let dialect = Dialect::new(Engine::Postgres, false);
        for statement in [
            "ALTER ROLE a PASSWORD $$marker$$",
            "ALTER ROLE a PASSWORD $x$marker$x$",
            "ALTER ROLE a PASSWORD E'marker'",
            "CREATE SUBSCRIPTION s CONNECTION 'host=h password=marker' PUBLICATION p",
            "SELECT dblink_connect('host=h user=u password=marker')",
            "SELECT dblink_connect('host=h user=u PassWord = marker')",
        ] {
            let clean = without_secrets(dialect, statement);
            assert!(!clean.contains("marker"), "{statement}");
        }
    }
}
