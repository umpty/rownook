//! One value of a row, between the way a dump writes it and the way the copy holds it.
//!
//! The copy holds whole numbers as such, bytes as such, and everything else as the text that the dump has. So no digit is
//! lost, and what is written back is what was there.

use crate::session::{Engine, Problem, Result};
use crate::sql::lexer::Token;
use crate::sql::quote::is_number;
use crate::value::{Kind, bits, hex, unhex};
use serde::{Deserialize, Serialize};

/// How the texts of a file are written, at one place in it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Writing {
    pub engine: Engine,
    /// A backslash in a text means more than itself.
    pub escapes: bool,
    pub charset: Charset,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum Charset {
    Utf8,
    /// What `MySQL` calls latin1, which is the code page 1252.
    Latin1,
    /// One that is not read here. Its texts are shown as bytes, and stay.
    Unknown,
}

impl Charset {
    pub(super) fn named(name: &str) -> Self {
        match name.to_ascii_lowercase().as_str() {
            "utf8" | "utf8mb3" | "utf8mb4" | "utf-8" | "ascii" | "sql_ascii" => Self::Utf8,
            "latin1" => Self::Latin1,
            _ => Self::Unknown,
        }
    }
}

/// What the code page 1252 has in place of the control characters from 0x80 on. The five that it leaves open stay.
const HIGH: [u16; 32] = [
    0x20AC, 0x81, 0x201A, 0x192, 0x201E, 0x2026, 0x2020, 0x2021, 0x2C6, 0x2030, 0x160, 0x2039,
    0x152, 0x8D, 0x17D, 0x8F, 0x90, 0x2018, 0x2019, 0x201C, 0x201D, 0x2022, 0x2013, 0x2014, 0x2DC,
    0x2122, 0x161, 0x203A, 0x153, 0x9D, 0x17E, 0x178,
];

fn from_latin(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|byte| match byte {
            0x80..=0x9F => char::from_u32(u32::from(HIGH[usize::from(byte - 0x80)])).unwrap_or(' '),
            byte => char::from(*byte),
        })
        .collect()
}

