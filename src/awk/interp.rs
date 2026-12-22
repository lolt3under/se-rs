//! Tree-walking evaluator for the awk sub-language.
//!
//! Three entry points evaluate an expression: [`Interp::eval`] produces a
//! [`Value`], [`Interp::num`] a number, and [`Interp::append`] text at the end
//! of a buffer. The last two let common work (summing a field, printing,
//! building an array key) read input bytes without allocating.

mod builtins;
mod record;
mod statements;

use super::ast::*;
use super::regex::AwkRegex;
use super::text::{char_len, chars};
use super::value::{Bytes, Value, input_truthy, parse_prefix};
use crate::core::Output;
use anyhow::{Result, anyhow, bail};
use record::{Record, Separator};
use std::cmp::Ordering;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

/// Highest field number that can be assigned; a guard against `$1e18 = 1`.
const MAX_FIELDS: usize = 10_000_000;
/// Longest string a program may build.
const MAX_STRING: usize = 1 << 30;
/// Compiled dynamic regexes kept before the cache is emptied.
const REGEX_CACHE: usize = 256;
/// Stack that awk calls may use; the rest is left for the innermost call.
const MAX_STACK: usize = crate::STACK / 2;

enum Flow {
    Normal,
    Break,
    Continue,
    Next,
    Exit,
    Return(Value),
}

/// `next` or `exit` on its way out of a user function. Not a real error:
/// [`unwind`] turns it back into control flow.
#[derive(Debug)]
enum Unwind {
    Next,
    Exit,
}

impl std::fmt::Display for Unwind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "awk: {self:?} left a function outside any rule")
    }
}

impl std::error::Error for Unwind {}

/// Turn an [`Unwind`] back into control flow; pass real errors on.
fn unwind(error: anyhow::Error) -> Result<Flow> {
    Ok(match error.downcast::<Unwind>()? {
        Unwind::Next => Flow::Next,
        Unwind::Exit => Flow::Exit,
    })
}

/// An associative array that iterates in insertion order. awk leaves the order
/// unspecified; a stable one makes `for (k in a)` output reproducible.
#[derive(Default)]
struct Array {
    entries: HashMap<Box<[u8]>, (u64, Value)>,
    inserted: u64,
}

impl Array {
    /// The element for `key`, created unset if missing, as awk requires.
    fn element(&mut self, key: &[u8]) -> &mut Value {
        // The borrow checker rejects returning from `get_mut` directly.
        if !self.entries.contains_key(key) {
            self.inserted += 1;
            self.entries
                .insert(Box::from(key), (self.inserted, Value::Uninit));
        }
        &mut self.entries.get_mut(key).expect("just inserted").1
    }

    fn keys(&self) -> Vec<Box<[u8]>> {
        let mut keys: Vec<_> = self.entries.iter().map(|(k, v)| (v.0, k)).collect();
        keys.sort_unstable_by_key(|&(order, _)| order);
        keys.into_iter().map(|(_, k)| k.clone()).collect()
    }
}

/// One slot of a function call's frame.
#[derive(Clone)]
enum Slot {
    Scalar(Value),
    /// Index into `Interp::arrays`.
    Array(usize),
}

/// A resolved assignment target, so that `a[i++] += 1` evaluates `i++` once.
enum Place {
    Var(Var),
    Field(usize),
    Element(usize, Box<[u8]>),
}

/// Values of the special variables, in the form their users need.
struct Specials {
    nr: f64,
    fnr: f64,
    rstart: f64,
    rlength: f64,
    fs: Value,
    ofs: Bytes,
    ors: Bytes,
    subsep: Bytes,
    convfmt: Bytes,
    ofmt: Bytes,
    filename: Value,
}

/// Interpreter state, persisting across the records and files of a run.
pub struct Interp {
    prog: Rc<Program>,
    globals: Vec<Value>,
    /// The first `globals.len()` arrays belong to the globals; the rest are
    /// local to running functions.
    arrays: Vec<Array>,
    free_arrays: Vec<usize>,
    /// Frames of all running functions; `frame` is where the current one starts.
    locals: Vec<Slot>,
    frame: usize,
    record: Record,
    separator: Separator,
    specials: Specials,
    range_active: Vec<bool>,
    regexes: HashMap<Bytes, Rc<AwkRegex>>,
    rng: u64,
    seed: f64,
    file: usize,
    exiting: bool,
    exit_status: Option<i32>,
    steps_left: u64,
    /// Set from another thread to stop the program.
    interrupt: Option<Arc<AtomicBool>>,
    stack_base: usize,
    /// Reused buffers for output lines and array keys.
    line: Vec<u8>,
    key: Vec<u8>,
}

