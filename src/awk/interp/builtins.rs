//! Built-in functions, and the regex operations they share with `~`.

use super::record::{Separator, split};
use super::*;
use crate::awk::text::{char_at, convert};

impl Interp {
    // -- regular expressions -------------------------------------------------

    /// A regex operand: a literal is used as such, anything else is a string
    /// holding a pattern.
    pub(super) fn regex_operand(&mut self, e: &Expr, out: &Output) -> Result<Rc<AwkRegex>> {
        if let Expr::Regex(re) = e {
            return Ok(Rc::clone(re));
        }
        let pattern = self.text(e, out)?;
        self.regex(&pattern)
    }

    pub(super) fn regex(&mut self, pattern: &[u8]) -> Result<Rc<AwkRegex>> {
        if let Some(re) = self.regexes.get(pattern) {
            return Ok(Rc::clone(re));
        }
        let re = Rc::new(AwkRegex::new(pattern)?);
        if self.regexes.len() >= REGEX_CACHE {
            self.regexes.clear();
        }
        self.regexes.insert(Rc::from(pattern), Rc::clone(&re));
        Ok(re)
    }

    pub(super) fn matches(&mut self, text: &Expr, re: &Expr, out: &Output) -> Result<bool> {
        // Evaluate left to right, but match a plain field without copying it.
        if let (Expr::Field(index), Expr::Regex(re)) = (text, re) {
            let n = self.field_index(index, out)?;
            if let Some(field) = self.field_text(n) {
                return Ok(re.is_match(field));
            }
        }
        let text = self.text(text, out)?;
        Ok(self.regex_operand(re, out)?.is_match(&text))
    }

    /// `sub` and `gsub`. Returns the number of replacements.
    pub(super) fn substitute(&mut self, args: &[Expr], global: bool, out: &Output) -> Result<f64> {
        let re = self.regex_operand(&args[0], out)?;
        let replacement = Replacement::parse(&self.text(&args[1], out)?);
        let place = match args.get(2) {
            None => Place::Field(0),
            Some(Expr::Var(var)) => Place::Var(*var),
            Some(Expr::Field(index)) => Place::Field(self.field_index(index, out)?),
            Some(Expr::Index(array, indices)) => {
                let array = self.array(*array)?;
                let key = self.with_key(indices, out, |_, key| Box::from(key))?;
                Place::Element(array, key)
            }
            Some(_) => bail!("awk: sub() and gsub() need an assignable 3rd argument"),
        };
        // `while (sub(re, s))` over one long record is a common idiom: edit the
        // record where it is rather than copying it for every replacement.
        if !global && matches!(place, Place::Field(0)) {
            self.rebuild();
            let mut text = std::mem::take(&mut self.record.text);
            let found = re.find_at(&text, 0);
            if let Some((start, end)) = found {
                let mut new = Vec::new();
                replacement.append(&text[start..end], &mut new);
                if new.len() == end - start {
                    text[start..end].copy_from_slice(&new);
                } else {
                    text.splice(start..end, new);
                }
            }
            let len = text.len();
            self.record.text = text;
            if found.is_some() {
                self.record.is_split = false;
                self.built(len)?;
            }
            return Ok(f64::from(u8::from(found.is_some())));
        }
        let text = self.load(&place)?.to_bytes(&self.specials.convfmt);

        let mut result = Vec::with_capacity(text.len());
        let mut count = 0.0;
        let mut copied = 0;
        let mut at = 0;
        let mut previous_end = None;
        while at <= text.len() {
            let Some((start, end)) = re.find_at(&text, at) else {
                break;
            };
            at = if start == end { end + 1 } else { end };
            // An empty match right after a match is not another match.
            if start == end && previous_end == Some(end) {
                continue;
            }
            previous_end = Some(end);
            count += 1.0;
            result.extend_from_slice(&text[copied..start]);
            replacement.append(&text[start..end], &mut result);
            copied = end;
            if result.len() > MAX_STRING {
                bail!("awk: string is longer than {MAX_STRING} bytes");
            }
            if !global {
                break;
            }
        }
        if count > 0.0 {
            result.extend_from_slice(&text[copied..]);
            self.built(result.len())?;
            self.store(&place, Value::Str(Rc::from(result)))?;
        }
        Ok(count)
    }

