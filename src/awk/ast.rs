//! Abstract syntax for the awk sub-language. Names are already resolved to
//! slots by the parser, so evaluation never looks a variable up by name.

use super::regex::AwkRegex;
use super::value::Bytes;
use std::rc::Rc;

/// Variables the interpreter gives meaning to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Special {
    Nr,
    Nf,
    Fnr,
    Fs,
    Ofs,
    Ors,
    Subsep,
    Convfmt,
    Ofmt,
    Rstart,
    Rlength,
    Filename,
}

impl Special {
    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "NR" => Self::Nr,
            "NF" => Self::Nf,
            "FNR" => Self::Fnr,
            "FS" => Self::Fs,
            "OFS" => Self::Ofs,
            "ORS" => Self::Ors,
            "SUBSEP" => Self::Subsep,
            "CONVFMT" => Self::Convfmt,
            "OFMT" => Self::Ofmt,
            "RSTART" => Self::Rstart,
            "RLENGTH" => Self::Rlength,
            "FILENAME" => Self::Filename,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Var {
    Special(Special),
    /// Index into the globals. The same index names the global array.
    Global(usize),
    /// Index into the current function's frame.
    Local(usize),
}

#[derive(Clone, Debug)]
pub enum Expr {
    Num(f64),
    Str(Bytes),
    /// A bare `/re/`: matches `$0`.
    Regex(Rc<AwkRegex>),
    Var(Var),
    /// `$expr`: a field, or the record for `$0`.
    Field(Box<Expr>),
    /// `name[i, j, ...]`.
    Index(Var, Vec<Expr>),
    Builtin(Builtin, Vec<Expr>),
    /// Call of user function number `usize`.
    Call(usize, Vec<Expr>),
    Unary(UnOp, Box<Expr>),
    Binary(BinOp, Box<Expr>, Box<Expr>),
    /// `a b c`: juxtaposition, flattened.
    Concat(Vec<Expr>),
    /// `text ~ re`, or `!~` when `negate`.
    Match {
        text: Box<Expr>,
        re: Box<Expr>,
        negate: bool,
    },
    Logical(LogOp, Box<Expr>, Box<Expr>),
    Ternary(Box<Expr>, Box<Expr>, Box<Expr>),
    /// `key in array`, `(i, j) in array`.
    In(Vec<Expr>, Var),
    Assign(LValue, Box<Expr>),
    /// `lvalue op= expr`.
    Update(BinOp, LValue, Box<Expr>),
    /// Pre/post increment or decrement; `delta` is ±1.
    Incr {
        lvalue: LValue,
        delta: f64,
        pre: bool,
    },
}

#[derive(Clone, Debug)]
pub enum LValue {
    Var(Var),
    Field(Box<Expr>),
    Index(Var, Vec<Expr>),
}

#[derive(Clone, Copy, Debug)]
pub enum UnOp {
    Neg,
    Pos,
    Not,
}

#[derive(Clone, Copy, Debug)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Pow,
    Lt,
    Le,
    Gt,
    Ge,
    Eq,
    Ne,
}

#[derive(Clone, Copy, Debug)]
pub enum LogOp {
    And,
    Or,
}

macro_rules! builtins {
    ($($variant:ident $name:literal $min:literal $max:expr;)*) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum Builtin { $($variant),* }

        impl Builtin {
            pub fn from_name(name: &str) -> Option<Self> {
                match name { $($name => Some(Self::$variant),)* _ => None }
            }

            pub fn name(self) -> &'static str {
                match self { $(Self::$variant => $name),* }
            }

            /// Fewest and most arguments accepted.
            pub fn arity(self) -> (usize, usize) {
                match self { $(Self::$variant => ($min, $max)),* }
            }
        }
    };
}

builtins! {
    Sin "sin" 1 1;
    Cos "cos" 1 1;
    Atan2 "atan2" 2 2;
    Exp "exp" 1 1;
    Log "log" 1 1;
    Sqrt "sqrt" 1 1;
    Int "int" 1 1;
    Rand "rand" 0 0;
    Srand "srand" 0 1;
    Length "length" 0 1;
    Substr "substr" 2 3;
    Index "index" 2 2;
    Split "split" 2 3;
    Sub "sub" 2 3;
    Gsub "gsub" 2 3;
    Match "match" 2 2;
    Sprintf "sprintf" 1 usize::MAX;
    Tolower "tolower" 1 1;
    Toupper "toupper" 1 1;
}

#[derive(Clone, Debug)]
pub enum Stmt {
    /// `print e1, e2, ...` (an empty list prints `$0`).
    Print(Vec<Expr>),
    /// `printf fmt, args...`; never empty.
    Printf(Vec<Expr>),
    Expr(Expr),
    If(Expr, Box<Stmt>, Option<Box<Stmt>>),
    While(Expr, Box<Stmt>),
    DoWhile(Box<Stmt>, Expr),
    For {
        init: Option<Box<Stmt>>,
        cond: Option<Expr>,
        post: Option<Box<Stmt>>,
        body: Box<Stmt>,
    },
    ForIn {
        var: LValue,
        array: Var,
        body: Box<Stmt>,
    },
    Block(Vec<Stmt>),
    /// `delete arr[i]`, or `delete arr` when there are no indices.
    Delete {
        array: Var,
        indices: Vec<Expr>,
    },
    Break,
    Continue,
    Next,
    Exit(Option<Expr>),
    Return(Option<Expr>),
}

#[derive(Clone, Debug)]
pub enum Pattern {
    Always,
    When(Expr),
    /// `from, to`: active from a match of the first through a match of the
    /// second. The index names the rule's on/off state.
    Range(Expr, Expr, usize),
}

#[derive(Clone, Debug)]
pub struct Rule {
    pub pattern: Pattern,
    pub body: Vec<Stmt>,
}

#[derive(Clone, Debug, Default)]
pub struct Function {
    pub name: String,
    /// One entry per parameter: whether the body uses it as an array.
    pub params: Vec<bool>,
    pub body: Vec<Stmt>,
}

#[derive(Clone, Debug, Default)]
pub struct Program {
    pub begin: Vec<Stmt>,
    pub main: Vec<Rule>,
    pub end: Vec<Stmt>,
    pub functions: Vec<Function>,
    /// Global names in slot order.
    pub globals: Vec<String>,
    /// Which globals are used as arrays.
    pub global_arrays: Vec<bool>,
    /// Number of range patterns.
    pub ranges: usize,
}

impl Program {
    /// True for programs such as `BEGIN { print 2^10 }` that need no input.
    pub fn is_begin_only(&self) -> bool {
        self.main.is_empty() && self.end.is_empty() && !self.begin.is_empty()
    }
}
