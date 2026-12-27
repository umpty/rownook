//! Rows as text for other programs.

use crate::session::{Problem, Result};
use crate::sql::quote::Dialect;
use crate::value::{Kind, Tag, bits, hex, single};
use serde::Deserialize;
use std::fmt::Write;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Format {
    /// The value and nothing else.
    Plain,
    /// For a spreadsheet, with `NULL` as a word.
    Tsv,
    /// With names on the first line. `NULL` is nothing at all, and an empty text is two quotes.
    Csv,
    Insert,
    Json,
}

/// One cell with everything that is known of it.
#[derive(Clone, Copy, Debug)]
pub struct Cell<'a> {
    pub kind: Kind,
    pub width: usize,
    pub tag: Tag,
    pub bytes: Option<&'a [u8]>,
}

impl Cell<'_> {
    /// The value as text. Bytes are written in hexadecimal.
    fn text(self) -> Option<String> {
        let bytes = self.bytes?;
        if self.tag == Tag::Plain && self.kind == Kind::Bit {
            return Some(bits(bytes, self.width));
        }
        let is_bytes = self.tag == Tag::Blob || (self.tag == Tag::Plain && self.kind.is_bytes());
        match std::str::from_utf8(bytes) {
            Ok(text) if !is_bytes => Some(if self.kind == Kind::Float {
                single(text).unwrap_or_else(|| text.to_owned())
            } else {
                text.to_owned()
            }),
            _ => Some(format!("0x{}", hex(bytes))),
        }
    }

    /// A number stays a number only when every reader gets the same one.
    fn json(self) -> serde_json::Value {
        const LARGEST_SAFE: i64 = 1 << 53;
        let Some(text) = self.text() else {
            return serde_json::Value::Null;
        };
        match (self.kind, self.tag) {
            (Kind::Integer | Kind::Year, _) | (_, Tag::Integer) => match text.parse::<i64>() {
                Ok(number) if (-LARGEST_SAFE..=LARGEST_SAFE).contains(&number) => number.into(),
                _ => text.into(),
            },
            (Kind::Double | Kind::Float, _) | (_, Tag::Real) => match text.parse::<f64>() {
                Ok(number) if number.is_finite() => number.into(),
                _ => text.into(),
            },
            (Kind::Boolean, _) if text == "true" || text == "false" => (text == "true").into(),
            (Kind::Json, _) if text.len() < 1 << 20 => {
                // Digits that an ordinary reader would lose stay in the text.
                match serde_json::from_str::<serde_json::Value>(&text) {
                    Ok(value) if value == text.replace(' ', "") => value,
                    _ => text.into(),
                }
            }
            _ => text.into(),
        }
    }
}

fn quoted(text: &str, separator: char) -> String {
    if text.contains([separator, '"', '\n', '\r']) || text.starts_with(' ') || text.ends_with(' ') {
        format!("\"{}\"", text.replace('"', "\"\""))
    } else {
        text.to_owned()
    }
}

/// Builds the text row by row.
#[derive(Debug)]
pub struct Writer {
    format: Format,
    dialect: Dialect,
    table: String,
    names: Vec<String>,
    text: String,
    rows: usize,
}

impl Writer {
    pub fn new(format: Format, dialect: Dialect, table: &str, names: Vec<String>) -> Self {
        let mut text = String::new();
        if format == Format::Csv {
            let head: Vec<String> = names.iter().map(|name| quoted(name, ',')).collect();
            text = head.join(",") + "\r\n";
        }
        Self {
            format,
            dialect,
            table: table.to_owned(),
            names,
            text,
            rows: 0,
        }
    }

