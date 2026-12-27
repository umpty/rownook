//! Names and values as SQL.
//!
//! Values are written into the statement and not sent beside it, because a server answers prepared statements in another
//! format, in which it no longer decides how a number or a date is printed. So this file is the only one that writes them.

use crate::session::{Engine, Problem, Result};
use crate::value::{Kind, Tag, bits, hex};

/// What the statement is for, as far as it changes how text is written.
#[derive(Clone, Copy, Debug)]
pub struct Dialect {
    pub engine: Engine,
    /// A backslash in a string is an ordinary character.
    pub plain_backslash: bool,
    /// Not a database of its own, but a copy of a dump that this engine reads.
    pub copy_of: Option<Engine>,
}

impl Dialect {
    pub fn new(engine: Engine, plain_backslash: bool) -> Self {
        Self {
            engine,
            plain_backslash: plain_backslash || !engine.is_mysql(),
            copy_of: None,
        }
    }

    /// The server whose rules hold here, although `SQLite` holds the rows.
    pub fn stands_for(self) -> Option<Engine> {
        self.copy_of.filter(|engine| *engine != Engine::Sqlite)
    }

    /// A name of a table, column or schema.
    pub fn name(self, name: &str) -> String {
        if self.engine.is_mysql() {
            format!("`{}`", name.replace('`', "``"))
        } else {
            format!("\"{}\"", name.replace('"', "\"\""))
        }
    }

    pub fn table(self, schema: Option<&str>, name: &str) -> String {
        schema.map_or_else(
            || self.name(name),
            |schema| format!("{}.{}", self.name(schema), self.name(name)),
        )
    }

    pub fn text(self, text: &str) -> Result<String> {
        let mut literal = String::with_capacity(text.len() + 2);
        if text.contains('\0') && !self.engine.is_mysql() {
            return match self.engine {
                Engine::Sqlite => Ok(format!("CAST(X'{}' AS TEXT)", hex(text.as_bytes()))),
                _ => Err(Problem::refused("PostgreSQL has no text with a zero byte")),
            };
        }
        literal.push('\'');
        for c in text.chars() {
            match c {
                '\'' => literal.push_str("''"),
                '\\' if !self.plain_backslash => literal.push_str("\\\\"),
                '\0' if !self.plain_backslash => literal.push_str("\\0"),
                '\n' if !self.plain_backslash => literal.push_str("\\n"),
                '\r' if !self.plain_backslash => literal.push_str("\\r"),
                '\x1a' if !self.plain_backslash => literal.push_str("\\Z"),
                c => literal.push(c),
            }
        }
        literal.push('\'');
        Ok(literal)
    }

    pub fn bytes(self, bytes: &[u8]) -> String {
        match self.engine {
            Engine::Postgres => format!("'\\x{}'::bytea", hex(bytes)),
            _ => format!("X'{}'", hex(bytes)),
        }
    }

    /// A cell as a value that is exactly the same when it is written back.
    pub fn cell(self, kind: Kind, width: usize, tag: Tag, cell: Option<&[u8]>) -> Result<String> {
        let Some(cell) = cell else {
            return Ok("NULL".to_owned());
        };
        let text = std::str::from_utf8(cell).ok();
        match (tag, kind, text) {
            (Tag::Plain, Kind::Boolean, Some(text @ ("true" | "false")))
                if self.copy_of.is_some() =>
            {
                Ok(text.to_owned())
            }
            (Tag::Integer | Tag::Real, _, Some(text)) => Ok(real(text)),
            (Tag::Blob, ..) => Ok(self.bytes(cell)),
            (Tag::Plain, Kind::Bit, _) if self.engine.is_mysql() => {
                Ok(format!("b'{}'", bits(cell, width)))
            }
            (Tag::Plain, kind, _) if kind.is_bytes() => Ok(self.bytes(cell)),
            // Without a type of its own it takes that of the column. A decimal equals no single.
            (Tag::Plain, Kind::Float | Kind::Double, Some(text))
                if self.engine == Engine::Postgres =>
            {
                self.text(text)
            }
            (Tag::Plain, Kind::Float | Kind::Double, Some(text)) => self.double(text),
            (Tag::Plain, kind, Some(text)) if kind.is_number() && is_number(text) => {
                Ok(text.to_owned())
            }
            (_, _, Some(text)) => self.text(text),
            // A file of SQLite can hold text that is none. It stays what it is.
            (Tag::Text, _, None) => Ok(format!("CAST({} AS TEXT)", self.bytes(cell))),
            (_, _, None) => Ok(self.bytes(cell)),
        }
    }

    /// A number that is compared as a double, and not as a decimal that no double equals.
    fn double(self, text: &str) -> Result<String> {
        if !is_number(text) {
            return self.text(text);
        }
        Ok(if text.contains(['e', 'E']) {
            text.to_owned()
        } else {
            format!("{text}e0")
        })
    }
}

/// `SQLite` prints the special numbers, and reads only numbers too large to hold.
pub(crate) fn real(text: &str) -> String {
    match text {
        "Inf" => "9e999".to_owned(),
        "-Inf" => "-9e999".to_owned(),
        text => text.to_owned(),
    }
}

