//! Rows as the server sent them. Nothing is converted on the way.

use serde::{Deserialize, Serialize};

/// What a cell holds. A file of `SQLite` decides this for every cell, a server for the whole column.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Tag {
    Null,
    /// Bytes whose meaning the column tells.
    Plain,
    Integer,
    Real,
    Text,
    Blob,
}

/// Rows in one piece of memory: the bytes of all cells behind each other, and where each one ends.
#[derive(Clone, Debug, Default)]
pub struct Rows {
    width: usize,
    count: usize,
    bytes: Vec<u8>,
    ends: Vec<usize>,
    tags: Vec<Tag>,
}

impl Rows {
    pub fn new(width: usize) -> Self {
        Self {
            width,
            ..Self::default()
        }
    }

    pub fn len(&self) -> usize {
        self.count
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    pub fn width(&self) -> usize {
        self.width
    }

    /// The memory it takes, roughly.
    pub fn size(&self) -> usize {
        self.bytes.len() + self.ends.len() * 9
    }

    pub fn push(&mut self, cell: Option<&[u8]>) {
        self.push_tagged(
            if cell.is_some() {
                Tag::Plain
            } else {
                Tag::Null
            },
            cell.unwrap_or_default(),
        );
    }

    pub fn push_tagged(&mut self, tag: Tag, cell: &[u8]) {
        self.bytes.extend_from_slice(cell);
        self.ends.push(self.bytes.len());
        self.tags.push(tag);
    }

    /// Closes a row. Every row has a cell for every column.
    pub fn end_row(&mut self) {
        self.count += 1;
        assert_eq!(
            self.ends.len(),
            self.count * self.width,
            "a row is complete"
        );
    }

    /// The bytes of a cell, or `None` for `NULL`.
    pub fn cell(&self, row: usize, column: usize) -> Option<&[u8]> {
        let place = row * self.width + column;
        if self.tags[place] == Tag::Null {
            return None;
        }
        let start = if place == 0 { 0 } else { self.ends[place - 1] };
        Some(&self.bytes[start..self.ends[place]])
    }

    pub fn tag(&self, row: usize, column: usize) -> Tag {
        self.tags[row * self.width + column]
    }

    /// Adds one row of another block.
    pub fn push_row(&mut self, from: &Self, row: usize) {
        for column in 0..self.width {
            self.push_tagged(
                from.tag(row, column),
                from.cell(row, column).unwrap_or_default(),
            );
        }
        self.end_row();
    }

    /// The same rows in the opposite order.
    #[must_use]
    pub fn reversed(&self) -> Self {
        let mut rows = Self::new(self.width);
        for row in (0..self.count).rev() {
            rows.push_row(self, row);
        }
        rows
    }
}

/// What kind of value a column holds, as far as it matters for showing, comparing and writing it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Kind {
    Integer,
    Decimal,
    Float,
    Double,
    Bit,
    Boolean,
    Text,
    Binary,
    Json,
    Date,
    Time,
    DateTime,
    Timestamp,
    Year,
    Choice,
    Spatial,
    Other,
}

impl Kind {
    pub fn is_number(self) -> bool {
        matches!(
            self,
            Self::Integer | Self::Decimal | Self::Float | Self::Double | Self::Year
        )
    }

    /// Cells of this kind hold bytes and not text.
    pub fn is_bytes(self) -> bool {
        matches!(self, Self::Binary | Self::Spatial | Self::Bit)
    }
}

/// A column of a result.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Column {
    pub name: String,
    pub kind: Kind,
    /// The type in the words of the server, when it is known.
    #[serde(rename = "type")]
    pub type_name: String,
}

impl Column {
    pub fn new(name: impl Into<String>, kind: Kind, type_name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            kind,
            type_name: type_name.into(),
        }
    }

    /// How many digits a `BIT` has.
    pub fn bits(&self) -> usize {
        self.type_name
            .strip_prefix("bit(")
            .and_then(|rest| rest.strip_suffix(')')?.parse().ok())
            .unwrap_or(0)
    }
}

const DIGITS: &[u8; 16] = b"0123456789ABCDEF";

pub fn hex(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        text.push(char::from(DIGITS[usize::from(byte >> 4)]));
        text.push(char::from(DIGITS[usize::from(byte & 15)]));
    }
    text
}

/// The bytes that `text` names in hexadecimal, or `None` when it is something else.
pub fn unhex(text: &str) -> Option<Vec<u8>> {
    let digits = text.as_bytes();
    if !digits.len().is_multiple_of(2) {
        return None;
    }
    digits
        .chunks(2)
        .map(|pair| {
            let high = char::from(pair[0]).to_digit(16)?;
            let low = char::from(pair[1]).to_digit(16)?;
            u8::try_from(high * 16 + low).ok()
        })
        .collect()
}

/// The digits of a `BIT` value of `width` bits.
pub fn bits(bytes: &[u8], width: usize) -> String {
    let all = bytes
        .iter()
        .fold(String::new(), |all, byte| all + &format!("{byte:08b}"));
    let width = if width == 0 { all.len() } else { width };
    if all.len() < width {
        format!("{all:0>width$}")
    } else {
        all[all.len() - width..].to_owned()
    }
}

/// The shortest digits that name exactly this single precision number, from the digits of the double it was sent as.
pub fn single(text: &str) -> Option<String> {
    #[expect(
        clippy::cast_possible_truncation,
        reason = "the value was a single before it was sent"
    )]
    let number = text.parse::<f64>().ok()? as f32;
    let size = number.abs();
    Some(if size == 0.0 || (1e-4..1e16).contains(&size) {
        number.to_string()
    } else {
        format!("{number:e}")
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn keeps_null_apart_from_empty() {
        let mut rows = Rows::new(3);
        rows.push(None);
        rows.push(Some(b""));
        rows.push(Some(b"a"));
        rows.end_row();
        assert_eq!(rows.cell(0, 0), None);
        assert_eq!(rows.cell(0, 1), Some(&b""[..]));
        assert_eq!(rows.cell(0, 2), Some(&b"a"[..]));
    }

    #[test]
    fn turns_rows_around() {
        let mut rows = Rows::new(1);
        for cell in [b"1", b"2", b"3"] {
            rows.push(Some(cell));
            rows.end_row();
        }
        let turned = rows.reversed();
        assert_eq!(turned.cell(0, 0), Some(&b"3"[..]));
        assert_eq!(turned.cell(2, 0), Some(&b"1"[..]));
    }

    #[test]
    fn writes_bits_in_the_width_of_the_column() {
        assert_eq!(bits(&[0b101], 3), "101");
        assert_eq!(bits(&[0b1], 3), "001");
        assert_eq!(bits(&[1, 0], 10), "0100000000");
    }

    #[test]
    fn refuses_what_is_not_hexadecimal() {
        assert_eq!(unhex("0"), None);
        assert_eq!(unhex("+1"), None);
        assert_eq!(unhex("zz"), None);
        assert_eq!(unhex("00fF"), Some(vec![0, 255]));
    }

    proptest! {
        #[test]
        fn hexadecimal_comes_back(bytes: Vec<u8>) {
            prop_assert_eq!(unhex(&hex(&bytes)), Some(bytes));
        }

        #[test]
        fn a_single_comes_back(number: f32) {
            prop_assume!(number.is_finite());
            let shown = single(&f64::from(number).to_string()).unwrap();
            prop_assert_eq!(shown.parse::<f32>().unwrap().to_bits(), number.to_bits());
        }
    }
}
