//! How the copy orders and compares what it holds as text, so that no digit has to be given up for it.

use std::cmp::Ordering;
use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::is_combining_mark;

/// A number, taken apart: its sign, where its first digit stands, and its digits without zeros around them.
struct Number<'a> {
    is_negative: bool,
    size: i64,
    whole: &'a [u8],
    fraction: &'a [u8],
}

impl Number<'_> {
    fn digits(&self) -> impl Iterator<Item = u8> {
        self.whole.iter().chain(self.fraction).copied()
    }
}

fn parse(text: &str) -> Option<Number<'_>> {
    let (is_negative, unsigned) = match text.as_bytes().first()? {
        b'-' => (true, &text[1..]),
        b'+' => (false, &text[1..]),
        _ => (false, text),
    };
    let (mantissa, exponent) = match unsigned.split_once(['e', 'E']) {
        Some((mantissa, exponent)) => (mantissa, exponent.parse::<i32>().ok()?),
        None => (unsigned, 0),
    };
    let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let is_digits = |part: &str| part.bytes().all(|byte| byte.is_ascii_digit());
    if mantissa.len() < 1 + usize::from(mantissa.contains('.'))
        || !is_digits(whole)
        || !is_digits(fraction)
    {
        return None;
    }
    let whole = whole.trim_start_matches('0').as_bytes();
    let mut fraction = fraction.trim_end_matches('0').as_bytes();
    let length = |part: &[u8]| i64::try_from(part.len()).unwrap_or(i64::MAX);
    let mut size = length(whole) + i64::from(exponent);
    let mut whole = whole;
    if whole.is_empty() {
        let zeros = fraction.iter().take_while(|digit| **digit == b'0').count();
        size -= length(&fraction[..zeros]);
        fraction = &fraction[zeros..];
    } else if fraction.is_empty() {
        whole = whole.trim_ascii_end();
        while let [rest @ .., b'0'] = whole {
            whole = rest;
        }
    }
    if whole.is_empty() && fraction.is_empty() {
        return Some(Number {
            is_negative: false,
            size: i64::MIN,
            whole,
            fraction,
        });
    }
    Some(Number {
        is_negative,
        size,
        whole,
        fraction,
    })
}

/// Infinity on both ends, and what is no number after all numbers, as `PostgreSQL` does it.
fn rank(text: &str) -> u8 {
    match text.to_ascii_lowercase().as_str() {
        "-infinity" | "-inf" => 0,
        "infinity" | "inf" => 2,
        "nan" => 3,
        _ if parse(text).is_some() => 1,
        _ => 4,
    }
}

/// Numbers of any length by their value.
pub(super) fn decimal(left: &str, right: &str) -> Ordering {
    let (Some(one), Some(other)) = (parse(left), parse(right)) else {
        let (one, other) = (rank(left), rank(right));
        return one.cmp(&other).then_with(|| {
            if one == 4 {
                left.cmp(right)
            } else {
                Ordering::Equal
            }
        });
    };
    if one.is_negative != other.is_negative {
        return other.is_negative.cmp(&one.is_negative);
    }
    let order = one
        .size
        .cmp(&other.size)
        .then_with(|| one.digits().cmp(other.digits()));
    if one.is_negative {
        order.reverse()
    } else {
        order
    }
}

/// Numbers that a server rounds to what it can hold, so that two texts can be the same number.
fn rounded<T: std::str::FromStr + PartialOrd>(left: &str, right: &str) -> Ordering {
    let read = |text: &str| parse(text).and_then(|_| text.parse::<T>().ok());
    match (read(left), read(right)) {
        (Some(one), Some(other)) => one.partial_cmp(&other).unwrap_or(Ordering::Equal),
        _ => decimal(left, right),
    }
}

pub(super) fn single(left: &str, right: &str) -> Ordering {
    rounded::<f32>(left, right)
}

pub(super) fn double(left: &str, right: &str) -> Ordering {
    rounded::<f64>(left, right)
}

