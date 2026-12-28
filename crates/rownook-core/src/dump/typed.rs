//! Checks what somebody types as the server would that the dump came from. A file that no server takes back is no use.

use super::copy::dialect;
use super::define::Default;
use super::load::{default_text, now, value_of};
use super::value::{Stored, to_latin};
use crate::catalog::TableColumn;
use crate::edit::Input;
use crate::session::{Engine, Problem, Result};
use crate::sql::quote::{is_number, is_special};
use crate::value::{Kind, unhex};

/// The smallest and largest number of a type.
fn range(type_name: &str) -> Option<(i128, i128)> {
    let lower = type_name.to_lowercase();
    let word: String = lower
        .chars()
        .take_while(char::is_ascii_alphanumeric)
        .collect();
    let bits = match word.as_str() {
        "tinyint" | "bool" | "boolean" => 8,
        "smallint" | "int2" | "smallserial" => 16,
        "mediumint" => 24,
        "int" | "integer" | "int4" | "serial" => 32,
        "bigint" | "int8" | "bigserial" => 64,
        _ => return None,
    };
    let half = 1i128 << (bits - 1);
    Some(
        if lower.contains("unsigned") || lower.contains("zerofill") {
            (0, 2 * half - 1)
        } else {
            (-half, half - 1)
        },
    )
}

/// How many digits fit in front of the point and behind it.
fn digits(type_name: &str) -> Option<(usize, usize)> {
    let (_, inside) = type_name.split_once('(')?;
    let mut parts = inside.split(')').next()?.split(',').map(str::trim);
    let all: usize = parts.next()?.parse().ok()?;
    let behind: usize = parts.next().map_or(Ok(0), str::parse).ok()?;
    Some((all.checked_sub(behind)?, behind))
}

fn number(engine: Engine, column: &TableColumn, text: &str) -> Result<(), &'static str> {
    if engine == Engine::Postgres && is_special(text) && column.kind != Kind::Integer {
        return Ok(());
    }
    if !is_number(text) {
        return Err("not a number");
    }
    match column.kind {
        Kind::Integer => {
            let whole: i128 = text.parse().map_err(|_| "not a whole number")?;
            match range(&column.type_name) {
                Some((least, most)) if !(least..=most).contains(&whole) => {
                    Err("the number does not fit")
                }
                _ => Ok(()),
            }
        }
        Kind::Decimal if !text.contains(['e', 'E']) => {
            let limit = match digits(&column.type_name) {
                Some(limit) => limit,
                // Without a word about it, MySQL keeps ten digits and nothing behind the point.
                None if engine.is_mysql() => (10, 0),
                None => return Ok(()),
            };
            let bare = text.trim_start_matches(['-', '+']);
            let (whole, fraction) = bare.split_once('.').unwrap_or((bare, ""));
            if fraction.trim_end_matches('0').len() > limit.1 {
                Err("too many digits behind the point")
            } else if whole.trim_start_matches('0').len() > limit.0 {
                Err("the number does not fit")
            } else {
                Ok(())
            }
        }
        Kind::Decimal => Err("write it without an exponent"),
        _ => Ok(()),
    }
}

/// `2024-02-31` is none.
fn is_date(text: &str, engine: Engine) -> bool {
    let mut parts = text.splitn(3, '-');
    let mut part = |length: usize| {
        let part = parts.next().filter(|part| part.len() == length)?;
        part.bytes()
            .all(|byte| byte.is_ascii_digit())
            .then(|| part.parse::<u32>().ok())?
    };
    let (Some(year), Some(month), Some(day)) = (part(4), part(2), part(2)) else {
        return false;
    };
    if engine.is_mysql() && (month == 0 || day == 0) {
        return month <= 12 && day <= 31;
    }
    let is_leap = year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400));
    let most = match month {
        2 if is_leap => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        1..=12 => 31,
        _ => return false,
    };
    (1..=most).contains(&day)
}

