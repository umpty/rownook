//! Takes SQL apart, as far as needed to know what is code and what is not.

use crate::session::Engine;
use crate::sql::quote::Dialect;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Token {
    Word,
    Number,
    Text,
    /// A name in quotes.
    Name,
    Symbol,
    /// The first or last mark of a comment that `MySQL` runs.
    Executed,
}

/// A piece of code, by its place in the text. Space and comments are left out.
#[derive(Clone, Copy, Debug)]
pub struct Piece {
    pub token: Token,
    pub start: usize,
    pub end: usize,
}

impl Piece {
    pub fn is(&self, text: impl AsRef<[u8]>, word: &str) -> bool {
        self.token == Token::Word
            && text.as_ref()[self.start..self.end].eq_ignore_ascii_case(word.as_bytes())
    }

    pub fn is_symbol(&self, text: impl AsRef<[u8]>, symbol: &str) -> bool {
        self.token == Token::Symbol && &text.as_ref()[self.start..self.end] == symbol.as_bytes()
    }
}

/// Reads one piece after the other.
pub(crate) struct Lexer<'a> {
    dialect: Dialect,
    bytes: &'a [u8],
    pub(crate) at: usize,
    pub(crate) is_executed: bool,
}

fn is_word(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'$' || byte >= 0x80
}

impl<'a> Lexer<'a> {
    pub(crate) fn new(dialect: Dialect, bytes: &'a [u8]) -> Self {
        Self {
            dialect,
            bytes,
            at: 0,
            is_executed: false,
        }
    }

    fn peek(&self, ahead: usize) -> u8 {
        self.bytes.get(self.at + ahead).copied().unwrap_or(0)
    }

    /// The end of something in quotes that starts here.
    fn quoted(&self, from: usize, close: u8, backslash: bool) -> usize {
        let mut at = from + 1;
        while at < self.bytes.len() {
            if backslash && self.bytes[at] == b'\\' {
                at += 2;
            } else if self.bytes[at] != close {
                at += 1;
            } else if self.bytes.get(at + 1) == Some(&close) && close != b']' {
                at += 2;
            } else {
                return at + 1;
            }
        }
        self.bytes.len()
    }

    fn line_end(&self) -> usize {
        self.bytes[self.at..]
            .iter()
            .position(|byte| *byte == b'\n')
            .map_or(self.bytes.len(), |length| self.at + length)
    }

    fn comment_end(&self) -> usize {
        let nests = self.dialect.engine == Engine::Postgres;
        let mut depth = 0;
        let mut at = self.at;
        while at < self.bytes.len() {
            if self.bytes[at..].starts_with(b"*/") {
                depth -= 1;
                at += 2;
                if depth == 0 {
                    return at;
                }
            } else if self.bytes[at..].starts_with(b"/*") && (nests || depth == 0) {
                depth += 1;
                at += 2;
            } else {
                at += 1;
            }
        }
        self.bytes.len()
    }

    /// Goes over space and comments. Returns the mark of a comment that is run.
    fn skip(&mut self) -> Option<Piece> {
        let is_mysql = self.dialect.engine.is_mysql();
        loop {
            let start = self.at;
            let rest = &self.bytes[start..];
            match self.peek(0) {
                0 if start >= self.bytes.len() => return None,
                byte if byte.is_ascii_whitespace() || byte == 0x0B => self.at += 1,
                b'#' if is_mysql => self.at = self.line_end(),
                b'-' if self.peek(1) == b'-'
                    && (!is_mysql || start + 2 >= self.bytes.len() || self.peek(2) <= b' ') =>
                {
                    self.at = self.line_end();
                }
                b'/' if is_mysql && (rest.starts_with(b"/*!") || rest.starts_with(b"/*M!")) => {
                    self.at += rest.iter().position(|byte| *byte == b'!').unwrap_or(2) + 1;
                    while self.peek(0).is_ascii_digit() {
                        self.at += 1;
                    }
                    self.is_executed = true;
                    return Some(self.piece(Token::Executed, start));
                }
                b'/' if self.peek(1) == b'*' => self.at = self.comment_end(),
                b'*' if self.is_executed && self.peek(1) == b'/' => {
                    self.at += 2;
                    self.is_executed = false;
                    return Some(self.piece(Token::Executed, start));
                }
                _ => return None,
            }
        }
    }