/// A date with or without a time and a zone, as seconds. Zeros in place of a month or a day come first.
fn moment_of(text: &str) -> Option<(i64, u32, bool, bool)> {
    let (text, is_before) = text
        .strip_suffix(" BC")
        .map_or((text, false), |text| (text, true));
    let (date, clock) = text.split_once([' ', 'T']).unwrap_or((text, ""));
    let mut parts = date.splitn(3, ['-', '/']);
    let mut next = || parts.next()?.parse::<u32>().ok().map(i64::from);
    let (year, month, day) = (next()?, next()?, next()?);
    let year = if is_before { 1 - year } else { year };
    // The days since the first of March of the year 0, where a leap day is at the end of a year.
    let (from_march, years) = match month.max(1) {
        month @ 3.. => (month - 3, year),
        month => (month + 9, year - 1),
    };
    let days = years * 365 + years.div_euclid(4) - years.div_euclid(100)
        + years.div_euclid(400)
        + (from_march * 153 + 2) / 5
        + day.max(1);
    let sign = clock.find(['+', '-']);
    let (clock, zone) = clock.split_at(sign.unwrap_or(clock.len()));
    let (clock, fraction) = clock.split_once('.').unwrap_or((clock, ""));
    let seconds = |text: &str| -> Option<i64> {
        let mut parts = text
            .split(':')
            .map(|part| part.parse::<u32>().map(i64::from));
        let hours = parts.next()?.ok()?;
        let minutes = parts.next().unwrap_or(Ok(0)).ok()?;
        Some(hours * 3600 + minutes * 60 + parts.next().unwrap_or(Ok(0)).ok()?)
    };
    let time = if clock.is_empty() { 0 } else { seconds(clock)? };
    let away = match zone.split_at_checked(1) {
        Some(("-", zone)) => -seconds(zone)?,
        Some((_, zone)) => seconds(zone)?,
        None => 0,
    };
    let fraction = if fraction.is_empty() {
        0
    } else {
        format!("{fraction:0<9}").get(..9)?.parse().ok()?
    };
    Some((days * 86_400 + time - away, fraction, month > 0, day > 0))
}

/// Dates and moments, with their zones, and with infinity on both ends.
pub(super) fn moment(left: &str, right: &str) -> Ordering {
    let rank = |text: &str| match text {
        "-infinity" => 0,
        "infinity" => 2,
        text if moment_of(text).is_some() => 1,
        _ => 3,
    };
    match (moment_of(left), moment_of(right)) {
        (Some(one), Some(other)) => one.cmp(&other),
        _ => (rank(left), left).cmp(&(rank(right), right)),
    }
}

/// Times of `MySQL`, which go below zero and beyond a day.
pub(super) fn time(left: &str, right: &str) -> Ordering {
    fn parts(text: &str) -> Option<(bool, u32, &str)> {
        let (is_negative, unsigned) = text
            .strip_prefix('-')
            .map_or((false, text), |rest| (true, rest));
        let (hours, rest) = unsigned.split_once(':')?;
        Some((is_negative, hours.parse().ok()?, rest))
    }
    let (one, other) = match (parts(left), parts(right)) {
        (Some(one), Some(other)) => (one, other),
        (one, other) => {
            let order = one.is_none().cmp(&other.is_none());
            return order.then_with(|| left.cmp(right));
        }
    };
    if one.0 != other.0 {
        return other.0.cmp(&one.0);
    }
    // Without its zeros at the end a fraction is the same.
    let bare = |rest: &str| match rest.split_once('.') {
        Some((rest, fraction)) => (rest.to_owned(), fraction.trim_end_matches('0').to_owned()),
        None => (rest.to_owned(), String::new()),
    };
    let order = (one.1, bare(one.2)).cmp(&(other.1, bare(other.2)));
    if one.0 { order.reverse() } else { order }
}

/// The letters without accents and in one size.
fn plain(text: &str) -> impl Iterator<Item = char> {
    text.nfd()
        .filter(|letter| !is_combining_mark(*letter))
        .flat_map(char::to_lowercase)
}