    pub fn row(&mut self, cells: &[Cell<'_>]) -> Result<()> {
        match self.format {
            Format::Plain | Format::Tsv => {
                if self.rows > 0 {
                    self.text.push('\n');
                }
                let cells: Vec<String> = cells
                    .iter()
                    .map(|cell| match (cell.text(), self.format) {
                        (None, Format::Plain) => String::new(),
                        (Some(text), Format::Plain) => text,
                        (None, _) => "NULL".to_owned(),
                        (Some(text), _) => quoted(&text, '\t'),
                    })
                    .collect();
                self.text.push_str(&cells.join("\t"));
            }
            Format::Csv => {
                let cells: Vec<String> = cells
                    .iter()
                    .map(|cell| match cell.text() {
                        None => String::new(),
                        Some(text) if text.is_empty() => "\"\"".to_owned(),
                        Some(text) => quoted(&text, ','),
                    })
                    .collect();
                self.text.push_str(&cells.join(","));
                self.text.push_str("\r\n");
            }
            Format::Insert => {
                let names: Vec<String> = self
                    .names
                    .iter()
                    .map(|name| self.dialect.name(name))
                    .collect();
                let values = cells
                    .iter()
                    .map(|cell| {
                        self.dialect
                            .cell(cell.kind, cell.width, cell.tag, cell.bytes)
                    })
                    .collect::<Result<Vec<String>>>()?;
                let (table, names) = (&self.table, names.join(", "));
                let values = values.join(", ");
                writeln!(
                    self.text,
                    "INSERT INTO {table} ({names}) VALUES ({values});"
                )
                .map_err(Problem::refused)?;
            }
            Format::Json => {
                self.text
                    .push_str(if self.rows == 0 { "[\n" } else { ",\n" });
                let object: serde_json::Map<String, serde_json::Value> = self
                    .names
                    .iter()
                    .cloned()
                    .zip(cells.iter().map(|cell| cell.json()))
                    .collect();
                self.text
                    .push_str(&serde_json::Value::Object(object).to_string());
            }
        }
        self.rows += 1;
        Ok(())
    }

    /// What was built so far, which is then no longer here.
    pub fn take(&mut self) -> String {
        std::mem::take(&mut self.text)
    }

    pub fn len(&self) -> usize {
        self.text.len()
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    pub fn finish(mut self) -> String {
        if self.format == Format::Json {
            self.text
                .push_str(if self.rows == 0 { "[]\n" } else { "\n]\n" });
        }
        self.text
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::Engine;

    fn write(format: Format, cells: &[(Kind, Option<&str>)]) -> String {
        let names = (0..cells.len()).map(|at| format!("c{at}")).collect();
        let mut writer = Writer::new(format, Dialect::new(Engine::MySql, false), "`t`", names);
        let cells: Vec<Cell<'_>> = cells
            .iter()
            .map(|(kind, text)| Cell {
                kind: *kind,
                width: 0,
                tag: if text.is_some() {
                    Tag::Plain
                } else {
                    Tag::Null
                },
                bytes: text.map(str::as_bytes),
            })
            .collect();
        writer.row(&cells).unwrap();
        writer.finish()
    }

    #[test]
    fn null_and_empty_stay_apart() {
        let cells = [
            (Kind::Text, None),
            (Kind::Text, Some("")),
            (Kind::Text, Some("NULL")),
        ];
        assert_eq!(write(Format::Csv, &cells), "c0,c1,c2\r\n,\"\",NULL\r\n");
        assert_eq!(
            write(Format::Json, &cells),
            "[\n{\"c0\":null,\"c1\":\"\",\"c2\":\"NULL\"}\n]\n"
        );
        assert_eq!(
            write(Format::Insert, &cells),
            "INSERT INTO `t` (`c0`, `c1`, `c2`) VALUES (NULL, '', 'NULL');\n"
        );
    }

    #[test]
    fn numbers_keep_their_digits_in_json() {
        let cells = [
            (Kind::Integer, Some("7")),
            (Kind::Integer, Some("9007199254740993")),
            (Kind::Decimal, Some("0.10")),
            (Kind::Json, Some("{\"a\": 12345678901234567890}")),
        ];
        let text = write(Format::Json, &cells);
        assert!(
            text.contains("\"c0\":7,\"c1\":\"9007199254740993\",\"c2\":\"0.10\""),
            "{text}"
        );
        assert!(text.contains("12345678901234567890"), "{text}");
    }

    #[test]
    fn quotes_what_would_break_a_line() {
        let cells = [(Kind::Text, Some("a,\"b\"\nc")), (Kind::Binary, Some("ab"))];
        assert_eq!(
            write(Format::Csv, &cells),
            "c0,c1\r\n\"a,\"\"b\"\"\nc\",0x6162\r\n"
        );
        assert_eq!(write(Format::Tsv, &cells), "\"a,\"\"b\"\"\nc\"\t0x6162");
        assert_eq!(write(Format::Plain, &cells[..1]), "a,\"b\"\nc");
    }
}