    fn piece(&self, token: Token, start: usize) -> Piece {
        Piece {
            token,
            start,
            end: self.at,
        }
    }

    /// The end of a text between two equal tags with dollar signs.
    fn dollar(&self) -> Option<usize> {
        let length = self.bytes[self.at + 1..]
            .iter()
            .position(|byte| !(byte.is_ascii_alphanumeric() || *byte == b'_' || *byte >= 0x80))?;
        let end = self.at + 1 + length;
        if self.bytes[end] != b'$' || self.peek(1).is_ascii_digit() {
            return None;
        }
        let tag = &self.bytes[self.at..=end];
        let rest = &self.bytes[end + 1..];
        let found = rest.windows(tag.len()).position(|window| window == tag);
        Some(found.map_or(self.bytes.len(), |found| end + 1 + found + tag.len()))
    }

    fn number(&mut self) {
        while self.at < self.bytes.len() {
            let byte = self.peek(0);
            let is_sign = matches!(byte, b'+' | b'-')
                && self.bytes[self.at - 1].eq_ignore_ascii_case(&b'e')
                && self.peek(1).is_ascii_digit();
            if !(is_word(byte) || byte == b'.' || is_sign) {
                break;
            }
            self.at += 1;
        }
    }

    pub(crate) fn next_piece(&mut self) -> Option<Piece> {
        if let Some(mark) = self.skip() {
            return Some(mark);
        }
        let start = self.at;
        if start >= self.bytes.len() {
            return None;
        }
        let engine = self.dialect.engine;
        let escapes = !self.dialect.plain_backslash;
        let token = match self.peek(0) {
            b'\'' => {
                self.at = self.quoted(start, b'\'', escapes);
                Token::Text
            }
            b'"' => {
                self.at = self.quoted(start, b'"', escapes);
                if engine.is_mysql() {
                    Token::Text
                } else {
                    Token::Name
                }
            }
            b'`' if engine != Engine::Postgres => {
                self.at = self.quoted(start, b'`', false);
                Token::Name
            }
            b'[' if engine == Engine::Sqlite => {
                self.at = self.quoted(start, b']', false);
                Token::Name
            }
            b'$' if engine == Engine::Postgres
                && let Some(end) = self.dollar() =>
            {
                self.at = end;
                Token::Text
            }
            b'e' | b'E' if engine == Engine::Postgres && self.peek(1) == b'\'' => {
                self.at = self.quoted(start + 1, b'\'', true);
                Token::Text
            }
            b'x' | b'X' | b'b' | b'B' | b'n' | b'N' if self.peek(1) == b'\'' => {
                self.at = self.quoted(start + 1, b'\'', escapes);
                Token::Text
            }
            b'0'..=b'9' => {
                self.number();
                Token::Number
            }
            b'.' if self.peek(1).is_ascii_digit() => {
                self.number();
                Token::Number
            }
            byte if is_word(byte) || (byte == b'@' && engine.is_mysql()) => {
                while is_word(self.peek(0)) && self.at < self.bytes.len() || self.peek(0) == b'@' {
                    self.at += 1;
                }
                Token::Word
            }
            _ => {
                self.at += 1;
                Token::Symbol
            }
        };
        Some(self.piece(token, start))
    }
}

pub fn tokens(dialect: Dialect, text: &str) -> Vec<Piece> {
    let mut lexer = Lexer::new(dialect, text.as_bytes());
    std::iter::from_fn(|| lexer.next_piece()).collect()
}
