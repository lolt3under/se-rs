//! `printf`/`sprintf` for the awk sub-language.
//!
//! Supports `d i o u x X e E f F g G c s %` with the `- + space 0 #` flags,
//! width, and precision, either of which may be `*`.

use super::text::{char_at, char_len};
use super::value::Value;
use anyhow::{Result, anyhow, bail};
use std::io::Write;

/// Widest field or longest precision accepted. Large enough for any report,
/// small enough that a typo is an error message rather than an abort.
const MAX_WIDTH: usize = 1 << 20;

#[derive(Default)]
struct Spec {
    minus: bool,
    plus: bool,
    space: bool,
    zero: bool,
    alternate: bool,
    width: usize,
    precision: Option<usize>,
}

pub fn sprintf(format: &[u8], args: &[Value], convfmt: &[u8], out: &mut Vec<u8>) -> Result<()> {
    let mut args = args.iter();
    let mut next = || {
        args.next()
            .ok_or_else(|| anyhow!("awk: not enough arguments for printf"))
    };
    let mut rest = format;

    while let Some(percent) = memchr::memchr(b'%', rest) {
        out.extend_from_slice(&rest[..percent]);
        rest = &rest[percent + 1..];

        let mut spec = Spec::default();
        while let Some((&flag, tail)) = rest.split_first() {
            match flag {
                b'-' => spec.minus = true,
                b'+' => spec.plus = true,
                b' ' => spec.space = true,
                b'0' => spec.zero = true,
                b'#' => spec.alternate = true,
                _ => break,
            }
            rest = tail;
        }
        if let Some(tail) = rest.strip_prefix(b"*") {
            rest = tail;
            let width = next()?.num();
            // As in C, a negative dynamic width means left-justify.
            spec.minus |= width < 0.0;
            spec.width = limit(width.abs())?;
        } else {
            spec.width = digits(&mut rest)?;
        }
        if let Some(tail) = rest.strip_prefix(b".") {
            rest = tail;
            if let Some(tail) = rest.strip_prefix(b"*") {
                rest = tail;
                // A negative dynamic precision means none was given.
                let precision = next()?.num();
                spec.precision = (precision >= 0.0).then(|| limit(precision)).transpose()?;
            } else {
                spec.precision = Some(digits(&mut rest)?);
            }
        }

        let Some((&conversion, tail)) = rest.split_first() else {
            bail!("awk: truncated printf format");
        };
        rest = tail;
        match conversion {
            b'%' => out.push(b'%'),
            b'd' | b'i' => integer(next()?.num(), &spec, out),
            b'o' | b'u' | b'x' | b'X' => radix(next()?.num(), conversion, &spec, out),
            b'e' | b'E' | b'f' | b'F' | b'g' | b'G' => {
                float(next()?.num(), conversion, &spec, out);
            }
            b'c' => character(next()?, &spec, out),
            b's' => {
                let text = next()?.to_bytes(convfmt);
                let mut shown = &text[..];
                if let Some(precision) = spec.precision {
                    shown = &shown[..char_at(shown, precision)];
                }
                pad(b"", shown, false, &spec, out);
            }
            other => bail!(
                "awk: unsupported printf conversion '%{}'",
                other.escape_ascii()
            ),
        }
    }
    out.extend_from_slice(rest);
    Ok(())
}

fn limit(n: f64) -> Result<usize> {
    if n > MAX_WIDTH as f64 {
        bail!("awk: printf width or precision is larger than {MAX_WIDTH}");
    }
    Ok(n as usize)
}

fn digits(rest: &mut &[u8]) -> Result<usize> {
    let mut n = 0usize;
    while let Some((&d @ b'0'..=b'9', tail)) = rest.split_first() {
        n = n.saturating_mul(10).saturating_add(usize::from(d - b'0'));
        *rest = tail;
    }
    limit(n as f64)
}

fn sign(negative: bool, spec: &Spec) -> &'static [u8] {
    match (negative, spec.plus, spec.space) {
        (true, ..) => b"-",
        (_, true, _) => b"+",
        (_, _, true) => b" ",
        _ => b"",
    }
}

fn integer(n: f64, spec: &Spec, out: &mut Vec<u8>) {
    if !n.is_finite() {
        return float(n, b'f', spec, out);
    }
    // `{:.0}` rather than an integer cast, so 1e30 keeps all of its digits.
    let magnitude = format!("{:.0}", n.trunc().abs());
    let negative = n <= -1.0;
    let body = with_precision(magnitude, spec);
    pad(
        sign(negative, spec),
        body.as_bytes(),
        spec.precision.is_none(),
        spec,
        out,
    );
}

