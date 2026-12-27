//! The protocols of the servers, on top of one kind of connection.

pub(crate) mod auth;
mod flow;
pub mod mysql;
pub mod postgres;
mod scram;
pub mod target;
pub mod tls;

/// Text from a server for a message or a comment, without what could change how the rest is read.
pub(crate) fn printable(text: &str) -> String {
    const LONGEST: usize = 80;
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(LONGEST)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::printable;

    #[test]
    fn a_name_cannot_begin_a_line_of_its_own() {
        assert_eq!(printable("a\nDROP TABLE b;\r\u{85}c"), "a DROP TABLE b;  c");
    }
}
