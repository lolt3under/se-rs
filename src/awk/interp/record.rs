//! The current record: lazy field splitting and rebuilding of `$0`.

use super::*;

/// How `FS` splits a record.
#[derive(Clone)]
pub(super) enum Separator {
    /// `" "`: runs of blanks and newlines, ignoring those at the ends.
    Blanks,
    /// `""`: every character is a field.
    Characters,
    Byte(u8),
    Regex(Rc<AwkRegex>),
}

#[derive(Clone)]
pub(super) enum Field {
    /// A range of the record.
    Span(usize, usize),
    Assigned(Value),
}

/// The current record. Splitting happens on first use of a field, and `$0` is
/// rebuilt on first use after a field was assigned.
#[derive(Default)]
pub(super) struct Record {
    pub(super) text: Vec<u8>,
    pub(super) fields: Vec<Field>,
    pub(super) is_split: bool,
    pub(super) is_stale: bool,
}

impl Interp {
    // -- record and fields ---------------------------------------------------

    pub(super) fn set_record(&mut self, text: &[u8]) {
        self.record.text.clear();
        self.record.text.extend_from_slice(text);
        self.record.is_split = false;
        self.record.is_stale = false;
    }

    pub(super) fn split_fields(&mut self) {
        if !self.record.is_split {
            self.record.is_split = true;
            self.record.fields.clear();
            let fields = &mut self.record.fields;
            split(&self.record.text, &self.separator, |start, end| {
                fields.push(Field::Span(start, end));
            });
        }
    }

    /// Bring `$0` up to date with assigned fields.
    pub(super) fn rebuild(&mut self) {
        if !self.record.is_stale {
            return;
        }
        self.record.is_stale = false;
        let mut text = Vec::with_capacity(self.record.text.len());
        for (i, field) in self.record.fields.iter_mut().enumerate() {
            if i > 0 {
                text.extend_from_slice(&self.specials.ofs);
            }
            let start = text.len();
            match field {
                Field::Span(from, to) => {
                    text.extend_from_slice(&self.record.text[*from..*to]);
                    *field = Field::Span(start, text.len());
                }
                Field::Assigned(value) => value.append(&self.specials.convfmt, &mut text),
            }
        }
        self.record.text = text;
    }

    /// Text of field `n` if it can be read in place.
    pub(super) fn field_text(&mut self, n: usize) -> Option<&[u8]> {
        if n == 0 {
            self.rebuild();
            return Some(&self.record.text);
        }
        self.split_fields();
        match self.record.fields.get(n - 1)? {
            Field::Span(start, end) => Some(&self.record.text[*start..*end]),
            Field::Assigned(_) => None,
        }
    }

    pub(super) fn field(&mut self, n: usize) -> Value {
        if let Some(text) = self.field_text(n) {
            return Value::Input(Rc::from(text));
        }
        match self.record.fields.get(n - 1) {
            Some(Field::Assigned(value)) => value.clone(),
            _ => Value::Uninit,
        }
    }

    pub(super) fn set_field(&mut self, n: usize, value: Value) -> Result<()> {
        if n == 0 {
            let text = value.to_bytes(&self.specials.convfmt);
            self.set_record(&text);
            return Ok(());
        }
        self.split_fields();
        if n > self.record.fields.len() {
            self.resize_fields(n)?;
        }
        self.record.fields[n - 1] = Field::Assigned(value);
        self.record.is_stale = true;
        Ok(())
    }

    pub(super) fn resize_fields(&mut self, n: usize) -> Result<()> {
        if n > MAX_FIELDS {
            bail!("awk: field number {n} is larger than {MAX_FIELDS}");
        }
        self.split_fields();
        self.record.fields.resize(n, Field::Assigned(Value::Uninit));
        self.record.is_stale = true;
        Ok(())
    }

    pub(super) fn field_index(&mut self, index: &Expr, out: &Output) -> Result<usize> {
        let n = self.num(index, out)?;
        if n <= -1.0 {
            bail!("awk: negative field index");
        }
        Ok(n as usize)
    }

    pub(super) fn separator_for(&mut self, fs: &[u8]) -> Result<Separator> {
        Ok(match fs {
            b" " => Separator::Blanks,
            b"" => Separator::Characters,
            // A single character is itself, even if it is a metacharacter.
            [byte] => Separator::Byte(*byte),
            _ if char_len(fs) == 1 => {
                let literal: Vec<u8> = fs.to_vec();
                Separator::Regex(self.regex(&literal)?)
            }
            _ => Separator::Regex(self.regex(fs)?),
        })
    }
}

/// Call `field(start, end)` for each field of `text`. Empty text has none.
pub(super) fn split(text: &[u8], separator: &Separator, mut field: impl FnMut(usize, usize)) {
    if text.is_empty() {
        return;
    }
    match separator {
        Separator::Blanks => {
            let blank = |b: u8| matches!(b, b' ' | b'\t' | b'\n');
            let mut at = 0;
            loop {
                while at < text.len() && blank(text[at]) {
                    at += 1;
                }
                if at == text.len() {
                    return;
                }
                let start = at;
                while at < text.len() && !blank(text[at]) {
                    at += 1;
                }
                field(start, at);
            }
        }
        Separator::Characters => {
            let mut at = 0;
            for c in chars(text) {
                field(at, at + c.len());
                at += c.len();
            }
        }
        Separator::Byte(byte) => {
            let mut start = 0;
            for end in memchr::memchr_iter(*byte, text) {
                field(start, end);
                start = end + 1;
            }
            field(start, text.len());
        }
        Separator::Regex(re) => {
            let mut start = 0;
            let mut at = 0;
            while let Some((from, to)) = re.find_at(text, at) {
                if from == to {
                    // An empty match separates nothing.
                    at = to + 1;
                    if at > text.len() {
                        break;
                    }
                    continue;
                }
                field(start, from);
                start = to;
                at = to;
            }
            field(start, text.len());
        }
    }
}
