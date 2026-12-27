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
    let order = (one.1, one.2).cmp(&(other.1, other.2));
    if one.0 { order.reverse() } else { order }
}

/// The letters without accents and in one size.
fn plain(text: &str) -> impl Iterator<Item = char> {
    text.nfd()
        .filter(|letter| !is_combining_mark(*letter))
        .flat_map(char::to_lowercase)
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
    folded(left.trim_end_matches(' '), right.trim_end_matches(' '))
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
    fn letters_of_both_sizes_are_equal() {
        assert_eq!(
            folded("Stra\u{df}e \u{c9}", "stra\u{df}e \u{e9}"),
            Ordering::Equal
        );
        assert_eq!(folded("a", "B"), Ordering::Less);
        assert_eq!(folded("caf\u{e9}", "CAFE"), Ordering::Equal);
        assert_eq!(folded("a ", "a"), Ordering::Greater);
        assert_eq!(padded("a ", "A"), Ordering::Equal);
    }

    proptest! {
        #[test]
        fn whole_numbers_are_in_order(one: i64, other: i64) {
            prop_assert_eq!(decimal(&one.to_string(), &other.to_string()), one.cmp(&other));
        }

        /// An index is lost when an order is not one.
        #[test]
        fn every_order_is_one(texts in prop::collection::vec("[-+0-9.eE:aN \u{e9}]{0,6}", 3)) {
            for order in [decimal, time, folded, padded] {
                let [a, b, c] = &texts[..] else { unreachable!() };
                prop_assert_eq!(order(a, b), order(b, a).reverse());
                if order(a, b).is_le() && order(b, c).is_le() {
                    prop_assert!(order(a, c).is_le(), "{a:?} {b:?} {c:?}");
                }
            }
        }
    }
}
