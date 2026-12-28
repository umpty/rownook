//! The pieces of a dump by their place in the file, with no more in memory than the longest of them.

use crate::session::{Problem, Result};
use crate::sql::lexer::{Lexer, Piece, Token};
use crate::sql::quote::Dialect;
use std::io::Read;

const CHUNK: usize = 1 << 18;
/// No server takes a value that is longer.
const LONGEST: usize = 1 << 30;

/// A piece by its place in the file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Mark {
    pub token: Token,
    pub start: u64,
    pub end: u64,
}

pub(super) struct Tokens<R> {
    input: R,
    pub dialect: Dialect,
    buffer: Vec<u8>,
    /// Where the buffer begins in the file.
    base: u64,
    /// What was read before this place of the buffer is done with.
    at: usize,
    /// Everything from here on stays in the buffer, although it was read.
    kept: Option<usize>,
    is_over: bool,
    is_executed: bool,
    chunk: usize,
}

impl<R: Read> Tokens<R> {
    pub(super) fn new(input: R, dialect: Dialect) -> Self {
        Self {
            input,
            dialect,
            buffer: Vec::new(),
            base: 0,
            at: 0,
            kept: None,
            is_over: false,
            is_executed: false,
            chunk: CHUNK,
        }
    }

    pub(super) fn place(&self) -> u64 {
        self.base + self.at as u64
    }

    fn fill(&mut self) -> Result<()> {
        let done = self.kept.unwrap_or(self.at).min(self.at);
        if done > 0 {
            self.buffer.drain(..done);
            self.base += done as u64;
            self.at -= done;
            self.kept = self.kept.map(|_| 0);
        }
        if self.buffer.len() > LONGEST {
            return Err(Problem::refused("The file holds a value of more than 1 GB"));
        }
        // Growing with what is there already keeps looking through a long value again from taking forever.
        let wanted = self.chunk.max(self.buffer.len());
        let read = (&mut self.input)
            .take(wanted as u64)
            .read_to_end(&mut self.buffer)
            .map_err(Problem::refused)?;
        self.is_over = read < wanted;
        Ok(())
    }

    fn local(&self, place: u64) -> usize {
        usize::try_from(place.saturating_sub(self.base)).unwrap_or(usize::MAX)
    }

    /// The next piece, without space and comments before it.
    pub(super) fn next(&mut self) -> Result<Option<Mark>> {
        loop {
            let rest = &self.buffer[self.at..];
            let mut lexer = Lexer::new(self.dialect, rest);
            lexer.is_executed = self.is_executed;
            let piece = lexer.next_piece();
            // At the edge of what was read, a piece or a comment could go on.
            let is_open = piece.is_none_or(|piece| piece.end + 1 >= rest.len());
            if is_open && !self.is_over {
                self.fill()?;
                continue;
            }
            let Some(Piece { token, start, end }) = piece else {
                self.at = self.buffer.len();
                return Ok(None);
            };
            self.is_executed = lexer.is_executed;
            let from = self.place();
            self.at += end;
            return Ok(Some(Mark {
                token,
                start: from + start as u64,
                end: from + end as u64,
            }));
        }
    }

    /// The bytes of the piece that was read last, or of anything that is kept.
    pub(super) fn bytes(&self, mark: Mark) -> &[u8] {
        &self.buffer[self.local(mark.start)..self.local(mark.end)]
    }

    pub(super) fn is(&self, mark: Mark, word: &str) -> bool {
        mark.token == Token::Word && self.bytes(mark).eq_ignore_ascii_case(word.as_bytes())
    }

    pub(super) fn is_symbol(&self, mark: Mark, symbol: u8) -> bool {
        mark.token == Token::Symbol && self.bytes(mark) == [symbol]
    }

    /// Keeps everything from a place on, until `let_go`.
    pub(super) fn keep(&mut self, from: u64) {
        self.kept = Some(self.local(from));
    }

    pub(super) fn let_go(&mut self) {
        self.kept = None;
    }

    /// What was kept, up to the piece that was read last.
    pub(super) fn kept(&self) -> &[u8] {
        &self.buffer[self.kept.unwrap_or(self.at)..self.at]
    }