pub(super) fn to_latin(text: &str) -> Option<Vec<u8>> {
    text.chars()
        .map(|letter| {
            let code = u32::from(letter);
            let high = HIGH.iter().position(|known| u32::from(*known) == code);
            match high {
                Some(place) => u8::try_from(0x80 + place).ok(),
                None if (0x80..0xA0).contains(&code) => None,
                None => u8::try_from(code).ok(),
            }
        })
        .collect()
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum Stored {
    Null,
    Integer(i64),
    /// Only a file of `SQLite` has these. All others keep the digits.
    Real(f64),
    Text(Vec<u8>),
    Bytes(Vec<u8>),
    /// Something that only a server can work out, as it stands in the file.
    Expression(Vec<u8>),
}

/// What a text in quotes means.
fn unquoted(token: &[u8], escapes: bool, engine: Engine) -> Vec<u8> {
    let quote = token[0];
    let inner = &token[1..token.len().saturating_sub(1).max(1)];
    let mut value = Vec::with_capacity(inner.len());
    let mut bytes = inner.iter().copied().peekable();
    while let Some(byte) = bytes.next() {
        if byte == b'\\' && escapes {
            let Some(next) = bytes.next() else {
                break;
            };
            if engine.is_mysql() && matches!(next, b'%' | b'_') {
                // Only a pattern gives these a meaning. Everywhere else the backslash stays.
                value.push(b'\\');
            }
            value.push(match next {
                b'b' => 8,
                b'n' => b'\n',
                b'r' => b'\r',
                b't' => b'\t',
                b'f' if engine == Engine::Postgres => 12,
                b'0' if engine.is_mysql() => 0,
                b'Z' if engine.is_mysql() => 26,
                other => other,
            });
        } else {
            value.push(byte);
            if byte == quote {
                bytes.next_if_eq(&quote);
            }
        }
    }
    value
}

/// What `unistr` of `SQLite` makes of a text: `\\` is one backslash, and the others name a letter by its number.
fn with_numbers(text: &[u8]) -> Option<Vec<u8>> {
    let mut rest = std::str::from_utf8(text).ok()?;
    let mut value = String::with_capacity(rest.len());
    while let Some((before, after)) = rest.split_once('\\') {
        value.push_str(before);
        let (skip, length) = match after.as_bytes().first()? {
            b'\\' => {
                value.push('\\');
                rest = &after[1..];
                continue;
            }
            b'u' => (1, 4),
            b'U' => (1, 8),
            b'+' => (1, 6),
            _ => (0, 4),
        };
        let digits = after.get(skip..skip + length)?;
        value.push(char::from_u32(u32::from_str_radix(digits, 16).ok()?)?);
        rest = &after[skip + length..];
    }
    value.push_str(rest);
    Some(value.into_bytes())
}

/// Escapes of `PostgreSQL` that name a character by its number are too many to follow here.
fn has_numbers(token: &[u8]) -> bool {
    token
        .windows(2)
        .any(|pair| pair[0] == b'\\' && matches!(pair[1], b'0'..=b'7' | b'x' | b'u' | b'U'))
}

impl Writing {
    fn text(self, bytes: Vec<u8>, kind: Kind) -> Stored {
        if self.engine == Engine::Sqlite {
            return Stored::Text(bytes);
        }
        if matches!(kind, Kind::Binary | Kind::Spatial) {
            return Stored::Bytes(bytes);
        }
        match self.charset {
            Charset::Unknown if !bytes.is_ascii() => Stored::Bytes(bytes),
            Charset::Latin1 => Stored::Text(from_latin(&bytes).into_bytes()),
            _ => Stored::Text(bytes),
        }
    }

    fn number(self, kind: Kind, digits: &[u8]) -> Stored {
        let text = String::from_utf8_lossy(digits);
        let text = text.strip_prefix('+').unwrap_or(&text);
        if self.engine == Engine::Sqlite {
            return match (text.parse(), text.parse()) {
                (Ok(number), _) => Stored::Integer(number),
                (_, Ok(number)) => Stored::Real(number),
                _ => Stored::Expression(digits.to_vec()),
            };
        }
        // A zero in front, or a sign on nothing, would get lost in a number.
        match text.parse::<i64>() {
            Ok(number) if kind == Kind::Integer && number.to_string() == text => {
                Stored::Integer(number)
            }
            _ => Stored::Text(text.as_bytes().to_vec()),
        }
    }

    /// Reads one value from its pieces, which stand in `raw` as a whole.
    pub(super) fn read(
        self,
        kind: Kind,
        width: usize,
        raw: &[u8],
        pieces: &[(Token, &[u8])],
    ) -> Stored {
        let is_bytes = matches!(kind, Kind::Binary | Kind::Spatial | Kind::Text | Kind::Json);
        let as_bits = |bytes: &[u8]| Stored::Text(bits(bytes, width).into_bytes());
        let whole = |digits: &[u8]| std::str::from_utf8(digits).ok().and_then(unhex);
        let found = match pieces {
            [(Token::Word, word)] if word.eq_ignore_ascii_case(b"null") => Some(Stored::Null),
            [(Token::Word, word)] if self.engine == Engine::Postgres => {
                let is_word =
                    [&b"true"[..], b"false"].contains(&word.to_ascii_lowercase().as_slice());
                is_word.then(|| Stored::Text(word.to_ascii_lowercase()))
            }
            [(Token::Number, digits)] => match digits.strip_prefix(b"0x") {
                Some(digits) if kind == Kind::Bit => whole(digits).map(|bytes| as_bits(&bytes)),
                Some(digits) if is_bytes => whole(digits).map(|bytes| self.text(bytes, kind)),
                Some(_) => None,
                None => Some(self.number(kind, digits)),
            },
            [
                (Token::Symbol, sign @ (b"-" | b"+")),
                (Token::Number, digits),
            ] if !digits.starts_with(b"0x") => Some(self.number(kind, &[*sign, *digits].concat())),
            [sign @ .., (Token::Word, word)]
                if self.engine == Engine::Sqlite && word.eq_ignore_ascii_case(b"inf") =>
            {
                match sign {
                    [] => Some(Stored::Real(f64::INFINITY)),
                    [(Token::Symbol, b"-")] => Some(Stored::Real(f64::NEG_INFINITY)),
                    _ => None,
                }
            }
            [
                (Token::Word, word),
                (Token::Symbol, b"("),
                (Token::Text, text),
                (Token::Symbol, b")"),
            ] if self.engine == Engine::Sqlite && word.eq_ignore_ascii_case(b"unistr") => {
                with_numbers(&unquoted(text, false, self.engine)).map(Stored::Text)
            }
            [(Token::Text, text)] => self.quoted(kind, width, text),
            [(Token::Word, word), (Token::Text, text)] if word.eq_ignore_ascii_case(b"_binary") => {
                let bytes = unquoted(text, self.escapes, self.engine);
                Some(if kind == Kind::Bit {
                    as_bits(&bytes)
                } else {
                    Stored::Bytes(bytes)
                })
            }
            [(Token::Word, [b'_', name @ ..]), (Token::Text, text)] if self.engine.is_mysql() => {
                let charset = Charset::named(&String::from_utf8_lossy(name));
                let bytes = unquoted(text, self.escapes, self.engine);
                Some(Self { charset, ..self }.text(bytes, kind))
            }
            _ => None,
        };
        found.unwrap_or_else(|| Stored::Expression(raw.to_vec()))
    }

    /// A text, with the letter that can stand in front of it.
    fn quoted(self, kind: Kind, width: usize, token: &[u8]) -> Option<Stored> {
        let inner = |from: usize| std::str::from_utf8(token.get(from..token.len() - 1)?).ok();
        match token[0] {
            b'\'' | b'"' => {
                let text = unquoted(token, self.escapes, self.engine);
                if self.engine == Engine::Postgres && kind == Kind::Binary {
                    let digits = text.strip_prefix(b"\\x")?;
                    return unhex(std::str::from_utf8(digits).ok()?).map(Stored::Bytes);
                }
                // Some programs put numbers in quotes as well.
                if kind == Kind::Integer && self.engine.is_mysql() && !text.is_empty() {
                    let is_plain = std::str::from_utf8(&text).is_ok_and(is_number);
                    return is_plain.then(|| self.number(kind, &text));
                }
                Some(self.text(text, kind))
            }
            // The national character set, which is Unicode in all of them.
            b'n' | b'N' => self.quoted(kind, width, &token[1..]),
            b'x' | b'X' if kind == Kind::Bit => {
                Some(Stored::Text(bits(&unhex(inner(2)?)?, width).into_bytes()))
            }
            b'x' | b'X' if self.engine != Engine::Postgres => {
                let bytes = unhex(inner(2)?)?;
                Some(match kind {
                    Kind::Text | Kind::Json if self.engine.is_mysql() => self.text(bytes, kind),
                    _ => Stored::Bytes(bytes),
                })
            }
            b'b' | b'B' => {
                let digits = inner(2)?;
                Some(Stored::Text(format!("{digits:0>width$}").into_bytes()))
            }
            b'e' | b'E' if self.engine == Engine::Postgres && !has_numbers(token) => {
                Some(self.text(unquoted(&token[1..], true, self.engine), kind))
            }
            _ => None,
        }
    }

    /// The bytes of a text in the character set of the file.
    fn encoded(self, text: &str) -> Result<Vec<u8>> {
        match self.charset {
            Charset::Utf8 => Ok(text.as_bytes().to_vec()),
            Charset::Latin1 => to_latin(text).ok_or_else(|| {
                Problem::refused(
                    "The file is written in latin1, which does not have every letter of this text",
                )
            }),
            Charset::Unknown if text.is_ascii() => Ok(text.as_bytes().to_vec()),
            Charset::Unknown => Err(Problem::refused(
                "The file is written in a character set that is only read here",
            )),
        }
    }

    /// Writes a value the way the file does it.
    pub(super) fn write(self, kind: Kind, value: &Stored) -> Result<Vec<u8>> {
        let text = match value {
            Stored::Null => return Ok(b"NULL".to_vec()),
            Stored::Integer(number) => return Ok(number.to_string().into_bytes()),
            Stored::Real(number) => {
                return Ok(crate::sql::quote::real(&crate::sqlite::real(*number)).into_bytes());
            }
            Stored::Expression(raw) => return Ok(raw.clone()),
            Stored::Bytes(bytes) => {
                return Ok(match self.engine {
                    Engine::Postgres => format!("'\\x{}'", hex(bytes).to_lowercase()),
                    Engine::Sqlite => format!("X'{}'", hex(bytes)),
                    _ if bytes.is_empty() => "''".to_owned(),
                    _ => format!("0x{}", hex(bytes)),
                }
                .into_bytes());
            }
            Stored::Text(text) => std::str::from_utf8(text)
                .map_err(|_| Problem::refused("This text is not UTF-8 and cannot be written"))?,
        };
        if kind == Kind::Bit && self.engine.is_mysql() {
            return Ok(format!("b'{text}'").into_bytes());
        }
        if kind.is_number() && is_number(text) {
            return Ok(text.as_bytes().to_vec());
        }
        if kind == Kind::Boolean && matches!(text, "true" | "false") {
            return Ok(text.as_bytes().to_vec());
        }
        if text.contains('\0') && !self.engine.is_mysql() {
            return match self.engine {
                Engine::Sqlite => {
                    Ok(format!("CAST(X'{}' AS TEXT)", hex(text.as_bytes())).into_bytes())
                }
                _ => Err(Problem::refused("PostgreSQL has no text with a zero byte")),
            };
        }
        let mut out = vec![b'\''];
        for byte in self.encoded(text)? {
            match byte {
                b'\'' => out.extend_from_slice(b"''"),
                b'\\' if self.escapes => out.extend_from_slice(b"\\\\"),
                0 if self.escapes => out.extend_from_slice(b"\\0"),
                b'\n' if self.escapes => out.extend_from_slice(b"\\n"),
                b'\r' if self.escapes => out.extend_from_slice(b"\\r"),
                26 if self.escapes => out.extend_from_slice(b"\\Z"),
                byte => out.push(byte),
            }
        }
        out.push(b'\'');
        Ok(out)
    }

    /// Reads a field of a `COPY` of `PostgreSQL`.
    pub(super) fn read_field(self, kind: Kind, field: &[u8]) -> Stored {
        if field == b"\\N" {
            return Stored::Null;
        }
        let mut text = Vec::with_capacity(field.len());
        let mut bytes = field.iter().copied().peekable();
        while let Some(byte) = bytes.next() {
            if byte != b'\\' {
                text.push(byte);
                continue;
            }
            let Some(next) = bytes.next() else {
                break;
            };
            text.push(match next {
                b'b' => 8,
                b'f' => 12,
                b'n' => b'\n',
                b'r' => b'\r',
                b't' => b'\t',
                b'v' => 11,
                b'0'..=b'7' => {
                    let mut code = u32::from(next - b'0');
                    for _ in 0..2 {
                        let Some(digit) = bytes.next_if(|byte| matches!(byte, b'0'..=b'7')) else {
                            break;
                        };
                        code = code * 8 + u32::from(digit - b'0');
                    }
                    u8::try_from(code & 0xFF).unwrap_or(0)
                }
                b'x' => {
                    let mut code = None;
                    for _ in 0..2 {
                        let digit = bytes.peek().and_then(|byte| char::from(*byte).to_digit(16));
                        let Some(digit) = digit else {
                            break;
                        };
                        bytes.next();
                        code = Some(code.unwrap_or(0) * 16 + digit);
                    }
                    code.and_then(|code| u8::try_from(code).ok())
                        .unwrap_or(b'x')
                }
                other => other,
            });
        }
        match kind {
            Kind::Integer => self.number(kind, &text),
            Kind::Boolean if text == b"t" => Stored::Text(b"true".to_vec()),
            Kind::Boolean if text == b"f" => Stored::Text(b"false".to_vec()),
            Kind::Binary => text
                .strip_prefix(b"\\x")
                .and_then(|digits| unhex(std::str::from_utf8(digits).ok()?))
                .map_or_else(|| Stored::Expression(field.to_vec()), Stored::Bytes),
            _ => self.text(text, kind),
        }
    }

    pub(super) fn write_field(self, kind: Kind, value: &Stored) -> Result<Vec<u8>> {
        let text = match value {
            Stored::Null => return Ok(b"\\N".to_vec()),
            Stored::Expression(raw) => return Ok(raw.clone()),
            Stored::Integer(number) => number.to_string().into_bytes(),
            Stored::Real(number) => crate::sqlite::real(*number).into_bytes(),
            Stored::Bytes(bytes) => format!("\\x{}", hex(bytes).to_lowercase()).into_bytes(),
            Stored::Text(text) if kind == Kind::Boolean && text == b"true" => b"t".to_vec(),
            Stored::Text(text) if kind == Kind::Boolean && text == b"false" => b"f".to_vec(),
            Stored::Text(text) => {
                let text = std::str::from_utf8(text).map_err(|_| {
                    Problem::refused("This text is not UTF-8 and cannot be written")
                })?;
                if text.contains('\0') {
                    return Err(Problem::refused("PostgreSQL has no text with a zero byte"));
                }
                self.encoded(text)?
            }
        };
        let mut out = Vec::with_capacity(text.len());
        for byte in text {
            match byte {
                b'\\' => out.extend_from_slice(b"\\\\"),
                8 => out.extend_from_slice(b"\\b"),
                12 => out.extend_from_slice(b"\\f"),
                b'\n' => out.extend_from_slice(b"\\n"),
                b'\r' => out.extend_from_slice(b"\\r"),
                b'\t' => out.extend_from_slice(b"\\t"),
                11 => out.extend_from_slice(b"\\v"),
                byte => out.push(byte),
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sql::lexer::tokens;
    use crate::sql::quote::Dialect;
    use proptest::prelude::*;

    const MYSQL: Writing = Writing {
        engine: Engine::MySql,
        escapes: true,
        charset: Charset::Utf8,
    };
    const POSTGRES: Writing = Writing {
        engine: Engine::Postgres,
        escapes: false,
        charset: Charset::Utf8,
    };

    fn read(writing: Writing, kind: Kind, width: usize, raw: &str) -> Stored {
        let dialect = Dialect {
            engine: writing.engine,
            plain_backslash: !writing.escapes,
            copy_of: None,
        };
        let pieces = tokens(dialect, raw);
        let pieces: Vec<(Token, &[u8])> = pieces
            .iter()
            .map(|piece| (piece.token, &raw.as_bytes()[piece.start..piece.end]))
            .collect();
        writing.read(kind, width, raw.as_bytes(), &pieces)
    }

    fn text(text: &str) -> Stored {
        Stored::Text(text.as_bytes().to_vec())
    }

    #[test]
    fn reads_every_form_that_programs_write() {
        for (writing, kind, raw, wanted) in [
            (MYSQL, Kind::Integer, "NULL", Stored::Null),
            (MYSQL, Kind::Text, "'NULL'", text("NULL")),
            (MYSQL, Kind::Text, "''", text("")),
            (MYSQL, Kind::Integer, "-5", Stored::Integer(-5)),
            (MYSQL, Kind::Integer, "'5'", Stored::Integer(5)),
            (
                MYSQL,
                Kind::Integer,
                "18446744073709551615",
                text("18446744073709551615"),
            ),
            (MYSQL, Kind::Integer, "007", text("007")),
            (MYSQL, Kind::Decimal, "-0.10", text("-0.10")),
            (MYSQL, Kind::Double, "1.5e-10", text("1.5e-10")),
            (
                MYSQL,
                Kind::Text,
                r"'a\'b''c\\\n\0\Z\%'",
                text("a'b'c\\\n\0\u{1a}\\%"),
            ),
            (MYSQL, Kind::Text, "\"a\"\"b\"", text("a\"b")),
            (MYSQL, Kind::Binary, "0x00FF", Stored::Bytes(vec![0, 255])),
            (MYSQL, Kind::Binary, "X'00ff'", Stored::Bytes(vec![0, 255])),
            (
                MYSQL,
                Kind::Binary,
                r"_binary 'a\0'",
                Stored::Bytes(vec![b'a', 0]),
            ),
            (MYSQL, Kind::Text, "0x61", text("a")),
            (MYSQL, Kind::Text, "N'a'", text("a")),
            (MYSQL, Kind::Bit, "b'101'", text("0101")),
            (MYSQL, Kind::Bit, "_binary '\x05'", text("0101")),
            (MYSQL, Kind::Date, "'0000-00-00'", text("0000-00-00")),
            (MYSQL, Kind::Text, "_latin1 'a'", text("a")),
            (
                MYSQL,
                Kind::DateTime,
                "NOW()",
                Stored::Expression(b"NOW()".to_vec()),
            ),
            (
                MYSQL,
                Kind::Integer,
                "0x10",
                Stored::Expression(b"0x10".to_vec()),
            ),
            (POSTGRES, Kind::Boolean, "TRUE", text("true")),
            (
                POSTGRES,
                Kind::Binary,
                r"'\x00ff'",
                Stored::Bytes(vec![0, 255]),
            ),
            (POSTGRES, Kind::Text, r"'a\n'", text(r"a\n")),
            (POSTGRES, Kind::Text, r"E'a\n\\'", text("a\n\\")),
            (
                POSTGRES,
                Kind::Text,
                r"E'\x41'",
                Stored::Expression(br"E'\x41'".to_vec()),
            ),
            (POSTGRES, Kind::Decimal, "'NaN'", text("NaN")),
        ] {
            assert_eq!(read(writing, kind, 4, raw), wanted, "{raw}");
        }
    }

    #[test]
    fn latin1_is_what_mysql_calls_so() {
        let latin = Writing {
            charset: Charset::Latin1,
            ..MYSQL
        };
        let all: Vec<u8> = (1..=255).collect();
        assert_eq!(to_latin(&from_latin(&all)), Some(all));
        assert_eq!(from_latin(&[0x80, 0xE9]), "\u{20ac}\u{e9}");
        assert_eq!(
            latin.write(Kind::Text, &text("\u{20ac}")),
            Ok(vec![b'\'', 0x80, b'\''])
        );
        assert!(latin.write(Kind::Text, &text("\u{1f511}")).is_err());
        let unknown = Writing {
            charset: Charset::Unknown,
            ..MYSQL
        };
        assert_eq!(
            unknown.text(vec![0xE9], Kind::Text),
            Stored::Bytes(vec![0xE9])
        );
        assert!(unknown.write(Kind::Text, &text("\u{e9}")).is_err());
    }

    proptest! {
        #[test]
        fn what_is_written_is_read(value: String, bytes: Vec<u8>, escapes: bool) {
            let writing = Writing { escapes, ..MYSQL };
            for (kind, value) in [(Kind::Text, text(&value)), (Kind::Binary, Stored::Bytes(bytes.clone()))] {
                let raw = String::from_utf8(writing.write(kind, &value).unwrap()).unwrap();
                let empty = Stored::Bytes(Vec::new());
                let wanted = if raw == "''" && kind == Kind::Binary { empty } else { value };
                prop_assert_eq!(read(writing, kind, 0, &raw), wanted);
            }
            let value = text(&value.replace('\0', ""));
            for (kind, value) in [(Kind::Text, value), (Kind::Binary, Stored::Bytes(bytes))] {
                let raw = String::from_utf8(POSTGRES.write(kind, &value).unwrap()).unwrap();
                prop_assert_eq!(read(POSTGRES, kind, 0, &raw), value.clone());
                let field = POSTGRES.write_field(kind, &value).unwrap();
                prop_assert!(!field.contains(&b'\t') && !field.contains(&b'\n'));
                prop_assert_eq!(POSTGRES.read_field(kind, &field), value);
            }
        }
    }
}