    pub(super) fn builtin(
        &mut self,
        builtin: Builtin,
        args: &[Expr],
        out: &Output,
    ) -> Result<Value> {
        let math = |ip: &mut Self, f: fn(f64) -> f64| ip.num(&args[0], out).map(f).map(Value::Num);
        match builtin {
            Builtin::Sin => math(self, f64::sin),
            Builtin::Cos => math(self, f64::cos),
            Builtin::Exp => math(self, f64::exp),
            Builtin::Log => math(self, f64::ln),
            Builtin::Sqrt => math(self, f64::sqrt),
            Builtin::Int => math(self, f64::trunc),
            Builtin::Atan2 => {
                let y = self.num(&args[0], out)?;
                let x = self.num(&args[1], out)?;
                Ok(Value::Num(y.atan2(x)))
            }
            Builtin::Rand => Ok(Value::Num(self.next_rand())),
            Builtin::Srand => {
                let seed = match args.first() {
                    Some(e) => self.num(e, out)?,
                    None => std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map_or(0.0, |d| d.as_secs() as f64),
                };
                self.rng = match seed.to_bits() ^ RNG_SEED {
                    0 => RNG_SEED, // xorshift cannot leave zero
                    state => state,
                };
                Ok(Value::Num(std::mem::replace(&mut self.seed, seed)))
            }
            Builtin::Length => {
                let n = match args.first() {
                    None => {
                        self.rebuild();
                        char_len(&self.record.text)
                    }
                    Some(Expr::Var(Var::Global(slot))) if self.prog.global_arrays[*slot] => {
                        self.arrays[*slot].entries.len()
                    }
                    Some(Expr::Var(var @ Var::Local(_))) if self.array(*var).is_ok() => {
                        self.arrays[self.array(*var)?].entries.len()
                    }
                    Some(e) => char_len(&self.text(e, out)?),
                };
                Ok(Value::Num(n as f64))
            }
            Builtin::Substr => {
                let text = self.text(&args[0], out)?;
                let start = round(self.num(&args[1], out)?);
                let end = match args.get(2) {
                    Some(count) => start + round(self.num(count, out)?),
                    None => f64::INFINITY,
                };
                // Positions are 1-based; `as` clamps, and turns NaN into 0.
                let from = (start.max(1.0) - 1.0) as usize;
                let to = (end.max(1.0) - 1.0) as usize;
                let first = char_at(&text, from);
                let count = to.saturating_sub(from);
                let last = first + char_at(&text[first..], count);
                Ok(Value::str(&text[first..last]))
            }
            Builtin::Index => {
                let text = self.text(&args[0], out)?;
                let needle = self.text(&args[1], out)?;
                // The empty string is nowhere, as in gawk and mawk.
                let at = (!needle.is_empty())
                    .then(|| memchr::memmem::find(&text, &needle))
                    .flatten();
                Ok(Value::Num(
                    at.map_or(0.0, |at| (char_len(&text[..at]) + 1) as f64),
                ))
            }
            Builtin::Split => self.split_into(args, out),
            Builtin::Sub => self.substitute(args, false, out).map(Value::Num),
            Builtin::Gsub => self.substitute(args, true, out).map(Value::Num),
            Builtin::Match => {
                let text = self.text(&args[0], out)?;
                let re = self.regex_operand(&args[1], out)?;
                let (start, length) = match re.find_at(&text, 0) {
                    Some((from, to)) => (
                        (char_len(&text[..from]) + 1) as f64,
                        char_len(&text[from..to]) as f64,
                    ),
                    None => (0.0, -1.0),
                };
                self.specials.rstart = start;
                self.specials.rlength = length;
                Ok(Value::Num(start))
            }
            Builtin::Sprintf => Ok(Value::Str(Rc::from(self.format(args, out)?))),
            Builtin::Tolower => {
                let text = self.text(&args[0], out)?;
                Ok(Value::str(&convert(
                    &text,
                    u8::to_ascii_lowercase,
                    str::to_lowercase,
                )))
            }
            Builtin::Toupper => {
                let text = self.text(&args[0], out)?;
                Ok(Value::str(&convert(
                    &text,
                    u8::to_ascii_uppercase,
                    str::to_uppercase,
                )))
            }
        }
    }

    pub(super) fn split_into(&mut self, args: &[Expr], out: &Output) -> Result<Value> {
        let text = self.text(&args[0], out)?;
        let Expr::Var(array) = args[1] else {
            bail!("awk: split() 2nd argument must be an array name");
        };
        let array = self.array(array)?;
        let separator = match args.get(2) {
            None => self.separator.clone(),
            Some(Expr::Regex(re)) => Separator::Regex(Rc::clone(re)),
            Some(e) => {
                let fs = self.text(e, out)?;
                self.separator_for(&fs)?
            }
        };
        let mut parts = Array::default();
        let mut n = 0u64;
        split(&text, &separator, |start, end| {
            n += 1;
            let part = Value::Input(Rc::from(&text[start..end]));
            *parts.element(n.to_string().as_bytes()) = part;
        });
        self.arrays[array] = parts;
        Ok(Value::Num(n as f64))
    }

    /// xorshift64*: the same sequence every run until `srand`, as awk requires.
    pub(super) fn next_rand(&mut self) -> f64 {
        self.rng ^= self.rng >> 12;
        self.rng ^= self.rng << 25;
        self.rng ^= self.rng >> 27;
        // The top 53 bits make a uniform double in [0, 1).
        (self.rng.wrapping_mul(RNG_SEED) >> 11) as f64 / (1u64 << 53) as f64
    }
}

/// Round half to even, which is what C's `rint` gives other awks.
fn round(n: f64) -> f64 {
    n.round_ties_even()
}

/// A parsed `sub`/`gsub` replacement: literal text with `None` for each `&`.
struct Replacement(Vec<Option<Vec<u8>>>);

impl Replacement {
    /// `\&` is a literal ampersand and `\\` a literal backslash; before any
    /// other character a backslash is kept.
    fn parse(text: &[u8]) -> Self {
        let mut parts = Vec::new();
        let mut literal = Vec::new();
        let mut i = 0;
        while i < text.len() {
            match (text[i], text.get(i + 1)) {
                (b'\\', Some(&next @ (b'&' | b'\\'))) => {
                    literal.push(next);
                    i += 1;
                }
                (b'&', _) => {
                    parts.push(Some(std::mem::take(&mut literal)));
                    parts.push(None);
                }
                (c, _) => literal.push(c),
            }
            i += 1;
        }
        parts.push(Some(literal));
        Self(parts)
    }

    fn append(&self, matched: &[u8], out: &mut Vec<u8>) {
        for part in &self.0 {
            out.extend_from_slice(part.as_deref().unwrap_or(matched));
        }
    }
}
