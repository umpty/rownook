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

/// How a statement looks to the hiding of passwords.
struct Reading<'a> {
    text: &'a str,
    pieces: Vec<Piece>,
}

impl Reading<'_> {
    fn of(&self, at: usize) -> String {
        self.pieces.get(at).map_or_else(String::new, |piece| {
            self.text[piece.start..piece.end].to_ascii_uppercase()
        })
    }

    /// A user, role or host: a text beside `@`, or right after the word that says what it names.
    fn is_name(&self, at: usize) -> bool {
        let before = at
            .checked_sub(1)
            .map_or_else(String::new, |before| self.of(before));
        before.ends_with('@')
            || self.of(at + 1).starts_with('@')
            || matches!(
                before.as_str(),
                "USER" | "FOR" | "TO" | "ROLE" | "EXISTS" | "MAPPING"
            )
    }

    /// The text that follows a word that says that a password is next, past `=`, `BY`, a plugin, a bracket and the
    /// names of users and hosts.
    fn after(&self, at: usize) -> Option<usize> {
        let mut skipped = 0;
        for next in at + 1..self.pieces.len() {
            let piece = self.pieces[next];
            let text = &self.text[piece.start..piece.end];
            match piece.token {
                Token::Text if self.is_name(next) => {}
                Token::Text => return Some(next),
                Token::Word if text.starts_with('@') => {}
                Token::Word if skipped < 3 => skipped += 1,
                Token::Symbol if skipped < 4 && matches!(text, "=" | "(") => skipped += 1,
                _ => return None,
            }
        }
        None
    }
}

/// A text that is a connection string with a password in it.
fn is_connection(text: &str) -> bool {
    let lower = text.to_ascii_lowercase().replace(' ', "");
    ["password=", "passwd=", "pwd="]
        .iter()
        .any(|hint| lower.contains(hint))
        || lower.split_once("://").is_some_and(|(_, rest)| {
            rest.split('/').next().is_some_and(|login| {
                login
                    .split_once('@')
                    .is_some_and(|(user, _)| user.contains(':'))
            })
        })
}

/// The statement for the history, without the texts that are passwords. In `CREATE USER`, `ALTER USER` and
/// `SET PASSWORD` every text but the names is hidden. In other statements about accounts, servers, subscriptions,
/// replication and federated tables the text after `PASSWORD`, `IDENTIFIED BY`, `AS`, `WITH`, `USING`, `REPLACE` and
/// `CONNECTION` is. A connection string with a password is hidden wherever it stands.
pub fn without_secrets(dialect: Dialect, statement: &str) -> String {
    const OBJECTS: [&str; 14] = [
        "USER",
        "ROLE",
        "GROUP",
        "LOGIN",
        "SERVER",
        "SUBSCRIPTION",
        "MAPPING",
        "PASSWORD",
        "MASTER",
        "SOURCE",
        "REPLICA",
        "SLAVE",
        "REPLICATION",
        "CONNECTION",
    ];
    let reading = Reading {
        text: statement,
        pieces: tokens(dialect, statement),
    };
    let words: Vec<String> = reading
        .pieces
        .iter()
        .filter(|piece| piece.token == Token::Word)
        .map(|piece| statement[piece.start..piece.end].to_ascii_uppercase())
        .collect();
    let first = words.first().map_or("", String::as_str);
    let near = |names: &[&str]| {
        words
            .iter()
            .skip(1)
            .take(5)
            .any(|word| names.contains(&word.as_str()))
    };
    let is_about = match first {
        "CREATE" | "ALTER" | "SET" | "CHANGE" => {
            near(&OBJECTS) || words.iter().any(|word| word == "CONNECTION")
        }
        "START" | "STOP" => near(&["REPLICA", "SLAVE"]),
        "GRANT" => true,
        _ => false,
    };
    let hides_all = matches!(first, "CREATE" | "ALTER" | "SET") && near(&["USER", "PASSWORD"]);
    let mut hidden = Vec::new();
    for (at, piece) in reading.pieces.iter().enumerate() {
        if piece.token != Token::Text {
            if is_about && piece.token == Token::Word {
                let word = reading.of(at);
                let is_trigger = word.ends_with("PASSWORD")
                    || word == "PASSWD"
                    || matches!(
                        word.as_str(),
                        "AS" | "WITH" | "CONNECTION" | "USING" | "REPLACE"
                    )
                    || (word == "BY" && reading.of(at.wrapping_sub(1)) == "IDENTIFIED");
                if is_trigger && let Some(next) = reading.after(at) {
                    hidden.push((reading.pieces[next].start, reading.pieces[next].end));
                }
            }
            continue;
        }
        let text = &statement[piece.start..piece.end];
        if is_connection(text) || (is_about && hides_all && !reading.is_name(at)) {
            hidden.push((piece.start, piece.end));
        }
    }
    // A password in the brackets of `PASSWORD('x')`, in any statement.
    for (at, piece) in reading.pieces.iter().enumerate() {
        if piece.token == Token::Word
            && reading.of(at).ends_with("PASSWORD")
            && reading.of(at + 1) == "("
            && reading
                .pieces
                .get(at + 2)
                .is_some_and(|next| next.token == Token::Text)
        {
            hidden.push((reading.pieces[at + 2].start, reading.pieces[at + 2].end));
        }
    }
    hidden.sort_unstable();
    hidden.dedup();
    let mut clean = String::with_capacity(statement.len());
    let mut at = 0;
    for (start, end) in hidden {
        clean.push_str(&statement[at..start]);
        clean.push_str("'***'");
        at = end;
    }
    clean.push_str(&statement[at..]);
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
    const WITH_PASSWORDS: [(&str, u8); 61] = [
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
        ("CREATE USER 'a'@'h' IDENTIFIED WITH nope 'marker'", 1),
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
        (
            "CREATE EXTENSION postgres_fdw; CREATE SERVER s FOREIGN DATA WRAPPER postgres_fdw OPTIONS (password 'marker')",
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
        ("STOP SLAVE; CHANGE MASTER TO MASTER_PASSWORD = 'marker'", 1),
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
        assert!(
            clean.starts_with("ALTER USER 'm1'@'%' IDENTIFIED BY"),
            "{clean}"
        );
    }

    #[test]
    fn leaves_ordinary_statements_alone() {
        for engine in [Engine::MySql, Engine::Postgres] {
            let dialect = Dialect::new(engine, false);
            for statement in [
                "SELECT * FROM wp_options WHERE option_name = 'siteurl'",
                "SELECT \"userPassword\", \"Name\" FROM \"Users\" WHERE \"Id\" = 5",
                "CREATE FUNCTION f() RETURNS int LANGUAGE sql AS $$ SELECT 1 -- checks the password $$",
                "UPDATE users SET name = 'Robert', password_reset = 0 WHERE id = 5",
                "INSERT INTO t VALUES ('with', 'as', 'password')",
                "CREATE USER a@'h' IDENTIFIED BY RANDOM PASSWORD",
                "CREATE TABLE a (b TEXT DEFAULT 'password')",
                "SELECT AES_ENCRYPT(a, 'key')",
                "SELECT 'postgresql://h/db'",
                "UPDATE t SET note = 'a password: ask' WHERE id = 1",
            ] {
                if engine == Engine::Postgres && statement.contains("$$") {
                    continue;
                }
                assert_eq!(
                    without_secrets(dialect, statement),
                    statement,
                    "{statement}"
                );
            }
        }
    }
}