fn with_precision(digits: String, spec: &Spec) -> String {
    match spec.precision {
        Some(0) if digits == "0" => String::new(),
        Some(p) if digits.len() < p => format!("{digits:0>p$}"),
        _ => digits,
    }
}

fn radix(n: f64, conversion: u8, spec: &Spec, out: &mut Vec<u8>) {
    // A negative or huge value has no unsigned form; show it as a decimal
    // rather than as wrapped bits.
    if !n.is_finite() || n <= -1.0 || n >= 18_446_744_073_709_551_616.0 {
        return integer(n, spec, out);
    }
    let n = n as u64;
    let digits = match conversion {
        b'o' => format!("{n:o}"),
        b'x' => format!("{n:x}"),
        b'X' => format!("{n:X}"),
        _ => n.to_string(),
    };
    let mut body = with_precision(digits, spec);
    let mut prefix: &[u8] = b"";
    if spec.alternate {
        match conversion {
            b'o' if !body.starts_with('0') => body.insert(0, '0'),
            b'x' if n != 0 => prefix = b"0x",
            b'X' if n != 0 => prefix = b"0X",
            _ => {}
        }
    }
    pad(prefix, body.as_bytes(), spec.precision.is_none(), spec, out);
}

fn character(value: &Value, spec: &Spec, out: &mut Vec<u8>) {
    let mut buf = [0u8; 4];
    let number = match value {
        Value::Num(n) => Some(*n),
        Value::Input(_) => value.as_number(),
        _ => None,
    };
    if let Some(n) = number {
        let c = char::from_u32(n as u32).unwrap_or(char::REPLACEMENT_CHARACTER);
        return pad(b"", c.encode_utf8(&mut buf).as_bytes(), false, spec, out);
    }
    let text = value.to_bytes(b"%.6g");
    pad(b"", &text[..char_at(&text, 1)], false, spec, out);
}

fn float(n: f64, conversion: u8, spec: &Spec, out: &mut Vec<u8>) {
    let upper = conversion.is_ascii_uppercase();
    if !n.is_finite() {
        let name: &[u8] = match (n.is_nan(), upper) {
            (true, false) => b"nan",
            (true, true) => b"NAN",
            (false, false) => b"inf",
            (false, true) => b"INF",
        };
        // Never zero-filled: "000inf" is not a number.
        return pad(sign(n < 0.0, spec), name, false, spec, out);
    }
    let precision = spec.precision.unwrap_or(6);
    let magnitude = n.abs();
    let mut body = Vec::new();
    match conversion.to_ascii_lowercase() {
        b'f' => {
            let _ = write!(body, "{magnitude:.precision$}");
            if spec.alternate && precision == 0 {
                body.push(b'.');
            }
        }
        b'e' => exponential(magnitude, precision, spec.alternate, &mut body),
        _ => general(magnitude, precision, spec.alternate, &mut body),
    }
    if upper {
        body.make_ascii_uppercase();
    }
    pad(sign(n.is_sign_negative(), spec), &body, true, spec, out);
}

/// `%.{precision}g` with no other flags.
pub fn fmt_general(n: f64, precision: usize, out: &mut Vec<u8>) {
    let spec = Spec {
        precision: Some(precision),
        ..Spec::default()
    };
    float(n, b'g', &spec, out);
}

/// C-style `d.ddde±XX`.
fn exponential(magnitude: f64, precision: usize, keep_dot: bool, out: &mut Vec<u8>) {
    let text = format!("{magnitude:.precision$e}");
    let (mantissa, exponent) = text.split_once('e').expect("LowerExp always writes an e");
    out.extend_from_slice(mantissa.as_bytes());
    if keep_dot && precision == 0 {
        out.push(b'.');
    }
    let (sign, digits) = match exponent.strip_prefix('-') {
        Some(digits) => ('-', digits),
        None => ('+', exponent),
    };
    let _ = write!(out, "e{sign}{digits:0>2}");
}

fn general(magnitude: f64, precision: usize, keep_zeros: bool, out: &mut Vec<u8>) {
    let precision = precision.max(1);
    // Take the exponent after rounding: 999999.5 is 1e+06 at six digits.
    let rounded = format!("{magnitude:.*e}", precision - 1);
    let exponent: i32 = rounded
        .split_once('e')
        .and_then(|(_, e)| e.parse().ok())
        .unwrap_or(0);
    let start = out.len();
    if exponent < -4 || exponent >= precision as i32 {
        exponential(magnitude, precision - 1, keep_zeros, out);
    } else {
        let decimals = (precision as i32 - 1 - exponent) as usize;
        let _ = write!(out, "{magnitude:.decimals$}");
        if keep_zeros && decimals == 0 {
            out.push(b'.');
        }
    }
    if !keep_zeros {
        let number = &out[start..];
        let end = number
            .iter()
            .position(|&b| b == b'e')
            .unwrap_or(number.len());
        if number[..end].contains(&b'.') {
            let zeros = number[..end]
                .iter()
                .rev()
                .take_while(|&&b| b == b'0')
                .count();
            let mut keep = end - zeros;
            if number[keep - 1] == b'.' {
                keep -= 1;
            }
            out.drain(start + keep..start + end);
        }
    }
}