const RNG_SEED: u64 = 0x2545_F491_4F6C_DD1D;

impl Interp {
    /// `environment` fills `ENVIRON`.
    pub fn new(prog: Rc<Program>, environment: bool) -> Self {
        let globals = prog.globals.len();
        let mut interp = Interp {
            globals: vec![Value::Uninit; globals],
            arrays: (0..globals).map(|_| Array::default()).collect(),
            free_arrays: Vec::new(),
            locals: Vec::new(),
            frame: 0,
            record: Record::default(),
            separator: Separator::Blanks,
            specials: Specials {
                nr: 0.0,
                fnr: 0.0,
                rstart: 0.0,
                rlength: -1.0,
                fs: Value::str(b" "),
                ofs: Rc::from(&b" "[..]),
                ors: Rc::from(&b"\n"[..]),
                subsep: Rc::from(&b"\x1c"[..]),
                convfmt: Rc::from(&b"%.6g"[..]),
                ofmt: Rc::from(&b"%.6g"[..]),
                filename: Value::Uninit,
            },
            range_active: vec![false; prog.ranges],
            regexes: HashMap::new(),
            rng: RNG_SEED,
            seed: 0.0,
            file: 0,
            exiting: false,
            exit_status: None,
            steps_left: u64::MAX,
            interrupt: None,
            stack_base: 0,
            line: Vec::new(),
            key: Vec::new(),
            prog,
        };
        if let Some(environ) = interp.global_slot("ENVIRON").filter(|_| environment) {
            for (name, value) in std::env::vars_os() {
                let value = Value::Input(Rc::from(value.as_encoded_bytes()));
                *interp.arrays[environ].element(name.as_encoded_bytes()) = value;
            }
        }
        interp
    }

    fn global_slot(&self, name: &str) -> Option<usize> {
        self.prog.globals.iter().position(|g| g == name)
    }

    pub fn set_limits(&mut self, steps: Option<u64>, interrupt: Option<Arc<AtomicBool>>) {
        self.steps_left = steps.unwrap_or(u64::MAX);
        self.interrupt = interrupt;
    }

    /// Assign a variable from the command line. A name the program never
    /// mentions is accepted and has no effect.
    pub fn assign(&mut self, name: &str, value: &str) -> Result<()> {
        let is_name = name
            .bytes()
            .enumerate()
            .all(|(i, b)| b == b'_' || b.is_ascii_alphabetic() || (i > 0 && b.is_ascii_digit()));
        if name.is_empty() || !is_name {
            bail!("awk: invalid variable name '{name}'");
        }
        let value = Value::Input(Rc::from(super::lexer::unescape(value.as_bytes())));
        if let Some(special) = Special::from_name(name) {
            return self.set_special(special, value);
        }
        if let Some(slot) = self.global_slot(name) {
            if self.prog.global_arrays[slot] {
                bail!("awk: cannot assign '{name}': the program uses it as an array");
            }
            self.globals[slot] = value;
        }
        Ok(())
    }

    // -- phases --------------------------------------------------------------

    pub fn run_begin(&mut self, out: &Output) -> Result<()> {
        let prog = Rc::clone(&self.prog);
        self.enter();
        self.top_level(&prog.begin, out).map(drop)
    }

    /// Note which input is being read, resetting `FNR` when it changes.
    pub fn enter_file(&mut self, index: usize, name: &[u8]) {
        if self.file != index {
            self.file = index;
            self.specials.fnr = 0.0;
            self.specials.filename = Value::Input(Rc::from(name));
        }
    }

    pub fn run_record(&mut self, view: &[u8], out: &Output) -> Result<()> {
        let prog = Rc::clone(&self.prog);
        self.enter();
        self.specials.nr += 1.0;
        self.specials.fnr += 1.0;
        let text = match view.strip_suffix(b"\n") {
            Some(line) => line.strip_suffix(b"\r").unwrap_or(line),
            None => view,
        };
        self.set_record(text);
        for rule in &prog.main {
            let go_on = match self.selects(&rule.pattern, out) {
                Ok(true) => self.top_level(&rule.body, out)?,
                Ok(false) => true,
                Err(error) => self.leave(unwind(error)?),
            };
            if !go_on {
                break;
            }
        }
        Ok(())
    }

