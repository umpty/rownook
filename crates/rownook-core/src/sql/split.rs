//! Finds the statements in a text, the way the programs of the databases do.

use crate::session::Engine;
use crate::sql::lexer::{Lexer, Token};
use crate::sql::quote::Dialect;
use serde::Serialize;

/// A statement by its place in the text, without the mark that ends it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Span {
    pub start: usize,
    pub end: usize,
}

/// Follows blocks that hold statements of their own.
#[derive(Default)]
pub(crate) struct Blocks {
    words: usize,
    first: Option<String>,
    can_nest: bool,
    pub(crate) depth: usize,
    pub(crate) after_end: bool,
    /// It takes rows from the client, which follow it in a file.
    copies: bool,
}

impl Blocks {
    pub(crate) fn word(&mut self, word: &str, engine: Engine) {
        const HOLDERS: [&str; 6] = [
            "PROCEDURE",
            "FUNCTION",
            "TRIGGER",
            "EVENT",
            "PACKAGE",
            "ATOMIC",
        ];
        const HEAD: usize = 40;
        self.words += 1;
        let first = self.first.get_or_insert_with(|| word.to_owned()).clone();
        self.copies |= first == "COPY" && word == "STDIN";
        if self.words <= HEAD
            && ((matches!(first.as_str(), "CREATE" | "ALTER") && HOLDERS.contains(&word))
                || (engine == Engine::MariaDb && first == "BEGIN" && word == "ATOMIC"))
        {
            if first == "BEGIN" {
                self.depth = 1;
            }
            self.can_nest = true;
        }
        if !self.can_nest {
            return;
        }
        let was_end = std::mem::take(&mut self.after_end);
        match word {
            // END IF and the like close something that was not counted.
            "IF" | "LOOP" | "WHILE" | "REPEAT" | "FOR" if was_end => self.depth += 1,
            "CASE" if was_end => {}
            "BEGIN" | "CASE" => self.depth += 1,
            "END" => {
                self.depth = self.depth.saturating_sub(1);
                self.after_end = true;
            }
            _ => {}
        }
    }
}

/// The statements in `text`. A `DELIMITER` line of `MySQL` is followed and left out.
pub fn split(dialect: Dialect, text: &str) -> Vec<Span> {
    Splitter::new(dialect).take(text.as_bytes(), true).0
}

/// Finds statements in a text that arrives in pieces.
#[derive(Debug)]
pub struct Splitter {
    pub dialect: Dialect,
    delimiter: String,
    /// Stops after a `COPY` of `PostgreSQL` whose rows follow it, and tells so in `has_rows`.
    pub follows_rows: bool,
    pub has_rows: bool,
}

impl Splitter {
    pub fn new(dialect: Dialect) -> Self {
        Self {
            dialect,
            delimiter: ";".to_owned(),
            follows_rows: false,
            has_rows: false,
        }
    }

