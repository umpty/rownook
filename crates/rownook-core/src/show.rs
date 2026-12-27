//! Cells for a screen: short, and never something that could be taken for something else.

use crate::value::{Kind, Tag, bits, hex, single};
use serde::Serialize;

const MOST_LETTERS: usize = 300;
const MOST_BYTES: usize = 32;

/// `NULL` is written as such by the reader of this, so that a text `NULL` stays a text.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum Shown {
    Null,
    Text(String),
    /// The start of a longer text.
    Start {
        start: String,
    },
    Bytes {
        hex: String,
        more: bool,
    },
}

/// One cell. `is_cut` tells that `cell` is only the start of the value.
pub fn show(kind: Kind, width: usize, tag: Tag, cell: Option<&[u8]>, is_cut: bool) -> Shown {
    let Some(cell) = cell else {
        return Shown::Null;
    };
    if tag == Tag::Plain && kind == Kind::Bit {
        return Shown::Text(bits(cell, width));
    }
    let text = match (tag, kind.is_bytes()) {
        (Tag::Blob, _) | (Tag::Plain, true) => None,
        _ => std::str::from_utf8(cell).ok(),
    };
    let Some(text) = text else {
        return Shown::Bytes {
            hex: hex(&cell[..cell.len().min(MOST_BYTES)]),
            more: is_cut || cell.len() > MOST_BYTES,
        };
    };
    if kind == Kind::Float
        && let Some(text) = single(text)
    {
        return Shown::Text(text);
    }
    match text.char_indices().nth(MOST_LETTERS) {
        Some((end, _)) => Shown::Start {
            start: text[..end].to_owned(),
        },
        None if is_cut => Shown::Start {
            start: text.to_owned(),
        },
        None => Shown::Text(text.to_owned()),
    }
}

/// A whole value, for a window of its own and for the clipboard.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Whole {
    pub text: Option<String>,
    pub hex: Option<String>,
    pub bytes: usize,
}

/// More than this is not handed to a window.
const LARGEST_WHOLE: usize = 32 << 20;

pub fn whole(
    kind: Kind,
    width: usize,
    tag: Tag,
    cell: Option<&[u8]>,
) -> crate::session::Result<Whole> {
    let bytes = cell.map_or(0, <[u8]>::len);
    if bytes > LARGEST_WHOLE {
        return Err(crate::session::Problem::refused(format!(
            "The value has {bytes} bytes, too many to show"
        )));
    }
    let mut whole = Whole {
        text: None,
        hex: None,
        bytes,
    };
    if let Some(cell) = cell {
        let is_text = !(tag == Tag::Blob || (tag == Tag::Plain && kind.is_bytes()));
        match std::str::from_utf8(cell).ok().filter(|_| is_text) {
            _ if tag == Tag::Plain && kind == Kind::Bit => whole.text = Some(bits(cell, width)),
            Some(text) if kind == Kind::Float => {
                whole.text = Some(single(text).unwrap_or_else(|| text.to_owned()));
            }
            Some(text) => whole.text = Some(text.to_owned()),
            None => whole.hex = Some(hex(cell)),
        }
    }
    Ok(whole)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(cell: &[u8]) -> Shown {
        show(Kind::Text, 0, Tag::Plain, Some(cell), false)
    }

    #[test]
    fn null_is_not_the_word() {
        assert_eq!(show(Kind::Text, 0, Tag::Null, None, false), Shown::Null);
        assert_eq!(text(b"NULL"), Shown::Text("NULL".to_owned()));
        assert_eq!(text(b""), Shown::Text(String::new()));
    }

    #[test]
    fn what_is_no_text_is_shown_as_bytes() {
        assert_eq!(
            text(&[0xFF, 0x00]),
            Shown::Bytes {
                hex: "FF00".to_owned(),
                more: false
            }
        );
    }

    #[test]
    fn says_when_there_is_more() {
        let long = "\u{e9}".repeat(MOST_LETTERS + 1);
        let Shown::Start { start } = text(long.as_bytes()) else {
            panic!("the end is missing without a word");
        };
        assert_eq!(start.chars().count(), MOST_LETTERS);
        assert!(matches!(
            show(Kind::Text, 0, Tag::Plain, Some(b"a"), true),
            Shown::Start { .. }
        ));
    }

    #[test]
    fn a_single_has_no_digits_it_never_had() {
        let shown = show(
            Kind::Float,
            0,
            Tag::Plain,
            Some(b"0.10000000149011612"),
            false,
        );
        assert_eq!(shown, Shown::Text("0.1".to_owned()));
    }
}