    /// Run the `END` rules. `exit` in an earlier phase still runs them, once.
    pub fn run_end(&mut self, out: &Output) -> Result<()> {
        let prog = Rc::clone(&self.prog);
        self.enter();
        self.top_level(&prog.end, out).map(drop)
    }

    pub fn exiting(&self) -> bool {
        self.exiting
    }

    pub fn exit_status(&self) -> Option<i32> {
        self.exit_status
    }

    /// Start a phase: forget frames an earlier error may have left behind.
    fn enter(&mut self) {
        self.stack_base = stack_position();
        self.locals.clear();
        self.frame = 0;
    }

    /// Run statements outside any function. False means stop: `next` or `exit`.
    fn top_level(&mut self, stmts: &[Stmt], out: &Output) -> Result<bool> {
        let flow = match self.exec_all(stmts, out) {
            Ok(flow) => flow,
            Err(error) => unwind(error)?,
        };
        Ok(self.leave(flow))
    }

    /// Act on the flow a rule ended with. False means run no further rules.
    fn leave(&mut self, flow: Flow) -> bool {
        self.exiting |= matches!(flow, Flow::Exit);
        !matches!(flow, Flow::Next | Flow::Exit)
    }

    fn selects(&mut self, pattern: &Pattern, out: &Output) -> Result<bool> {
        match pattern {
            Pattern::Always => Ok(true),
            Pattern::When(e) => self.truthy(e, out),
            Pattern::Range(from, to, index) => {
                if !self.range_active[*index] && !self.truthy(from, out)? {
                    return Ok(false);
                }
                // The first record of a range can also be its last.
                self.range_active[*index] = !self.truthy(to, out)?;
                Ok(true)
            }
        }
    }

    // -- variables -----------------------------------------------------------

    fn special(&mut self, special: Special) -> Value {
        let s = &self.specials;
        match special {
            Special::Nr => Value::Num(s.nr),
            Special::Fnr => Value::Num(s.fnr),
            Special::Nf => {
                self.split_fields();
                Value::Num(self.record.fields.len() as f64)
            }
            Special::Rstart => Value::Num(s.rstart),
            Special::Rlength => Value::Num(s.rlength),
            Special::Fs => s.fs.clone(),
            Special::Ofs => Value::Str(Rc::clone(&s.ofs)),
            Special::Ors => Value::Str(Rc::clone(&s.ors)),
            Special::Subsep => Value::Str(Rc::clone(&s.subsep)),
            Special::Convfmt => Value::Str(Rc::clone(&s.convfmt)),
            Special::Ofmt => Value::Str(Rc::clone(&s.ofmt)),
            Special::Filename => s.filename.clone(),
        }
    }

    fn set_special(&mut self, special: Special, value: Value) -> Result<()> {
        match special {
            Special::Nr => self.specials.nr = value.num(),
            Special::Fnr => self.specials.fnr = value.num(),
            Special::Rstart => self.specials.rstart = value.num(),
            Special::Rlength => self.specials.rlength = value.num(),
            Special::Filename => self.specials.filename = value,
            Special::Nf => {
                let n = value.num();
                if n <= -1.0 {
                    bail!("awk: NF cannot be negative");
                }
                self.resize_fields(n as usize)?;
            }
            Special::Fs => {
                // A new FS applies from the next record on.
                self.split_fields();
                let text = value.to_bytes(&self.specials.convfmt);
                self.separator = self.separator_for(&text)?;
                self.specials.fs = value;
            }
            _ => {
                let text = value.to_bytes(&self.specials.convfmt);
                match special {
                    Special::Ofs => {
                        // Fields already assigned are joined with the old OFS.
                        self.rebuild();
                        self.specials.ofs = text;
                    }
                    Special::Ors => self.specials.ors = text,
                    Special::Subsep => self.specials.subsep = text,
                    Special::Convfmt => self.specials.convfmt = text,
                    _ => self.specials.ofmt = text,
                }
            }
        }
        Ok(())
    }

    fn var(&mut self, var: Var) -> Result<Value> {
        match var {
            Var::Special(special) => Ok(self.special(special)),
            Var::Global(slot) => Ok(self.globals[slot].clone()),
            Var::Local(slot) => match &self.locals[self.frame + slot] {
                Slot::Scalar(value) => Ok(value.clone()),
                Slot::Array(_) => bail!("awk: an array was used as a scalar"),
            },
        }
    }