/// What `PostgreSQL` takes as a number beside digits.
pub fn is_special(text: &str) -> bool {
    let text = text.strip_prefix(['-', '+']).unwrap_or(text);
    ["nan", "infinity", "inf"]
        .iter()
        .any(|word| text.eq_ignore_ascii_case(word))
}

/// Digits with a sign, a point and an exponent, and nothing else.
pub fn is_number(text: &str) -> bool {
    let unsigned = text.strip_prefix(['-', '+']).unwrap_or(text);
    let (mantissa, exponent) = unsigned
        .split_once(['e', 'E'])
        .map_or((unsigned, None), |(mantissa, exponent)| {
            (mantissa, Some(exponent))
        });
    let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let digits = |part: &str| part.bytes().all(|byte| byte.is_ascii_digit());
    let exponent = exponent.is_none_or(|exponent| {
        let exponent = exponent.strip_prefix(['-', '+']).unwrap_or(exponent);
        !exponent.is_empty() && digits(exponent)
    });
    !(whole.is_empty() && fraction.is_empty()) && digits(whole) && digits(fraction) && exponent
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sql::lexer::{Token, tokens};
    use proptest::prelude::*;

    const ENGINES: [Engine; 4] = [
        Engine::MySql,
        Engine::MariaDb,
        Engine::Postgres,
        Engine::Sqlite,
    ];

    #[test]
    fn numbers_are_only_numbers() {
        for text in [
            "0",
            "-1",
            "+1.5",
            ".5",
            "1.",
            "1e10",
            "1E-3",
            "18446744073709551615",
        ] {
            assert!(is_number(text), "{text}");
        }
        for text in [
            "", "-", ".", "1e", "e1", "0x10", "1 ", "1;", "1--", "NaN", "Infinity", "1,5",
        ] {
            assert!(!is_number(text), "{text}");
        }
    }

    #[test]
    fn a_number_column_with_something_else_becomes_text() {
        let dialect = Dialect::new(Engine::MySql, false);
        let cell = dialect.cell(Kind::Integer, 0, Tag::Plain, Some(b"1 OR 1=1"));
        assert_eq!(cell.unwrap(), "'1 OR 1=1'");
    }

    #[test]
    fn a_cell_is_written_in_the_words_of_its_server() {
        let mysql = Dialect::new(Engine::MySql, false);
        let postgres = Dialect::new(Engine::Postgres, true);
        let sqlite = Dialect::new(Engine::Sqlite, true);
        for (dialect, kind, tag, cell, wanted) in [
            (mysql, Kind::Bit, Tag::Plain, &[5][..], "b'101'"),
            (mysql, Kind::Double, Tag::Plain, b"0.1", "0.1e0"),
            (mysql, Kind::Double, Tag::Plain, b"1e22", "1e22"),
            (mysql, Kind::Double, Tag::Plain, b"x", "'x'"),
            (
                mysql,
                Kind::Text,
                Tag::Plain,
                b"a'\\\n\r\0\x1a",
                r"'a''\\\n\r\0\Z'",
            ),
            (mysql, Kind::Text, Tag::Plain, &[0xFF], "X'FF'"),
            (postgres, Kind::Float, Tag::Plain, b"0.1", "'0.1'"),
            (postgres, Kind::Decimal, Tag::Plain, b"NaN", "'NaN'"),
            (postgres, Kind::Integer, Tag::Plain, b"-5", "-5"),
            (
                postgres,
                Kind::Binary,
                Tag::Plain,
                &[0, 255],
                r"'\x00FF'::bytea",
            ),
            (postgres, Kind::Text, Tag::Plain, br"\'", r"'\'''"),
            (sqlite, Kind::Other, Tag::Real, b"-Inf", "-9e999"),
            (sqlite, Kind::Other, Tag::Real, b"Inf", "9e999"),
            (
                sqlite,
                Kind::Other,
                Tag::Text,
                &[0xFF],
                "CAST(X'FF' AS TEXT)",
            ),
            (
                sqlite,
                Kind::Other,
                Tag::Text,
                b"a\0",
                "CAST(X'6100' AS TEXT)",
            ),
        ] {
            let written = dialect.cell(kind, 3, tag, Some(cell));
            assert_eq!(written.as_deref(), Ok(wanted));
        }
        assert!(postgres.text("\0").is_err());
        assert!(is_special("-Infinity") && is_special("nan") && !is_special("nano"));
    }

    proptest! {
        /// Whatever is in a value or a name, it stays one token.
        #[test]
        fn nothing_gets_out_of_its_quotes(text: String, plain: bool, which in 0..4usize) {
            let dialect = Dialect::new(ENGINES[which], plain);
            let alone = |sql: &str| {
                let found = tokens(dialect, sql);
                found.len() == 1 && matches!(found[0].token, Token::Text | Token::Name)
            };
            prop_assert!(alone(&dialect.name(&text)));
            if !text.contains('\0') {
                prop_assert!(alone(&dialect.text(&text).unwrap()));
            }
        }
    }
}