/// Whether a text holds another: anywhere, at its start or at its end. `same` is how much of a letter does not count.
pub(super) fn has(text: &str, part: &str, place: u8, same: u8) -> bool {
    let shape = |text: &str| match same {
        0 => text.to_owned(),
        1 => text.to_lowercase(),
        _ => plain(text).collect(),
    };
    let (text, part) = (shape(text), shape(part));
    match place {
        1 => text.starts_with(&part),
        2 => text.ends_with(&part),
        _ => text.contains(&part),
    }
}

/// Text where large and small letters are the same, with accents and without.
pub(super) fn folded(left: &str, right: &str) -> Ordering {
    if left.is_ascii() && right.is_ascii() {
        let small = |byte: u8| byte.to_ascii_lowercase();
        return left.bytes().map(small).cmp(right.bytes().map(small));
    }
    plain(left).cmp(plain(right))
}

/// The same, and spaces at the end do not count. Most orders of `MySQL` are like that.
pub(super) fn padded(left: &str, right: &str) -> Ordering {
    // Signs such as brackets stand between the letters of both sizes, and these orders count in large ones.
    let large = |text: &str| -> Vec<char> {
        let bare = text.trim_end_matches(' ');
        if bare.is_ascii() {
            return bare
                .chars()
                .map(|letter| letter.to_ascii_uppercase())
                .collect();
        }
        plain(bare).flat_map(char::to_uppercase).collect()
    };
    large(left).cmp(&large(right))
}