    fn set_var(&mut self, var: Var, value: Value) -> Result<()> {
        match var {
            Var::Special(special) => self.set_special(special, value),
            Var::Global(slot) => {
                self.globals[slot] = value;
                Ok(())
            }
            Var::Local(slot) => match &mut self.locals[self.frame + slot] {
                Slot::Scalar(old) => {
                    *old = value;
                    Ok(())
                }
                Slot::Array(_) => bail!("awk: an array was used as a scalar"),
            },
        }
    }

    fn array(&self, var: Var) -> Result<usize> {
        match var {
            Var::Global(slot) => Ok(slot),
            Var::Local(slot) => match self.locals[self.frame + slot] {
                Slot::Array(array) => Ok(array),
                Slot::Scalar(_) => bail!("awk: a scalar was used as an array"),
            },
            Var::Special(_) => bail!("awk: a special variable was used as an array"),
        }
    }

    /// Evaluate subscripts and hand the joined key to `f`.
    fn with_key<T>(
        &mut self,
        indices: &[Expr],
        out: &Output,
        f: impl FnOnce(&mut Self, &[u8]) -> T,
    ) -> Result<T> {
        // Subscripts may themselves index arrays, so take the shared buffer.
        let mut key = std::mem::take(&mut self.key);
        key.clear();
        let mut result = Ok(());
        for (i, index) in indices.iter().enumerate() {
            if i > 0 {
                key.extend_from_slice(&self.specials.subsep);
            }
            result = self.append(index, &mut key, out);
            if result.is_err() {
                break;
            }
        }
        let result = result.map(|()| f(self, &key));
        self.key = key;
        result
    }

    fn place(&mut self, target: &LValue, out: &Output) -> Result<Place> {
        Ok(match target {
            LValue::Var(var) => Place::Var(*var),
            LValue::Field(index) => Place::Field(self.field_index(index, out)?),
            LValue::Index(array, indices) => {
                let array = self.array(*array)?;
                let key = self.with_key(indices, out, |_, key| Box::from(key))?;
                Place::Element(array, key)
            }
        })
    }

    fn load(&mut self, place: &Place) -> Result<Value> {
        match place {
            Place::Var(var) => self.var(*var),
            Place::Field(n) => Ok(self.field(*n)),
            Place::Element(array, key) => Ok(self.arrays[*array].element(key).clone()),
        }
    }

    fn store(&mut self, place: &Place, value: Value) -> Result<()> {
        match place {
            Place::Var(var) => self.set_var(*var, value),
            Place::Field(n) => self.set_field(*n, value),
            Place::Element(array, key) => {
                *self.arrays[*array].element(key) = value;
                Ok(())
            }
        }
    }

    /// Replace a number with `f` of it, returning the old and new numbers.
    fn update(
        &mut self,
        target: &LValue,
        out: &Output,
        f: impl FnOnce(f64) -> Result<f64>,
    ) -> Result<(f64, f64)> {
        // Counting in an array is awk's favourite idiom: hash the key once and
        // do not allocate it.
        if let LValue::Index(array, indices) = target {
            let array = self.array(*array)?;
            return self.with_key(indices, out, |ip, key| {
                let element = ip.arrays[array].element(key);
                let old = element.num();
                let new = f(old)?;
                *element = Value::Num(new);
                Ok((old, new))
            })?;
        }
        let place = self.place(target, out)?;
        let old = self.load(&place)?.num();
        let new = f(old)?;
        self.store(&place, Value::Num(new))?;
        Ok((old, new))
    }

    // -- expressions ---------------------------------------------------------