fn is_time(text: &str, most_hours: u32) -> bool {
    let (clock, fraction) = text.split_once('.').unwrap_or((text, "0"));
    let parts: Vec<Option<u32>> = clock
        .split(':')
        .map(|part| {
            let is_plain =
                (2..=3).contains(&part.len()) && part.bytes().all(|byte| byte.is_ascii_digit());
            is_plain.then(|| part.parse().ok())?
        })
        .collect();
    let is_fraction = !fraction.is_empty()
        && fraction.len() <= 6
        && fraction.bytes().all(|byte| byte.is_ascii_digit());
    match parts[..] {
        [Some(hours), Some(minutes)] => hours <= most_hours && minutes < 60 && fraction == "0",
        [Some(hours), Some(minutes), Some(seconds)] => {
            hours <= most_hours && minutes < 60 && seconds < 60 && is_fraction
        }
        _ => false,
    }
}

/// Goes over the zone at the end of a moment of `PostgreSQL`, such as `+02` or `-03:30`.
fn without_zone(text: &str) -> &str {
    let clock = text.find(':').unwrap_or(text.len());
    text[clock..]
        .find(['+', '-', 'Z'])
        .map_or(text, |at| text[..clock + at].trim_end())
}

/// Whether the character set of a column has every letter of a text. The name of an order starts with that of its set.
fn has_letters(column: &TableColumn, text: &str) -> bool {
    let order = column.collation.as_deref().unwrap_or_default();
    match order.split('_').next().unwrap_or_default() {
        "utf8" | "utf8mb3" | "ucs2" => text.chars().all(|letter| u32::from(letter) <= 0xFFFF),
        "latin1" => to_latin(text).is_some(),
        "ascii" => text.is_ascii(),
        _ => true,
    }
}

fn fits(engine: Engine, column: &TableColumn, text: &str) -> Result<(), String> {
    let is_mysql = engine.is_mysql();
    let is_moment = matches!(column.kind, Kind::Date | Kind::DateTime | Kind::Timestamp);
    if engine == Engine::Postgres && is_moment && (is_special(text) || text.ends_with(" BC")) {
        return Ok(());
    }
    if is_mysql && matches!(column.kind, Kind::Text | Kind::Choice) && !has_letters(column, text) {
        return Err("its character set does not have every letter of this".to_owned());
    }
    let bad = |is_good: bool, what: &str| {
        if is_good {
            Ok(())
        } else {
            Err(what.to_owned())
        }
    };
    match column.kind {
        kind if kind.is_number() => number(engine, column, text).map_err(str::to_owned),
        Kind::Bit => bad(
            !text.is_empty()
                && text.len() <= column.width().max(1)
                && text.bytes().all(|byte| matches!(byte, b'0' | b'1')),
            "only 0 and 1, as many as fit",
        ),
        Kind::Boolean => bad(matches!(text, "true" | "false"), "true or false"),
        Kind::Text | Kind::Binary => match column.length {
            Some(length) => {
                let count = if column.kind == Kind::Text && !column.type_name.starts_with("tiny") {
                    text.chars().count()
                } else {
                    text.len()
                };
                bad(count as u64 <= length, &format!("longer than {length}"))
            }
            None => Ok(()),
        },
        Kind::Json => serde_json::from_str::<serde::de::IgnoredAny>(text)
            .map(drop)
            .map_err(|error| format!("not JSON: {error}")),
        Kind::Choice if !column.choices.is_empty() => {
            let is_set = column.type_name.to_lowercase().starts_with("set");
            let has = |one: &str| column.choices.iter().any(|choice| choice == one);
            let is_known = has(text) || (is_set && (text.is_empty() || text.split(',').all(has)));
            bad(is_known, "not one of the choices")
        }
        Kind::Date => bad(is_date(text, engine), "not a date such as 2024-12-31"),
        Kind::DateTime | Kind::Timestamp => {
            let bare = if engine == Engine::Postgres {
                without_zone(text)
            } else {
                text
            };
            let (date, time) = bare.split_once([' ', 'T']).unwrap_or((bare, "00:00"));
            bad(
                is_date(date, engine) && is_time(time, 23),
                "not a moment such as 2024-12-31 23:59:59",
            )
        }
        Kind::Time => {
            let bare = if is_mysql {
                text.trim_start_matches('-')
            } else {
                without_zone(text)
            };
            bad(
                is_time(bare, if is_mysql { 838 } else { 23 }),
                "not a time such as 23:59:59",
            )
        }
        _ => Ok(()),
    }
}

