//! The awk scalar value and its number/string conversions.
//!
//! Strings are bytes, not `String`: records come from arbitrary files, and a
//! field must print back exactly as it was read.

use super::printf::{fmt_general, sprintf};
use crate::core::push_decimal;
use std::rc::Rc;

pub type Bytes = Rc<[u8]>;

#[derive(Clone, Debug)]
pub enum Value {
    /// Never assigned: both `""` and `0`.
    Uninit,
    Num(f64),
    /// A string made by the program. Always compares as a string.
    Str(Bytes),
    /// Text that came from input (fields, `split` parts, `-v`). Compares as a
    /// number when it looks like one; POSIX calls this a numeric string.
    Input(Bytes),
}

impl Value {
    pub fn str(bytes: &[u8]) -> Self {
        Self::Str(Rc::from(bytes))
    }

    pub fn bool(b: bool) -> Self {
        Self::Num(f64::from(u8::from(b)))
    }

    pub fn num(&self) -> f64 {
        match self {
            Self::Uninit => 0.0,
            Self::Num(n) => *n,
            Self::Str(s) | Self::Input(s) => parse_prefix(s),
        }
    }

    /// Append the string form, converting numbers with `format`.
    pub fn append(&self, format: &[u8], out: &mut Vec<u8>) {
        match self {
            Self::Uninit => {}
            Self::Num(n) => append_num(*n, format, out),
            Self::Str(s) | Self::Input(s) => out.extend_from_slice(s),
        }
    }

    pub fn to_bytes(&self, format: &[u8]) -> Bytes {
        match self {
            Self::Str(s) | Self::Input(s) => Rc::clone(s),
            _ => {
                let mut out = Vec::new();
                self.append(format, &mut out);
                Rc::from(out)
            }
        }
    }

    pub fn truthy(&self) -> bool {
        match self {
            Self::Uninit => false,
            Self::Num(n) => *n != 0.0,
            Self::Str(s) => !s.is_empty(),
            Self::Input(s) => input_truthy(s),
        }
    }

    /// The value as a number if it should compare as one.
    pub fn as_number(&self) -> Option<f64> {
        match self {
            Self::Uninit => Some(0.0),
            Self::Num(n) => Some(*n),
            Self::Str(_) => None,
            Self::Input(s) => parse_whole(s),
        }
    }
}

pub fn input_truthy(text: &[u8]) -> bool {
    parse_whole(text).map_or(!text.is_empty(), |n| n != 0.0)
}

/// Integers print as integers, however large, as POSIX requires; anything else goes through `CONVFMT`/`OFMT`.
pub fn append_num(n: f64, format: &[u8], out: &mut Vec<u8>) {
    // 2^63: beyond this the cast below would saturate.
    if n.trunc() == n && n.abs() < 9_223_372_036_854_775_808.0 {
        append_int(n as i64, out);
    } else if n.trunc() == n && n.is_finite() {
        out.extend_from_slice(format!("{n:.0}").as_bytes());
    } else if format == b"%.6g" || !n.is_finite() {
        fmt_general(n, 6, out);
    } else if sprintf(format, &[Value::Num(n)], b"%.6g", out).is_err() {
        // CONVFMT holding a non-numeric format has no defined result.
        fmt_general(n, 6, out);
    }
}

fn append_int(n: i64, out: &mut Vec<u8>) {
    if n < 0 {
        out.push(b'-');
    }
    push_decimal(n.unsigned_abs(), out);
}

fn is_blank(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c)
}

/// Numeric value of the longest leading decimal number, or 0.
pub fn parse_prefix(text: &[u8]) -> f64 {
    scan_number(text).map_or(0.0, |(n, _)| n)
}

/// `Some(n)` if `text`, ignoring surrounding blanks, is entirely a number.
pub fn parse_whole(text: &[u8]) -> Option<f64> {
    let (n, end) = scan_number(text)?;
    text[end..].iter().all(|&b| is_blank(b)).then_some(n)
}