    fn eval(&mut self, e: &Expr, out: &Output) -> Result<Value> {
        Ok(match e {
            Expr::Str(s) => Value::Str(Rc::clone(s)),
            Expr::Var(var) => self.var(*var)?,
            Expr::Field(index) => {
                let n = self.field_index(index, out)?;
                self.field(n)
            }
            Expr::Index(array, indices) => {
                let array = self.array(*array)?;
                self.with_key(indices, out, |ip, key| {
                    ip.arrays[array].element(key).clone()
                })?
            }
            Expr::Concat(_) => {
                let mut text = Vec::new();
                self.append(e, &mut text, out)?;
                self.built(text.len())?;
                Value::Str(Rc::from(text))
            }
            Expr::Ternary(cond, yes, no) => {
                let branch = if self.truthy(cond, out)? { yes } else { no };
                self.eval(branch, out)?
            }
            Expr::Assign(target, value) => {
                let value = self.eval(value, out)?;
                let place = self.place(target, out)?;
                self.store(&place, value.clone())?;
                value
            }
            Expr::Call(function, args) => self.call(*function, args, out)?,
            Expr::Builtin(builtin, args) => self.builtin(*builtin, args, out)?,
            Expr::Regex(_)
            | Expr::Match { .. }
            | Expr::Logical(..)
            | Expr::In(..)
            | Expr::Unary(UnOp::Not, _)
            | Expr::Binary(
                BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge | BinOp::Eq | BinOp::Ne,
                ..,
            ) => Value::bool(self.truthy(e, out)?),
            Expr::Num(_)
            | Expr::Unary(..)
            | Expr::Binary(..)
            | Expr::Update(..)
            | Expr::Incr { .. } => Value::Num(self.num(e, out)?),
        })
    }

    fn num(&mut self, e: &Expr, out: &Output) -> Result<f64> {
        Ok(match e {
            Expr::Num(n) => *n,
            Expr::Var(Var::Global(slot)) => self.globals[*slot].num(),
            Expr::Var(Var::Special(Special::Nr)) => self.specials.nr,
            Expr::Field(index) => {
                let n = self.field_index(index, out)?;
                match self.field_text(n) {
                    Some(text) => parse_prefix(text),
                    None => self.field(n).num(),
                }
            }
            Expr::Unary(UnOp::Neg, x) => -self.num(x, out)?,
            Expr::Unary(UnOp::Pos, x) => self.num(x, out)?,
            Expr::Binary(op, a, b) if !op.is_comparison() => {
                let a = self.num(a, out)?;
                let b = self.num(b, out)?;
                arithmetic(*op, a, b)?
            }
            Expr::Update(op, target, value) => {
                let value = self.num(value, out)?;
                self.update(target, out, |old| arithmetic(*op, old, value))?
                    .1
            }
            Expr::Incr { lvalue, delta, pre } => {
                let (old, new) = self.update(lvalue, out, |old| Ok(old + delta))?;
                if *pre { new } else { old }
            }
            _ => self.eval(e, out)?.num(),
        })
    }

    fn truthy(&mut self, e: &Expr, out: &Output) -> Result<bool> {
        Ok(match e {
            Expr::Regex(re) => {
                self.rebuild();
                re.is_match(&self.record.text)
            }
            Expr::Match { text, re, negate } => self.matches(text, re, out)? != *negate,
            Expr::Unary(UnOp::Not, x) => !self.truthy(x, out)?,
            Expr::Logical(LogOp::And, a, b) => self.truthy(a, out)? && self.truthy(b, out)?,
            Expr::Logical(LogOp::Or, a, b) => self.truthy(a, out)? || self.truthy(b, out)?,
            Expr::Binary(op, a, b) if op.is_comparison() => {
                let a = self.eval(a, out)?;
                let b = self.eval(b, out)?;
                self.compare(*op, &a, &b)
            }
            Expr::In(indices, array) => {
                let array = self.array(*array)?;
                self.with_key(indices, out, |ip, key| {
                    ip.arrays[array].entries.contains_key(key)
                })?
            }
            Expr::Field(index) => {
                let n = self.field_index(index, out)?;
                match self.field_text(n) {
                    Some(text) => input_truthy(text),
                    None => self.field(n).truthy(),
                }
            }
            _ => self.eval(e, out)?.truthy(),
        })
    }

    /// Append the string value of `e`.
    fn append(&mut self, e: &Expr, text: &mut Vec<u8>, out: &Output) -> Result<()> {
        match e {
            Expr::Str(s) => text.extend_from_slice(s),
            Expr::Field(index) => {
                let n = self.field_index(index, out)?;
                if let Some(field) = self.field_text(n) {
                    text.extend_from_slice(field);
                } else {
                    let value = self.field(n);
                    value.append(&self.specials.convfmt, text);
                }
            }
            Expr::Concat(parts) => {
                for part in parts {
                    self.append(part, text, out)?;
                }
            }
            Expr::Var(Var::Global(slot)) => {
                self.globals[*slot].append(&self.specials.convfmt, text);
            }
            _ => {
                let value = self.eval(e, out)?;
                value.append(&self.specials.convfmt, text);
            }
        }
        if text.len() > MAX_STRING {
            bail!("awk: string is longer than {MAX_STRING} bytes");
        }
        Ok(())
    }