/// Whether the server would take a value that a query put into the copy.
pub(super) fn check(engine: Engine, column: &TableColumn, value: &Stored) -> Result<(), String> {
    if engine == Engine::Sqlite {
        return Ok(());
    }
    let text = match value {
        Stored::Null if column.nullable => return Ok(()),
        Stored::Null => return Err("cannot be NULL".to_owned()),
        Stored::Bytes(bytes) => {
            let is_long = column
                .length
                .is_some_and(|length| bytes.len() as u64 > length);
            return match column.kind {
                Kind::Binary if is_long => Err("too long".to_owned()),
                Kind::Binary | Kind::Spatial | Kind::Text => Ok(()),
                _ => Err("holds bytes".to_owned()),
            };
        }
        Stored::Integer(number) if column.kind == Kind::Boolean => {
            return if matches!(number, 0 | 1) {
                Ok(())
            } else {
                Err("true or false".to_owned())
            };
        }
        Stored::Integer(number) => number.to_string(),
        Stored::Real(number) => crate::sqlite::real(*number),
        Stored::Text(text) | Stored::Expression(text) => String::from_utf8_lossy(text).into_owned(),
    };
    fits(engine, column, &text)
}

/// The value of a cell for the copy.
pub(crate) fn literal(engine: Engine, column: &TableColumn, input: &Input) -> Result<String> {
    let refuse = |what: &str| Err(Problem::refused(format!("{}: {what}", column.name)));
    if column.generated {
        return refuse("the server computes this column");
    }
    let quoted = |text: &str| dialect().text(text);
    match input {
        Input::Null if column.nullable => Ok("NULL".to_owned()),
        Input::Null => refuse("cannot be NULL"),
        Input::Default => match default_text(engine, column) {
            _ if column.counts => refuse("leave it empty in a new row to count on"),
            Default::Now => Ok(now(engine, column).to_owned()),
            Default::Value(text) => match value_of(engine, column, &text) {
                Stored::Expression(_) => {
                    refuse("only a server can work out what goes there by itself")
                }
                value => value.sql(),
            },
            Default::Missing if column.nullable => Ok("NULL".to_owned()),
            Default::Missing => refuse("has no default"),
            Default::Expression(_) | Default::Count => {
                refuse("only a server can work out what goes there by itself")
            }
        },
        Input::Hex(digits) => match unhex(digits) {
            Some(bytes) if !matches!(column.kind, Kind::Binary | Kind::Spatial | Kind::Other) => {
                let text = String::from_utf8(bytes)
                    .map_err(|_| Problem::refused(format!("{}: not UTF-8", column.name)))?;
                literal(engine, column, &Input::Text(text))
            }
            Some(bytes) => {
                if column
                    .length
                    .is_some_and(|length| bytes.len() as u64 > length)
                {
                    return refuse("too long");
                }
                Ok(dialect().bytes(&bytes))
            }
            None => refuse("not hexadecimal"),
        },
        Input::Text(text) => {
            let is_free = matches!(
                column.kind,
                Kind::Text | Kind::Binary | Kind::Choice | Kind::Other | Kind::Json
            );
            let text = if is_free { text.as_str() } else { text.trim() };
            if let Err(what) = fits(engine, column, text) {
                return refuse(&what);
            }
            match column.kind {
                Kind::Spatial => refuse("a shape can only be changed with a query"),
                Kind::Binary => Ok(dialect().bytes(text.as_bytes())),
                Kind::Boolean => Ok(text.to_owned()),
                Kind::Bit => quoted(&format!("{text:0>width$}", width = column.width())),
                Kind::Integer => quoted(text.trim_start_matches('+')),
                _ => quoted(text),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::tests::column;

    #[test]
    fn takes_only_what_the_server_would_take() {
        let my = Engine::MySql;
        let pg = Engine::Postgres;
        for (engine, kind, type_name, text, is_good) in [
            (my, Kind::Integer, "tinyint", "127", true),
            (my, Kind::Integer, "tinyint", "128", false),
            (my, Kind::Integer, "tinyint unsigned", "255", true),
            (
                my,
                Kind::Integer,
                "bigint unsigned",
                "18446744073709551615",
                true,
            ),
            (my, Kind::Integer, "bigint", "9223372036854775808", false),
            (my, Kind::Integer, "int", "1.5", false),
            (my, Kind::Integer, "int", "1 OR 1", false),
            (my, Kind::Decimal, "decimal(5,2)", "123.45", true),
            (my, Kind::Decimal, "decimal(5,2)", "123.450", true),
            (my, Kind::Decimal, "decimal(5,2)", "1.234", false),
            (my, Kind::Decimal, "decimal(5,2)", "1234", false),
            (my, Kind::Decimal, "decimal", "1.5", false),
            (pg, Kind::Decimal, "numeric", "1.5", true),
            (pg, Kind::Decimal, "numeric", "NaN", true),
            (my, Kind::Double, "double", "NaN", false),
            (my, Kind::Date, "date", "0000-00-00", true),
            (my, Kind::Date, "date", "2024-02-29", true),
            (my, Kind::Date, "date", "2023-02-29", false),
            (pg, Kind::Date, "date", "0000-00-00", false),
            (
                my,
                Kind::DateTime,
                "datetime",
                "2024-01-01 10:00:00.5",
                true,
            ),
            (my, Kind::DateTime, "datetime", "2024-01-01 24:00:00", false),
            (my, Kind::DateTime, "datetime", "tomorrow", false),
            (
                pg,
                Kind::Timestamp,
                "timestamptz",
                "2024-01-01 10:00:00+02:30",
                true,
            ),
            (my, Kind::Time, "time", "-838:59:59", true),
            (pg, Kind::Time, "time", "24:30:00", false),
            (pg, Kind::Boolean, "boolean", "true", true),
            (pg, Kind::Boolean, "boolean", "yes", false),
            (my, Kind::Json, "json", "{\"a\": 1}", true),
            (my, Kind::Json, "json", "{a: 1}", false),
        ] {
            let one = TableColumn {
                type_name: type_name.to_owned(),
                ..column("c", kind)
            };
            let found = literal(engine, &one, &Input::Text(text.to_owned()));
            assert_eq!(found.is_ok(), is_good, "{type_name} {text}: {found:?}");
        }
    }

    #[test]
    fn a_column_takes_only_letters_that_it_has() {
        for (order, text, is_good) in [
            (Some("utf8mb3"), "\u{e9}\u{20ac}", true),
            (Some("utf8_general_ci"), "\u{1f511}", false),
            (Some("utf8mb4_bin"), "\u{1f511}", true),
            (Some("latin1_swedish_ci"), "\u{e9}\u{20ac}", true),
            (Some("latin1"), "\u{142}", false),
            (Some("ascii"), "\u{e9}", false),
            (None, "\u{1f511}", true),
        ] {
            let one = TableColumn {
                collation: order.map(str::to_owned),
                ..column("c", Kind::Text)
            };
            let found = literal(Engine::MySql, &one, &Input::Text(text.to_owned()));
            assert_eq!(found.is_ok(), is_good, "{order:?} {text}");
        }
    }

    #[test]
    fn choices_and_lengths_count() {
        let of = |column: &TableColumn, text: &str| {
            literal(Engine::MySql, column, &Input::Text(text.to_owned())).is_ok()
        };
        let mut one = column("c", Kind::Choice);
        one.choices = vec!["a".to_owned(), "b,c".to_owned()];
        one.type_name = "enum('a','b,c')".to_owned();
        assert!(of(&one, "b,c") && !of(&one, "c") && !of(&one, "a,a"));
        one.type_name = "set('a','b')".to_owned();
        one.choices = vec!["a".to_owned(), "b".to_owned()];
        assert!(of(&one, "a,b") && of(&one, "") && !of(&one, "a,c"));
        let mut text = column("c", Kind::Text);
        text.length = Some(2);
        assert!(of(&text, "\u{e9}\u{e9}") && !of(&text, "abc"));
        assert!(literal(Engine::MySql, &text, &Input::Null).is_err());
        text.default = Some("uuid()".to_owned());
        assert!(literal(Engine::MySql, &text, &Input::Default).is_err());
        text.default = Some("'x'".to_owned());
        assert_eq!(
            literal(Engine::MySql, &text, &Input::Default).as_deref(),
            Ok("'x'")
        );
    }
}