/// Scan `[blanks][sign]digits[.digits][e[sign]digits]`, returning the value and
/// the offset after it. Deliberately not `f64::from_str`, which also accepts
/// `inf` and `nan`; in data those are ordinary words.
fn scan_number(text: &[u8]) -> Option<(f64, usize)> {
    let start = text.iter().position(|&b| !is_blank(b))?;
    let mut at = start;
    let negative = text[at] == b'-';
    if negative || text[at] == b'+' {
        at += 1;
    }

    let mut mantissa = 0u64;
    let mut digits = 0usize;
    let mut fraction = 0usize;
    let mut seen_dot = false;
    while let Some(&b) = text.get(at) {
        match b {
            b'0'..=b'9' => {
                mantissa = mantissa.wrapping_mul(10).wrapping_add(u64::from(b - b'0'));
                digits += 1;
                fraction += usize::from(seen_dot);
            }
            b'.' if !seen_dot => seen_dot = true,
            _ => break,
        }
        at += 1;
    }
    if digits == 0 {
        return None;
    }

    let mut has_exponent = false;
    if matches!(text.get(at), Some(b'e' | b'E')) {
        let sign = usize::from(matches!(text.get(at + 1), Some(b'+' | b'-')));
        let first = at + 1 + sign;
        let count = text[first.min(text.len())..]
            .iter()
            .take_while(|b| b.is_ascii_digit())
            .count();
        if count > 0 {
            has_exponent = true;
            at = first + count;
        }
    }

    // Up to 15 digits and 10^22 are exact in f64, so one division rounds
    // correctly. Everything else takes the general parser.
    let magnitude = if digits <= 15 && fraction <= 22 && !has_exponent {
        const POWERS: [f64; 16] = [
            1e0, 1e1, 1e2, 1e3, 1e4, 1e5, 1e6, 1e7, 1e8, 1e9, 1e10, 1e11, 1e12, 1e13, 1e14, 1e15,
        ];
        mantissa as f64 / POWERS[fraction]
    } else {
        let unsigned = start + usize::from(matches!(text[start], b'+' | b'-'));
        std::str::from_utf8(&text[unsigned..at])
            .ok()?
            .parse()
            .ok()?
    };
    Some((if negative { -magnitude } else { magnitude }, at))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::Rng;

    #[test]
    fn numeric_strings() {
        for (text, whole, prefix) in [
            ("12", Some(12.0), 12.0),
            (" -1.5e2 ", Some(-150.0), -150.0),
            ("+.5", Some(0.5), 0.5),
            ("5.", Some(5.0), 5.0),
            ("3abc", None, 3.0),
            ("1e", None, 1.0),
            ("1e+", None, 1.0),
            ("0x10", None, 0.0),
            ("nan", None, 0.0),
            ("inf", None, 0.0),
            ("", None, 0.0),
            (".", None, 0.0),
            ("-", None, 0.0),
            ("1 2", None, 1.0),
        ] {
            assert_eq!(parse_whole(text.as_bytes()), whole, "{text:?}");
            assert_eq!(parse_prefix(text.as_bytes()), prefix, "{text:?}");
        }
    }

    #[test]
    fn number_scanner_agrees_with_std() {
        let mut rng = Rng::new(4);
        for _ in 0..50_000 {
            let mut text = String::new();
            text.push_str(rng.pick(&["", "-", "+"]));
            for _ in 0..1 + rng.below(20) {
                text.push((b'0' + rng.below(10) as u8) as char);
            }
            if rng.below(2) == 0 {
                text.push('.');
                for _ in 0..rng.below(20) {
                    text.push((b'0' + rng.below(10) as u8) as char);
                }
            }
            if rng.below(3) == 0 {
                text.push_str(&format!("e{}", rng.below(600) as i32 - 300));
            }
            let expected: f64 = text.parse().unwrap();
            assert_eq!(parse_whole(text.as_bytes()), Some(expected), "{text}");
        }
    }

    #[test]
    fn integers_print_without_a_format() {
        let show = |n| {
            let mut out = Vec::new();
            append_num(n, b"%.6g", &mut out);
            String::from_utf8(out).unwrap()
        };
        assert_eq!(show(0.0), "0");
        assert_eq!(show(-42.0), "-42");
        assert_eq!(show(9_007_199_254_740_993.0), "9007199254740992");
        assert_eq!(show(1e20), "100000000000000000000");
        assert_eq!(show(0.1 + 0.2), "0.3");
        assert_eq!(show(0.00001234), "1.234e-05");
    }
}