    /// Goes to a place that is still in the buffer.
    pub(super) fn go_to(&mut self, place: u64) {
        self.at = self.local(place).min(self.buffer.len());
    }

    /// What stands between two places. Nothing when it was let go.
    pub(super) fn text(&self, start: u64, end: u64) -> String {
        let bytes = if start < self.base {
            None
        } else {
            self.buffer.get(self.local(start)..self.local(end))
        };
        String::from_utf8_lossy(bytes.unwrap_or_default()).into_owned()
    }

    pub(super) fn starts_with(&mut self, place: u64, wanted: &[u8]) -> Result<bool> {
        let kept = self.kept;
        if self.buffer.len() < self.local(place) + wanted.len() && !self.is_over {
            self.kept = Some(kept.unwrap_or(self.at).min(self.local(place)));
            self.fill()?;
            if kept.is_none() {
                self.kept = None;
            }
        }
        Ok(self.buffer[self.local(place)..].starts_with(wanted))
    }

    /// Steps over the mark that some programs put in front of UTF-8.
    pub(super) fn skip_mark(&mut self) -> Result<()> {
        if self.starts_with(self.place(), b"\xEF\xBB\xBF")? {
            self.at += 3;
        }
        Ok(())
    }

    /// The rest of the line, with the end of it.
    pub(super) fn line(&mut self) -> Result<Vec<u8>> {
        let mut looked = 0;
        loop {
            let rest = &self.buffer[self.at..];
            let found = rest[looked..].iter().position(|byte| *byte == b'\n');
            if let Some(found) = found {
                let line = rest[..=looked + found].to_vec();
                self.at += line.len();
                return Ok(line);
            }
            if self.is_over {
                let line = rest.to_vec();
                self.at = self.buffer.len();
                return Ok(line);
            }
            looked = rest.len();
            self.fill()?;
        }
    }

    /// Steps over the end of a line, when nothing else comes before it.
    pub(super) fn skip_line_end(&mut self) -> Result<()> {
        if self.buffer.len() < self.at + 2 && !self.is_over {
            self.fill()?;
        }
        let rest = &self.buffer[self.at..];
        if rest.starts_with(b"\r\n") {
            self.at += 2;
        } else if rest.starts_with(b"\n") {
            self.at += 1;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::Engine;
    use crate::sql::lexer::tokens;
    use proptest::prelude::*;

    #[test]
    fn a_value_longer_than_a_chunk_is_one_piece() {
        let text = format!(
            "a '{}''b' -- {}\nc",
            "x".repeat(CHUNK * 3),
            "y".repeat(CHUNK)
        );
        let mut found = Tokens::new(text.as_bytes(), Dialect::new(Engine::MySql, false));
        let first = found.next().unwrap().unwrap();
        assert_eq!(found.bytes(first), b"a");
        let long = found.next().unwrap().unwrap();
        assert_eq!(long.end - long.start, CHUNK as u64 * 3 + 5);
        let last = found.next().unwrap().unwrap();
        assert_eq!(
            (found.bytes(last), last.end),
            (&b"c"[..], text.len() as u64)
        );
        assert_eq!(found.next(), Ok(None));
    }

    proptest! {
        /// The same pieces come out as from a text that is there as a whole.
        #[test]
        fn pieces_do_not_depend_on_how_a_file_is_read(text in "[a-c'\"`;()/*!\\-# \\n\\\\$]{0,60}", which in 0..3usize, chunk in 1..5usize) {
            let engine = [Engine::MySql, Engine::Postgres, Engine::Sqlite][which];
            let dialect = Dialect::new(engine, false);
            let whole: Vec<(Token, u64, u64)> = tokens(dialect, &text)
                .into_iter()
                .map(|piece| (piece.token, piece.start as u64, piece.end as u64))
                .collect();
            let mut slow = Tokens::new(text.as_bytes(), dialect);
            slow.chunk = chunk;
            let mut found = Vec::new();
            while let Some(mark) = slow.next().unwrap() {
                found.push((mark.token, mark.start, mark.end));
            }
            prop_assert_eq!(found, whole);
        }
    }
}