/// Letters before their size, their accents and the signs between them, the way most servers of `PostgreSQL` are set up.
/// Only the same text is equal.
pub(super) fn letters(left: &str, right: &str) -> Ordering {
    let words = |text: &str| {
        plain(text)
            .filter(|letter| letter.is_alphanumeric())
            .collect::<String>()
    };
    words(left)
        .cmp(&words(right))
        .then_with(|| folded(left, right))
        .then_with(|| right.cmp(left))
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn numbers_go_by_their_value() {
        let ordered = [
            "-Infinity",
            "-1e300",
            "-18446744073709551616",
            "-10",
            "-9.5",
            "-0.001",
            "0",
            "1e-5",
            "0.0001",
            "0.1",
            "0.10000000000000000000000001",
            "2",
            "10",
            "10.5",
            "100",
            "9007199254740993",
            "9007199254740994",
            "18446744073709551615",
            "1.5e20",
            "1e300",
            "Infinity",
            "NaN",
            "abc",
        ];
        for (place, one) in ordered.iter().enumerate() {
            for (other_place, other) in ordered.iter().enumerate() {
                assert_eq!(
                    decimal(one, other),
                    place.cmp(&other_place),
                    "{one} {other}"
                );
            }
        }
        for (one, other) in [
            ("1.50", "1.5"),
            ("-0", "0.000"),
            ("100", "1e2"),
            ("0.05", "5E-2"),
            ("007", "7"),
            ("1200", "1.2e3"),
        ] {
            assert_eq!(decimal(one, other), Ordering::Equal, "{one} {other}");
        }
    }

    #[test]
    fn times_go_below_zero_and_beyond_a_day() {
        let ordered = [
            "-838:59:59",
            "-10:00:00",
            "-01:00:00",
            "00:00:00",
            "09:00:00",
            "23:59:59.5",
            "100:00:00",
        ];
        assert!(ordered.is_sorted_by(|one, other| time(one, other) == Ordering::Less));
    }

    #[test]
    fn moments_go_by_the_clock() {
        let ordered = [
            "-infinity",
            "0044-03-15 12:00:00+00 BC",
            "0000-00-00",
            "0000-00-00 00:00:01",
            "0001-01-01",
            "2023-00-00",
            "2023-01-01",
            "2024-02-28 23:59:59",
            "2024-02-29",
            "2024-03-01 00:00:00.1",
            "2024-03-01 00:00:00.12",
            "2024-10-27 02:30:00+02",
            "2024-10-27 02:10:00+01",
            "9999-12-31",
            "10000-01-01",
            "infinity",
            "soon",
        ];
        assert!(ordered.is_sorted_by(|one, other| moment(one, other) == Ordering::Less));
        for (one, other) in [
            ("2024-01-01", "2024-01-01 00:00:00.000"),
            ("2024-01-01 10:00:00+02:30", "2024-01-01 07:30:00+00"),
            ("2024-01-01T10:00:00", "2024-01-01 10:00"),
            ("2024/1/1", "2024-01-01"),
        ] {
            assert_eq!(moment(one, other), Ordering::Equal, "{one} {other}");
        }
        assert_eq!(time("10:00:00.500", "10:00:00.5"), Ordering::Equal);
    }

    #[test]
    fn rounded_numbers_are_equal() {
        assert_eq!(single("64.559998", "64.56"), Ordering::Equal);
        assert_eq!(double("64.559998", "64.56"), Ordering::Less);
        assert_eq!(double("0.1", "0.1000000000000000055"), Ordering::Equal);
        assert_eq!(single("NaN", "1"), Ordering::Greater);
    }

    #[test]
    fn finds_a_part_as_the_server_does() {
        for (text, part, place, same, wanted) in [
            ("C\u{f4}te", "C\u{d4}T", 1, 1, true),
            ("C\u{f4}te", "cot", 1, 1, false),
            ("C\u{f4}te", "cot", 1, 2, true),
            ("abc", "B", 0, 0, false),
            ("abc", "bc", 2, 0, true),
            ("abc", "ab", 2, 0, false),
            ("a%c", "%", 0, 1, true),
        ] {
            assert_eq!(has(text, part, place, same), wanted, "{text} {part}");
        }
    }

    #[test]
    fn letters_come_before_signs() {
        let ordered = [
            "12 - 100 g",
            "12 - 200 g",
            "a",
            "A",
            "a-b",
            "\u{c5}kergatan",
            "Berlin",
            "C",
        ];
        assert!(
            ordered.is_sorted_by(|one, other| letters(one, other) != Ordering::Greater),
            "{:?}",
            {
                let mut sorted = ordered;
                sorted.sort_by(|one, other| letters(one, other));
                sorted
            }
        );
        assert_ne!(letters("a", "A"), Ordering::Equal);
    }

    #[test]
    fn letters_of_both_sizes_are_equal() {
        assert_eq!(
            folded("Stra\u{df}e \u{c9}", "stra\u{df}e \u{e9}"),
            Ordering::Equal
        );
        assert_eq!(folded("a", "B"), Ordering::Less);
        assert_eq!(folded("x\u{e9}", "XE"), Ordering::Equal);
        assert_eq!(folded("a ", "a"), Ordering::Greater);
        assert_eq!(padded("a ", "A"), Ordering::Equal);
        assert_eq!(padded("[a", "z"), Ordering::Greater);
        assert_eq!(folded("[a", "z"), Ordering::Less);
    }

    proptest! {
        #[test]
        fn whole_numbers_are_in_order(one: i64, other: i64) {
            prop_assert_eq!(decimal(&one.to_string(), &other.to_string()), one.cmp(&other));
        }

        /// An index is lost when an order is not one.
        #[test]
        fn every_order_is_one(texts in prop::collection::vec("([-+0-9.eE:aN \u{e9}]{0,6}|[12]-0[12]-0[12] 0[12]([.][01]{1,2})?([+-][01])?)", 3)) {
            for order in [decimal, single, double, moment, time, folded, padded, letters] {
                let [a, b, c] = &texts[..] else { unreachable!() };
                prop_assert_eq!(order(a, b), order(b, a).reverse());
                if order(a, b).is_le() && order(b, c).is_le() {
                    prop_assert!(order(a, c).is_le(), "{a:?} {b:?} {c:?}");
                }
            }
        }
    }
}
