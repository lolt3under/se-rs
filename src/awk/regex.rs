//! Regular expressions with awk's rules.
//!
//! These differ from the surrounding `se` language in two ways: `^` and `$`
//! anchor to the whole string, and `.` matches a newline. The pattern text is
//! also translated, because POSIX gives a few characters a different meaning
//! than `regex-syntax` does.

use anyhow::{Result, anyhow};
use regex_automata::util::syntax;
use regex_automata::{Input, meta::Regex};

#[derive(Debug)]
pub struct AwkRegex(Regex);

impl AwkRegex {
    pub fn new(pattern: &[u8]) -> Result<Self> {
        let text = std::str::from_utf8(pattern)
            .map_err(|_| anyhow!("awk: a regular expression must be valid UTF-8"))?;
        Regex::builder()
            .syntax(syntax::Config::new().dot_matches_new_line(true).utf8(false))
            .build(&translate(text))
            .map(Self)
            .map_err(|e| {
                // The builder's own message only says which stage failed.
                let detail =
                    std::error::Error::source(&e).map_or_else(|| e.to_string(), |s| s.to_string());
                anyhow!("awk: invalid regular expression /{text}/: {detail}")
            })
    }

    #[inline]
    pub fn is_match(&self, text: &[u8]) -> bool {
        self.0.is_match(text)
    }

    #[inline]
    pub fn find_at(&self, text: &[u8], from: usize) -> Option<(usize, usize)> {
        let m = self.0.search(&Input::new(text).range(from..))?;
        Some((m.start(), m.end()))
    }
}

/// Rewrite POSIX ERE spellings that `regex-syntax` rejects or reads differently.
fn translate(ere: &str) -> String {
    let mut out = String::with_capacity(ere.len() + 8);
    let mut rest = ere;
    // Whether something precedes that a `{n,m}` could repeat.
    let mut has_atom = false;
    while let Some(c) = rest.chars().next() {
        let tail = &rest[c.len_utf8()..];
        match c {
            '\\' => {
                let Some(escaped) = tail.chars().next() else {
                    out.push_str(r"\\"); // a trailing backslash is literal
                    break;
                };
                match escaped {
                    'y' => out.push_str(r"\b"), // GNU word boundary
                    '`' => out.push_str(r"\A"),
                    '\'' => out.push_str(r"\z"),
                    _ if escaped.is_ascii() => out.extend(['\\', escaped]),
                    _ => out.push(escaped),
                }
                has_atom = true;
                rest = &tail[escaped.len_utf8()..];
                continue;
            }
            '[' => {
                rest = translate_class(tail, &mut out);
                has_atom = true;
                continue;
            }
            // Only a well-formed interval after an atom repeats; any other
            // brace is an ordinary character (`/{/`, `/}$/`).
            '{' if has_atom && is_interval(tail) => out.push('{'),
            '{' => out.push_str(r"\{"),
            _ => out.push(c),
        }
        has_atom = !matches!(c, '(' | '|' | '^');
        rest = tail;
    }
    out
}

fn is_interval(after_brace: &str) -> bool {
    let Some((body, _)) = after_brace.split_once('}') else {
        return false;
    };
    let (low, high) = body.split_once(',').unwrap_or((body, ""));
    let digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    !low.is_empty() && digits(low) && digits(high)
}

/// Translate a bracket expression; `body` starts just after the `[`. Returns
/// the text following the closing bracket.
fn translate_class<'a>(body: &'a str, out: &mut String) -> &'a str {
    out.push('[');
    let mut rest = body;
    if let Some(tail) = rest.strip_prefix('^') {
        out.push('^');
        rest = tail;
    }
    let mut first = true;
    while let Some(c) = rest.chars().next() {
        let tail = &rest[c.len_utf8()..];
        match c {
            ']' if !first => {
                out.push(']');
                return tail;
            }
            '[' if tail.starts_with(':') => {
                if let Some(end) = tail.find(":]") {
                    out.push('[');
                    out.push_str(&tail[..end + 2]);
                    rest = &tail[end + 2..];
                    first = false;
                    continue;
                }
                out.push_str(r"\[");
            }
            '\\' => {
                if let Some(escaped) = tail.chars().next() {
                    if escaped.is_ascii() {
                        out.push('\\');
                    }
                    out.push(escaped);
                    rest = &tail[escaped.len_utf8()..];
                    first = false;
                    continue;
                }
                out.push_str(r"\\");
            }
            // Special inside a class for regex-syntax, but not for POSIX.
            ']' | '[' | '&' | '~' => out.extend(['\\', c]),
            '-' if first || tail.starts_with([']', '-']) => out.push_str(r"\-"),
            _ => out.push(c),
        }
        first = false;
        rest = tail;
    }
    // Unterminated: leave it so, and let the regex compiler report it.
    rest
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn posix_spellings() {
        for (pattern, text, expected) in [
            ("{", "a{b", true),
            ("}$", "a}", true),
            ("a{2}", "baab", true),
            ("a{2}", "a{2}", false),
            ("a{x}", "a{x}", true),
            ("[[]", "[", true),
            ("[]a]", "]", true),
            ("[^]a]", "]a", false),
            ("[a-]", "-", true),
            ("[&~]", "~", true),
            ("[[:digit:]]+", "x42", true),
            (r"[\]]", "]", true),
            (r"a\/b", "a/b", true),
            (r"\yfoo\y", "a foo b", true),
            ("^b", "a\nb", false), // anchors ignore embedded newlines
            ("a.b", "a\nb", true),
        ] {
            let re = AwkRegex::new(pattern.as_bytes()).unwrap();
            assert_eq!(
                re.is_match(text.as_bytes()),
                expected,
                "/{pattern}/ on {text:?}"
            );
        }
        assert!(AwkRegex::new(b"(").is_err());
        assert!(AwkRegex::new(b"[a").is_err());
    }
}
