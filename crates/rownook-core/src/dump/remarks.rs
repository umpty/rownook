//! Where `SQLite` can answer in another way than the server that a dump came from.

use crate::session::Engine;
use crate::sql::lexer::{Token, tokens};
use crate::sql::quote::Dialect;
use std::collections::BTreeSet;

/// Functions that answer the same everywhere, for what a dump can hold.
const ALIKE: [&str; 9] = [
    "ABS",
    "COALESCE",
    "COUNT",
    "IFNULL",
    "MAX",
    "MIN",
    "NULLIF",
    "REPLACE",
    "ROW_NUMBER",
];
/// Words in front of a bracket that are no functions.
const WORDS: [&str; 27] = [
    "ALL",
    "AND",
    "ANY",
    "AS",
    "BY",
    "CASE",
    "ELSE",
    "EXCEPT",
    "EXISTS",
    "FROM",
    "HAVING",
    "IN",
    "INTERSECT",
    "INTO",
    "JOIN",
    "NOT",
    "ON",
    "OR",
    "OVER",
    "SELECT",
    "SET",
    "THEN",
    "UNION",
    "USING",
    "VALUES",
    "WHEN",
    "WHERE",
];

/// What in a statement `SQLite` works out by its own rules, as short words.
pub(crate) fn remarks(engine: Engine, statement: &str) -> Vec<String> {
    if engine == Engine::Sqlite {
        return Vec::new();
    }
    let pieces = tokens(Dialect::new(Engine::Sqlite, true), statement);
    let mut found = BTreeSet::new();
    let mut is_insert = false;
    for (place, piece) in pieces.iter().enumerate() {
        let text = &statement[piece.start..piece.end];
        let next = pieces.get(place + 1);
        let is_glued = next.is_some_and(|next| next.start == piece.end);
        match piece.token {
            Token::Word => {
                let word = text.to_ascii_uppercase();
                let is_call = next.is_some_and(|next| next.is_symbol(statement, "("));
                // The name of a table stands in front of its columns.
                let is_table = place > 0 && pieces[place - 1].is(statement, "INTO");
                is_insert |= word == "INSERT";
                let is_function = is_call
                    && !is_table
                    && !WORDS.contains(&word.as_str())
                    && !ALIKE.contains(&word.as_str());
                let is_other = match word.as_str() {
                    "REGEXP" | "GLOB" | "MATCH" | "COLLATE" => true,
                    "LIKE" => engine == Engine::Postgres,
                    "DISTINCT" => engine.is_mysql(),
                    _ => false,
                };
                if is_function || is_other {
                    found.insert(word);
                } else if word == "ORDER" || (word == "GROUP" && engine.is_mysql()) {
                    found.insert(format!("{word} BY"));
                }
            }
            Token::Symbol => {
                let pair = is_glued
                    .then(|| &statement[piece.start..next.map_or(piece.end, |next| next.end)]);
                match (text, pair) {
                    ("/" | "%" | "+" | "-", _) => {
                        found.insert(text.to_owned());
                    }
                    ("*", _) if is_product(statement, &pieces, place) => {
                        found.insert(text.to_owned());
                    }
                    ("|", Some("||")) if engine.is_mysql() => {
                        found.insert("||".to_owned());
                    }
                    _ => {}
                }
            }
            Token::Text if engine.is_mysql() && text.contains('\\') => {
                found.insert("\\ in a text".to_owned());
            }
            _ => {}
        }
    }
    if is_insert {
        // Signs in front of numbers are everywhere in there.
        found.remove("-");
        found.remove("+");
    }
    found.into_iter().collect()
}

/// `a * b`, and not all columns.
fn is_product(text: &str, pieces: &[crate::sql::lexer::Piece], place: usize) -> bool {
    let is_value = |piece: Option<&crate::sql::lexer::Piece>, close: &str| {
        piece.is_some_and(|piece| {
            matches!(piece.token, Token::Number | Token::Name)
                || piece.is_symbol(text, close)
                || (piece.token == Token::Word
                    && !["SELECT", "FROM", "ALL", "DISTINCT"]
                        .iter()
                        .any(|word| piece.is(text, word)))
        })
    };
    place > 0 && is_value(pieces.get(place - 1), ")") && is_value(pieces.get(place + 1), "(")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_what_works_in_another_way() {
        for (engine, statement, wanted) in [
            (Engine::MySql, "SELECT * FROM a WHERE id = 5", &[][..]),
            (
                Engine::MySql,
                "SELECT count(*), MAX(id) FROM a WHERE id IN (1, 2)",
                &[],
            ),
            (Engine::MySql, "SELECT SUM(price) / 3 FROM a", &["/", "SUM"]),
            (Engine::MySql, "SELECT a * b FROM t", &["*"]),
            (Engine::MySql, "SELECT 'a\\'", &["\\ in a text"]),
            (Engine::MySql, "SELECT a || b FROM t", &["||"]),
            (Engine::MySql, "SELECT a FROM t ORDER BY a", &["ORDER BY"]),
            (Engine::MySql, "INSERT INTO t (a) VALUES (-5)", &[]),
            (
                Engine::Postgres,
                "SELECT a FROM t WHERE a LIKE 'x'",
                &["LIKE"],
            ),
            (Engine::MySql, "SELECT a FROM t WHERE a LIKE 'x'", &[]),
            (Engine::Sqlite, "SELECT SUM(a) / 3 FROM t", &[]),
        ] {
            assert_eq!(remarks(engine, statement), wanted, "{statement}");
        }
    }
}