/// Write `prefix` and `body` padded to the field width, counting characters.
fn pad(prefix: &[u8], body: &[u8], zero_fill: bool, spec: &Spec, out: &mut Vec<u8>) {
    let fill = spec.width.saturating_sub(prefix.len() + char_len(body));
    let zeros = spec.zero && zero_fill && !spec.minus;
    if !spec.minus && !zeros {
        out.resize(out.len() + fill, b' ');
    }
    out.extend_from_slice(prefix);
    if zeros {
        out.resize(out.len() + fill, b'0');
    }
    out.extend_from_slice(body);
    if spec.minus {
        out.resize(out.len() + fill, b' ');
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn show(format: &str, args: &[Value]) -> String {
        let mut out = Vec::new();
        sprintf(format.as_bytes(), args, b"%.6g", &mut out).unwrap();
        String::from_utf8(out).unwrap()
    }

    /// Expected values are what C's printf produces.
    #[test]
    fn matches_c() {
        for (format, n, expected) in [
            ("%d", -3.9, "-3"),
            ("%d", -0.5, "0"),
            ("%+d", 5.0, "+5"),
            ("% d", 5.0, " 5"),
            ("%05d", -42.0, "-0042"),
            ("%-5d|", 42.0, "42   |"),
            ("%.3d", 7.0, "007"),
            ("%5.3d", 7.0, "  007"),
            ("%.0d", 0.0, ""),
            ("%d", 1e18, "1000000000000000000"),
            ("%x", 255.0, "ff"),
            ("%#X", 255.0, "0XFF"),
            ("%#06x", 255.0, "0x00ff"),
            ("%#o", 8.0, "010"),
            ("%e", 0.0, "0.000000e+00"),
            ("%.2e", 12345.0, "1.23e+04"),
            ("%.0e", 12345.0, "1e+04"),
            ("%e", 1e-100, "1.000000e-100"),
            ("%g", 100000.0, "100000"),
            ("%g", 1000000.0, "1e+06"),
            ("%g", 999999.5, "1e+06"),
            ("%g", 0.0001, "0.0001"),
            ("%g", 0.00001, "1e-05"),
            ("%.3g", 0.00012345, "0.000123"),
            ("%#g", 1.5, "1.50000"),
            ("%G", 1e-10, "1E-10"),
            ("%g", 0.0, "0"),
            ("%08.3f", -2.5678, "-002.568"),
            ("%.0f", 2.5, "2"),
            ("%#.0f", 3.0, "3."),
        ] {
            assert_eq!(show(format, &[Value::Num(n)]), expected, "{format} of {n}");
        }
        assert_eq!(show("%010f", &[Value::Num(f64::INFINITY)]), "       inf");
    }

    #[test]
    fn strings_count_characters() {
        let e = Value::str("éa".as_bytes());
        assert_eq!(show("%4s|", std::slice::from_ref(&e)), "  éa|");
        assert_eq!(show("%-4s|", std::slice::from_ref(&e)), "éa  |");
        assert_eq!(show("%.1s|", std::slice::from_ref(&e)), "é|");
        assert_eq!(show("%c%c", &[e, Value::Num(233.0)]), "éé");
        assert_eq!(show("é%%é", &[]), "é%é");
    }

    #[test]
    fn dynamic_width_and_errors() {
        let n = Value::Num;
        assert_eq!(show("%*d|", &[n(4.0), n(7.0)]), "   7|");
        assert_eq!(show("%*d|", &[n(-4.0), n(7.0)]), "7   |");
        assert_eq!(show("%.*f", &[n(1.0), n(0.25)]), "0.2");
        assert_eq!(show("%.*f", &[n(-1.0), n(0.25)]), "0.250000");
        for bad in [
            "%",
            "%5",
            "%q",
            "%d",
            "%99999999999999999999d",
            "%.9999999f",
        ] {
            let mut out = Vec::new();
            let args = if bad == "%d" { vec![] } else { vec![n(1.0)] };
            assert!(
                sprintf(bad.as_bytes(), &args, b"%.6g", &mut out).is_err(),
                "{bad}"
            );
        }
    }
}
