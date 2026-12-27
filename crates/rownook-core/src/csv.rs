//! Reads tables that other programs wrote as text.

/// One field, and whether it stood in quotes. Without them, an empty one can mean that there is nothing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Field {
    pub text: Vec<u8>,
    pub quoted: bool,
}

/// One record with the number of the line it starts on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Record {
    pub line: u64,
    pub fields: Vec<Field>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Place {
    /// Before the first letter of a field.
    Start,
    Plain,
    Quoted,
    /// After a quote in a quoted field: the end of it, or the first of two.
    Quote,
}

/// Reads records out of a text that arrives in pieces.
#[derive(Debug)]
pub struct Reader {
    separator: u8,
    place: Place,
    field: Field,
    fields: Vec<Field>,
    line: u64,
    start: u64,
    after_return: bool,
}

impl Reader {
    pub fn new(separator: u8) -> Self {
        Self {
            separator,
            place: Place::Start,
            field: Field::default(),
            fields: Vec::new(),
            line: 1,
            start: 1,
            after_return: false,
        }
    }

    fn end_field(&mut self) {
        self.fields.push(std::mem::take(&mut self.field));
        self.place = Place::Start;
    }

    fn end_record(&mut self, records: &mut Vec<Record>) {
        // An empty line is no record with one empty field.
        if self.fields.is_empty() && self.field == Field::default() {
            self.start = self.line;
            return;
        }
        self.end_field();
        records.push(Record {
            line: self.start,
            fields: std::mem::take(&mut self.fields),
        });
        self.start = self.line;
    }

    /// The records that end in `piece`.
    pub fn feed(&mut self, piece: &[u8]) -> Vec<Record> {
        let mut records = Vec::new();
        for byte in piece {
            let was_return = std::mem::take(&mut self.after_return);
            if *byte == b'\n' {
                self.line += 1;
            }
            match (self.place, *byte) {
                (Place::Quoted, b'"') => self.place = Place::Quote,
                (Place::Quoted, byte) => self.field.text.push(byte),
                (Place::Quote, b'"') => {
                    self.field.text.push(b'"');
                    self.place = Place::Quoted;
                }
                (_, b'\n') if was_return => self.start = self.line,
                (_, b'\n') => self.end_record(&mut records),
                (_, b'\r') => {
                    self.after_return = true;
                    self.end_record(&mut records);
                }
                (_, byte) if byte == self.separator => self.end_field(),
                (Place::Start, b'"') => {
                    self.field.quoted = true;
                    self.place = Place::Quoted;
                }
                (_, byte) => {
                    self.field.text.push(byte);
                    self.place = Place::Plain;
                }
            }
        }
        records
    }

    /// What is left at the end. An error is the line of a quote that never closes.
    pub fn finish(mut self) -> Result<Option<Record>, u64> {
        if self.place == Place::Quoted {
            return Err(self.start);
        }
        let mut records = Vec::new();
        self.end_record(&mut records);
        Ok(records.pop())
    }
}

/// The separator that cuts the first lines into the most fields of the same number.
pub fn separator(start: &[u8]) -> u8 {
    let score = |separator: u8| {
        let records = Reader::new(separator).feed(start);
        let width = records.first().map_or(0, |record| record.fields.len());
        let same = records
            .iter()
            .filter(|record| record.fields.len() == width)
            .count();
        if width < 2 {
            0
        } else {
            same * 1000 / records.len() * 100 + width.min(99)
        }
    };
    *b",;\t|"
        .iter()
        .rev()
        .max_by_key(|separator| score(**separator))
        .unwrap_or(&b',')
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::Engine;
    use crate::sql::quote::Dialect;
    use crate::text::{Cell, Format, Writer};
    use crate::value::{Kind, Tag};
    use proptest::prelude::*;

    fn read(text: &str) -> Vec<Vec<(String, bool)>> {
        let mut reader = Reader::new(b',');
        let mut records = reader.feed(text.as_bytes());
        records.extend(reader.finish().unwrap());
        records
            .into_iter()
            .map(|record| {
                let text = |field: Field| (String::from_utf8(field.text).unwrap(), field.quoted);
                record.fields.into_iter().map(text).collect()
            })
            .collect()
    }

    #[test]
    fn reads_what_others_write() {
        let plain = |text: &str| (text.to_owned(), false);
        let quoted = |text: &str| (text.to_owned(), true);
        assert_eq!(
            read("a,b\r\n1,\r\n"),
            [[plain("a"), plain("b")], [plain("1"), plain("")]]
        );
        assert_eq!(
            read("\"a\"\"b\",\"\",\"x\ny\""),
            [[quoted("a\"b"), quoted(""), quoted("x\ny")]]
        );
        assert_eq!(read("a\n\n\nb"), [[plain("a")], [plain("b")]]);
        assert_eq!(read("a\rb"), [[plain("a")], [plain("b")]]);
        assert_eq!(read("a\"b,c"), [[plain("a\"b"), plain("c")]]);
        assert_eq!(read(""), Vec::<Vec<(String, bool)>>::new());
        let mut open = Reader::new(b',');
        open.feed(b"a\n\"b");
        assert_eq!(open.finish(), Err(2));
    }

    #[test]
    fn counts_lines_also_inside_of_quotes() {
        let mut reader = Reader::new(b',');
        let records = reader.feed(b"a\r\n\"b\nc\"\r\nd\r\n");
        let lines: Vec<u64> = records.iter().map(|record| record.line).collect();
        assert_eq!(lines, [1, 2, 4]);
    }

    #[test]
    fn finds_the_separator() {
        assert_eq!(separator(b"a;b;c\n1,5;2;3\n"), b';');
        assert_eq!(separator(b"a,b\n1,2\n"), b',');
        assert_eq!(separator(b"a\tb, c\n1\t2\n"), b'\t');
        assert_eq!(separator(b"a\nb\n"), b',');
    }

    proptest! {
        /// What is written here is read back, in whatever pieces it arrives.
        #[test]
        fn what_is_written_is_read(rows in prop::collection::vec(prop::collection::vec(prop::option::of("[a,;\"\r\n \t0\u{e9}]{0,4}"), 3), 1..6), size in 1..7usize) {
            let dialect = Dialect::new(Engine::MySql, false);
            let names = ["x", "y", "z"].map(str::to_owned).to_vec();
            let mut writer = Writer::new(Format::Csv, dialect, "t", names);
            for row in &rows {
                let cells: Vec<Cell<'_>> = row
                    .iter()
                    .map(|text| Cell {
                        kind: Kind::Text,
                        width: 0,
                        tag: if text.is_some() { Tag::Plain } else { Tag::Null },
                        bytes: text.as_ref().map(String::as_bytes),
                    })
                    .collect();
                writer.row(&cells).unwrap();
            }
            let text = writer.finish();
            let mut reader = Reader::new(b',');
            let mut records: Vec<Record> = text.as_bytes().chunks(size).flat_map(|piece| reader.feed(piece)).collect();
            records.extend(reader.finish().unwrap());
            let found: Vec<Vec<Option<String>>> = records
                .into_iter()
                .skip(1)
                .map(|record| {
                    record
                        .fields
                        .into_iter()
                        .map(|field| (field.quoted || !field.text.is_empty()).then(|| String::from_utf8(field.text).unwrap()))
                        .collect()
                })
                .collect();
            prop_assert_eq!(found, rows);
        }
    }
}
