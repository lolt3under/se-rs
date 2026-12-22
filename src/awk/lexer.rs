//! Tokenizer for the awk sub-language.
//!
//! The lexer also finds where an `@{ ... }` action ends. It is the only code
//! that knows whether a `}` is a brace or part of a string, comment, or regex.

use super::value::Bytes;
use anyhow::{Result, anyhow, bail};
use std::rc::Rc;

#[derive(Clone, Debug, PartialEq)]
pub enum Tok {
    Num(f64),
    Str(Bytes),
    /// The text between the slashes of `/re/`.
    Regex(Bytes),
    Ident(String),
    /// A name directly followed by `(`: a call, never a concatenation.
    Func(String),
    Newline,
    Dollar,
    LParen,
    RParen,
    LBrace,
    RBrace,
    LBracket,
    RBracket,
    Comma,
    Semi,
    // assignment
    Assign,
    AddAssign,
    SubAssign,
    MulAssign,
    DivAssign,
    ModAssign,
    PowAssign,
    // comparison
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    Match,
    NoMatch,
    // logical
    Not,
    And,
    Or,
    // arithmetic
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    Caret,
    Incr,
    Decr,
    // misc
    Question,
    Colon,
}

pub const KEYWORDS: &[&str] = &[
    "BEGIN", "END", "if", "else", "while", "do", "for", "in", "print", "printf", "delete", "break",
    "continue", "next", "exit", "return", "function", "func", "getline",
];

pub fn is_keyword(name: &str) -> bool {
    KEYWORDS.contains(&name)
}

/// Operators, longest first so that a prefix never wins.
const OPERATORS: &[(&[u8], Tok)] = &[
    (b"**=", Tok::PowAssign),
    (b"**", Tok::Caret),
    (b"++", Tok::Incr),
    (b"+=", Tok::AddAssign),
    (b"--", Tok::Decr),
    (b"-=", Tok::SubAssign),
    (b"*=", Tok::MulAssign),
    (b"/=", Tok::DivAssign),
    (b"%=", Tok::ModAssign),
    (b"^=", Tok::PowAssign),
    (b"==", Tok::Eq),
    (b"!=", Tok::Ne),
    (b"!~", Tok::NoMatch),
    (b"<=", Tok::Le),
    (b">=", Tok::Ge),
    (b"&&", Tok::And),
    (b"||", Tok::Or),
    (b"$", Tok::Dollar),
    (b",", Tok::Comma),
    (b";", Tok::Semi),
    (b"?", Tok::Question),
    (b":", Tok::Colon),
    (b"+", Tok::Plus),
    (b"-", Tok::Minus),
    (b"*", Tok::Star),
    (b"/", Tok::Slash),
    (b"%", Tok::Percent),
    (b"^", Tok::Caret),
    (b"=", Tok::Assign),
    (b"!", Tok::Not),
    (b"~", Tok::Match),
    (b"<", Tok::Lt),
    (b">", Tok::Gt),
];

/// Tokenize up to the `}` that closes the enclosing action. `src` starts just
/// after the opening brace. Returns the tokens and the length consumed,
/// including the closing brace.
pub fn lex_block(src: &str) -> Result<(Vec<Tok>, usize)> {
    let b = src.as_bytes();
    let mut i = 0;
    let mut out: Vec<Tok> = Vec::new();
    let mut braces = 0usize;
    // Inside parentheses or brackets a newline cannot end a statement.
    let mut nesting = 0usize;

    while i < b.len() {
        match b[i] {
            b' ' | b'\t' | b'\r' => i += 1,
            b'\n' => {
                if nesting == 0 {
                    out.push(Tok::Newline);
                }
                i += 1;
            }
            b'\\' if matches!(b.get(i + 1), Some(b'\n')) => i += 2,
            b'\\' if b[i + 1..].starts_with(b"\r\n") => i += 3,
            b'#' => i += memchr::memchr(b'\n', &b[i..]).unwrap_or(b.len() - i),
            b'"' => {
                let (text, end) = lex_string(b, i + 1)?;
                out.push(Tok::Str(Rc::from(text)));
                i = end;
            }
            b'/' if !ends_value(out.last()) => {
                let end = regex_end(b, i + 1)?;
                out.push(Tok::Regex(Rc::from(&b[i + 1..end])));
                i = end + 1;
            }
            b'(' | b'[' => {
                nesting += 1;
                out.push(if b[i] == b'(' {
                    Tok::LParen
                } else {
                    Tok::LBracket
                });
                i += 1;
            }
            b')' | b']' => {
                nesting = nesting.saturating_sub(1);
                out.push(if b[i] == b')' {
                    Tok::RParen
                } else {
                    Tok::RBracket
                });
                i += 1;
            }
            b'{' => {
                braces += 1;
                nesting = 0;
                out.push(Tok::LBrace);
                i += 1;
            }
            b'}' => {
                i += 1;
                if braces == 0 {
                    return Ok((out, i));
                }
                braces -= 1;
                nesting = 0;
                out.push(Tok::RBrace);
            }
            c if c.is_ascii_digit() || c == b'.' => {
                let (n, end) = lex_number(src, i)?;
                out.push(Tok::Num(n));
                i = end;
            }
            c if c == b'_' || c.is_ascii_alphabetic() => {
                let start = i;
                while i < b.len() && (b[i] == b'_' || b[i].is_ascii_alphanumeric()) {
                    i += 1;
                }
                let name = src[start..i].to_string();
                let called = b.get(i) == Some(&b'(') && !is_keyword(&name);
                out.push(if called {
                    Tok::Func(name)
                } else {
                    Tok::Ident(name)
                });
            }
            _ => {
                let operator = OPERATORS.iter().find(|(text, _)| b[i..].starts_with(text));
                match operator {
                    Some((text, tok)) => {
                        out.push(tok.clone());
                        i += text.len();
                    }
                    None if b[i] == b'|' => bail!("awk: pipes are not supported"),
                    None => {
                        let c = src[i..].chars().next().unwrap_or('?');
                        bail!("awk: unexpected character '{c}'");
                    }
                }
            }
        }
    }
    Err(anyhow!("@ awk action: unterminated '{{' block"))
}