    fn text(&mut self, e: &Expr, out: &Output) -> Result<Bytes> {
        let value = self.eval(e, out)?;
        Ok(value.to_bytes(&self.specials.convfmt))
    }

    /// Numeric if both sides are numbers or look like them; otherwise bytewise.
    fn compare(&self, op: BinOp, a: &Value, b: &Value) -> bool {
        let ordering = match (a.as_number(), b.as_number()) {
            (Some(a), Some(b)) => a.partial_cmp(&b),
            _ => {
                let a = a.to_bytes(&self.specials.convfmt);
                let b = b.to_bytes(&self.specials.convfmt);
                Some(a.cmp(&b))
            }
        };
        // NaN is unordered: only `!=` holds.
        let Some(ordering) = ordering else {
            return matches!(op, BinOp::Ne);
        };
        match op {
            BinOp::Lt => ordering == Ordering::Less,
            BinOp::Le => ordering != Ordering::Greater,
            BinOp::Gt => ordering == Ordering::Greater,
            BinOp::Ge => ordering != Ordering::Less,
            BinOp::Ne => ordering != Ordering::Equal,
            _ => ordering == Ordering::Equal,
        }
    }

    // -- calls ---------------------------------------------------------------

    fn call(&mut self, function: usize, args: &[Expr], out: &Output) -> Result<Value> {
        self.step()?;
        if self.stack_base.abs_diff(stack_position()) > MAX_STACK {
            bail!("awk: function calls are nested too deeply");
        }
        let prog = Rc::clone(&self.prog);
        let function = &prog.functions[function];

        // Arguments are evaluated in the caller's frame, so build the new frame
        // aside and switch to it afterwards.
        let mut slots = Vec::with_capacity(function.params.len());
        let mut owned = Vec::new();
        for (i, &is_array) in function.params.iter().enumerate() {
            slots.push(match (args.get(i), is_array) {
                (Some(Expr::Var(var)), true) => Slot::Array(self.array(*var)?),
                (Some(arg), _) => Slot::Scalar(self.eval(arg, out)?),
                (None, false) => Slot::Scalar(Value::Uninit),
                (None, true) => {
                    let array = self.free_arrays.pop().unwrap_or_else(|| {
                        self.arrays.push(Array::default());
                        self.arrays.len() - 1
                    });
                    owned.push(array);
                    Slot::Array(array)
                }
            });
        }
        let caller = std::mem::replace(&mut self.frame, self.locals.len());
        self.locals.extend(slots);
        let result = self.exec_all(&function.body, out);
        self.locals.truncate(self.frame);
        self.frame = caller;
        for array in owned {
            self.arrays[array] = Array::default();
            self.free_arrays.push(array);
        }
        match result? {
            Flow::Return(value) => Ok(value),
            Flow::Normal => Ok(Value::Uninit),
            // The call may be deep inside an expression, so leave as an error.
            Flow::Next => Err(Unwind::Next.into()),
            Flow::Exit => Err(Unwind::Exit.into()),
            Flow::Break | Flow::Continue => unreachable!("rejected by the parser"),
        }
    }
}

/// Approximate position of the stack pointer.
#[inline(never)]
fn stack_position() -> usize {
    let marker = 0u8;
    std::hint::black_box(&marker) as *const u8 as usize
}

impl BinOp {
    fn is_comparison(self) -> bool {
        matches!(
            self,
            Self::Lt | Self::Le | Self::Gt | Self::Ge | Self::Eq | Self::Ne
        )
    }
}

fn arithmetic(op: BinOp, a: f64, b: f64) -> Result<f64> {
    Ok(match op {
        BinOp::Add => a + b,
        BinOp::Sub => a - b,
        BinOp::Mul => a * b,
        BinOp::Div if b == 0.0 => bail!("awk: division by zero"),
        BinOp::Div => a / b,
        BinOp::Mod if b == 0.0 => bail!("awk: division by zero in %"),
        BinOp::Mod => a % b,
        BinOp::Pow => a.powf(b),
        _ => return Err(anyhow!("awk: comparison evaluated as arithmetic")),
    })
}