    /// The statements that certainly end in `text`, and how much of it is done with. The rest has to come again with
    /// what follows it, unless this `is_last`.
    pub fn take(&mut self, text: &[u8], is_last: bool) -> (Vec<Span>, usize) {
        let mut lexer = Lexer::new(self.dialect, text);
        let mut spans = Vec::new();
        let mut blocks = Blocks::default();
        let mut open: Option<Span> = None;
        let mut done = 0;
        while let Some(piece) = lexer.next_piece() {
            let word = &text[piece.start..piece.end];
            if self.dialect.engine.is_mysql() && open.is_none() && piece.is(text, "DELIMITER") {
                let rest = &text[piece.end..];
                let length = rest.iter().position(|byte| *byte == b'\n');
                if length.is_none() && !is_last {
                    break;
                }
                let line = &rest[..length.unwrap_or(rest.len())];
                let wanted = String::from_utf8_lossy(line);
                if let Some(wanted) = wanted.split_whitespace().next() {
                    wanted.clone_into(&mut self.delimiter);
                }
                lexer.at = piece.end + line.len();
                done = lexer.at;
                continue;
            }
            // A line for psql. It is no statement, but it stands where one could be.
            if self.dialect.engine == Engine::Postgres
                && open.is_none()
                && piece.is_symbol(text, "\\")
            {
                let length = text[piece.end..].iter().position(|byte| *byte == b'\n');
                if length.is_none() && !is_last {
                    break;
                }
                let end = length.map_or(text.len(), |length| piece.end + length);
                spans.push(Span {
                    start: piece.start,
                    end,
                });
                lexer.at = end;
                done = end;
                continue;
            }
            let mark = self.delimiter.as_bytes();
            let is_code = !matches!(piece.token, Token::Text | Token::Name | Token::Executed);
            // A delimiter such as $$ can stick to the word before it.
            let found = if self.delimiter == ";" {
                (piece.is_symbol(text, ";") && blocks.depth == 0 && !lexer.is_executed).then_some(0)
            } else if is_code && text[piece.start..].starts_with(mark) {
                Some(0)
            } else if is_code {
                word.windows(mark.len()).position(|window| window == mark)
            } else {
                None
            };
            if let Some(found) = found {
                let end = piece.start + found;
                if found > 0 {
                    let start = open.take().map_or(piece.start, |span| span.start);
                    spans.push(Span { start, end });
                } else {
                    spans.extend(open.take());
                }
                let copies = std::mem::take(&mut blocks).copies && self.follows_rows;
                lexer.at = end + mark.len();
                if copies {
                    let line = text[lexer.at..].iter().position(|byte| *byte == b'\n');
                    if let Some(length) = line {
                        self.has_rows = true;
                        return (spans, lexer.at + length + 1);
                    }
                    if !is_last {
                        spans.pop();
                        break;
                    }
                }
                done = lexer.at;
                continue;
            }
            if piece.token == Token::Word {
                let word = String::from_utf8_lossy(word).to_ascii_uppercase();
                blocks.word(&word, self.dialect.engine);
            } else if piece.token != Token::Executed {
                blocks.after_end = false;
            }
            let span = open.get_or_insert(Span {
                start: piece.start,
                end: piece.end,
            });
            span.end = piece.end;
        }
        if is_last {
            spans.extend(open);
            done = text.len();
        }
        (spans, done)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn parts(engine: Engine, text: &str) -> Vec<&str> {
        split(Dialect::new(engine, false), text)
            .into_iter()
            .map(|span| &text[span.start..span.end])
            .collect()
    }

    #[test]
    fn rows_after_a_copy_are_no_statements() {
        let text = b"\\restrict x\nSELECT 1; COPY a FROM stdin;\n1\t;\n\\.\n";
        let mut splitter = Splitter::new(Dialect::new(Engine::Postgres, true));
        splitter.follows_rows = true;
        let (spans, done) = splitter.take(text, false);
        let found: Vec<&[u8]> = spans
            .iter()
            .map(|span| &text[span.start..span.end])
            .collect();
        assert_eq!(
            found,
            [&b"\\restrict x"[..], b"SELECT 1", b"COPY a FROM stdin"]
        );
        assert!(splitter.has_rows && text[done..].starts_with(b"1\t;"));
        splitter.has_rows = false;
        let (spans, done) = splitter.take(b"SELECT 1; COPY a FROM stdin;", false);
        assert_eq!((spans.len(), done, splitter.has_rows), (1, 9, false));
        let (spans, _) = splitter.take(b"COPY a TO stdout; SELECT 1;", false);
        assert_eq!(spans.len(), 2);
        assert_eq!(splitter.take(b"\\connect", false), (Vec::new(), 0));
    }

    #[test]
    fn a_mark_inside_of_something_ends_nothing() {
        let text =
            "SELECT ';', \"a;b\", `c;d`, 'it''s \\'; ' -- x; y\n, 1 /* ; */;\n# no;\n SELECT 2 ; ;";
        assert_eq!(
            parts(Engine::MySql, text),
            [
                "SELECT ';', \"a;b\", `c;d`, 'it''s \\'; ' -- x; y\n, 1",
                "SELECT 2"
            ]
        );
        let text = "SELECT '\\'; SELECT $x$;$$;$x$, E'\\';', /* a /* b; */ ; */ \"c;\"; SELECT $1; SELECT 3";
        assert_eq!(
            parts(Engine::Postgres, text),
            [
                "SELECT '\\'",
                "SELECT $x$;$$;$x$, E'\\';', /* a /* b; */ ; */ \"c;\"",
                "SELECT $1",
                "SELECT 3"
            ]
        );
    }

    #[test]
    fn two_dashes_need_a_space_in_mysql() {
        assert_eq!(parts(Engine::MySql, "SELECT 5--1; SELECT 2").len(), 2);
        assert_eq!(parts(Engine::Postgres, "SELECT 5--1; SELECT 2").len(), 1);
    }

    #[test]
    fn follows_another_delimiter() {
        let text = "SELECT 1;\nDELIMITER $$\nCREATE PROCEDURE p() BEGIN SELECT 1; SELECT 2; END$$\nDELIMITER ;\nSELECT 3;";
        assert_eq!(
            parts(Engine::MySql, text),
            [
                "SELECT 1",
                "CREATE PROCEDURE p() BEGIN SELECT 1; SELECT 2; END",
                "SELECT 3"
            ]
        );
        let text = "DELIMITER ;;\n/*!50003 CREATE TRIGGER t BEFORE INSERT ON a FOR EACH ROW BEGIN SET @x = 1; END */;;\nDELIMITER ;\n";
        assert_eq!(parts(Engine::MySql, text).len(), 1);
    }

    #[test]
    fn keeps_the_body_of_a_procedure_together() {
        let body = "CREATE DEFINER=`a`@`b` PROCEDURE p(IN n INT) BEGIN
            DECLARE x INT DEFAULT IF(n > 1, 2, 3);
            IF n = 1 THEN SELECT CASE n WHEN 1 THEN 2 END; ELSE SELECT 2; END IF;
            WHILE n > 0 DO SET n = n - 1; END WHILE;
            CASE n WHEN 1 THEN SELECT 1; ELSE BEGIN END; END CASE;
            l: LOOP LEAVE l; END LOOP;
        END";
        let text = format!("{body}; SELECT 1");
        assert_eq!(parts(Engine::MySql, &text), [body, "SELECT 1"]);
        let single = "CREATE PROCEDURE p() SELECT 1; SELECT 2";
        assert_eq!(parts(Engine::MySql, single).len(), 2);
        let trigger =
            "CREATE TRIGGER t AFTER INSERT ON a BEGIN DELETE FROM b; SELECT 1; END; SELECT 2";
        assert_eq!(parts(Engine::Sqlite, trigger).len(), 2);
        assert_eq!(parts(Engine::MySql, "BEGIN; SELECT 1; COMMIT").len(), 3);
        assert_eq!(
            parts(
                Engine::MariaDb,
                "BEGIN NOT ATOMIC SELECT 1; SELECT 2; END; SELECT 3"
            )
            .len(),
            2
        );
    }

    proptest! {
        /// A text gives the same statements in whatever pieces it arrives.
        #[test]
        fn pieces_change_nothing(text in "(SELECT|'|a|;|;;|\n|--| |/\\*|\\*/|\"|`|DELIMITER ;;\n|DELIMITER ;\n|BEGIN|END|CREATE TRIGGER|\\\\){0,30}", size in 1..9usize) {
            let dialect = Dialect::new(Engine::MySql, false);
            let bytes = text.as_bytes();
            let whole: Vec<&[u8]> = split(dialect, &text)
                .into_iter()
                .map(|span| &bytes[span.start..span.end])
                .collect();
            let mut splitter = Splitter::new(dialect);
            let mut parts: Vec<Vec<u8>> = Vec::new();
            let mut held: Vec<u8> = Vec::new();
            let mut pieces = bytes.chunks(size).peekable();
            loop {
                held.extend_from_slice(pieces.next().unwrap_or_default());
                let is_last = pieces.peek().is_none();
                let (spans, done) = splitter.take(&held, is_last);
                parts.extend(spans.iter().map(|span| held[span.start..span.end].to_vec()));
                held.drain(..done);
                if is_last {
                    break;
                }
            }
            prop_assert_eq!(parts, whole);
        }

        /// Whatever is typed, the pieces are in order, do not overlap and are whole characters.
        #[test]
        fn never_loses_its_place(text in "[;'\"`$ab\\\\/*!#\\- \n\u{e9}DELIMITER]{0,60}", which in 0..3usize) {
            let engine = [Engine::MySql, Engine::Postgres, Engine::Sqlite][which];
            let mut last = 0;
            for span in split(Dialect::new(engine, false), &text) {
                prop_assert!(span.start >= last && span.end >= span.start);
                prop_assert!(text.is_char_boundary(span.start) && text.is_char_boundary(span.end));
                last = span.end;
            }
        }
    }
}