/// Whether a value just ended, which makes a following `/` a division.
fn ends_value(previous: Option<&Tok>) -> bool {
    match previous {
        Some(Tok::Ident(name)) => !is_keyword(name),
        Some(
            Tok::Num(_)
            | Tok::Str(_)
            | Tok::Regex(_)
            | Tok::RParen
            | Tok::RBracket
            | Tok::Dollar
            | Tok::Incr
            | Tok::Decr,
        ) => true,
        _ => false,
    }
}

/// Offset of the `/` closing a regex literal. A slash inside a bracket
/// expression does not close it.
fn regex_end(b: &[u8], start: usize) -> Result<usize> {
    let mut i = start;
    let mut class_start = None;
    while i < b.len() && b[i] != b'\n' {
        match b[i] {
            b'\\' => i += 1,
            b'[' if class_start.is_none() => {
                // A `]` directly after `[` or `[^` is a member, not the end.
                let first = i + 1 + usize::from(b.get(i + 1) == Some(&b'^'));
                class_start = Some(first);
            }
            b'[' if b.get(i + 1) == Some(&b':') => {
                if let Some(end) = memchr::memmem::find(&b[i..], b":]") {
                    i += end + 1;
                }
            }
            b']' if class_start.is_some_and(|first| i > first) => class_start = None,
            b'/' if class_start.is_none() => return Ok(i),
            _ => {}
        }
        i += 1;
    }
    Err(anyhow!("awk: unterminated regular expression"))
}

fn lex_string(b: &[u8], start: usize) -> Result<(Vec<u8>, usize)> {
    let mut i = start;
    while i < b.len() {
        match b[i] {
            b'"' => return Ok((unescape(&b[start..i]), i + 1)),
            b'\\' => i += 2,
            _ => i += 1,
        }
    }
    Err(anyhow!("awk: unterminated string literal"))
}

/// Process the escapes of a string literal (also applied to `-v` values).
/// An unknown escape stands for the character itself.
pub fn unescape(text: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len());
    let mut i = 0;
    while i < text.len() {
        if text[i] != b'\\' || i + 1 == text.len() {
            out.push(text[i]);
            i += 1;
            continue;
        }
        let c = text[i + 1];
        i += 2;
        match c {
            b'n' => out.push(b'\n'),
            b't' => out.push(b'\t'),
            b'r' => out.push(b'\r'),
            b'a' => out.push(0x07),
            b'b' => out.push(0x08),
            b'f' => out.push(0x0c),
            b'v' => out.push(0x0b),
            b'\n' => {}
            b'0'..=b'7' => {
                let mut n = u32::from(c - b'0');
                for _ in 0..2 {
                    match text.get(i) {
                        Some(&d @ b'0'..=b'7') => {
                            n = n * 8 + u32::from(d - b'0');
                            i += 1;
                        }
                        _ => break,
                    }
                }
                out.push(n as u8);
            }
            other => out.push(other),
        }
    }
    out
}

fn lex_number(src: &str, start: usize) -> Result<(f64, usize)> {
    let b = src.as_bytes();
    let digits = |mut i: usize| {
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        i
    };
    let mut i = digits(start);
    if b.get(i) == Some(&b'.') {
        i = digits(i + 1);
    }
    if matches!(b.get(i), Some(b'e' | b'E')) {
        let sign = usize::from(matches!(b.get(i + 1), Some(b'+' | b'-')));
        let end = digits(i + 1 + sign);
        if end > i + 1 + sign {
            i = end;
        }
    }
    let text = &src[start..i];
    let n = text
        .parse()
        .map_err(|_| anyhow!("awk: invalid number '{text}'"))?;
    Ok((n, i))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lex(src: &str) -> Vec<Tok> {
        lex_block(&format!("{src}}}")).unwrap().0
    }

    #[test]
    fn slash_is_division_after_a_value() {
        assert_eq!(
            lex("a / b"),
            [Tok::Ident("a".into()), Tok::Slash, Tok::Ident("b".into())]
        );
        assert_eq!(lex("$1 ~ /a b/")[3], Tok::Regex(Rc::from(&b"a b"[..])));
        assert_eq!(lex("/[/]/")[0], Tok::Regex(Rc::from(&b"[/]"[..])));
        assert_eq!(lex(r"/a\/b/")[0], Tok::Regex(Rc::from(&br"a\/b"[..])));
        assert!(matches!(lex("(1)/2/3")[3], Tok::Slash));
    }

    #[test]
    fn closing_brace_ignores_text() {
        for src in [r#"print "}""#, "x # }\n", "/}/", "/[}]/", "{ { } }"] {
            let program = format!("{src}}} p");
            let (_, consumed) = lex_block(&program).unwrap();
            assert_eq!(&program[consumed..], " p", "{src}");
        }
    }

    #[test]
    fn string_escapes() {
        assert_eq!(unescape(br#"a\tb\"\\\101\/\q"#), b"a\tb\"\\A/q");
        assert_eq!(unescape("é".as_bytes()), "é".as_bytes());
    }

    #[test]
    fn malformed_input_is_an_error() {
        for src in ["", "\"abc}", "/abc}", "a | b}", "a & b}", "é}", ".}", "{}"] {
            assert!(lex_block(src).is_err(), "{src}");
        }
    }
}
