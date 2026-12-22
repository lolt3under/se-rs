//! Recursive-descent parser and name resolver for the awk sub-language.

use super::ast::*;
use super::lexer::{Tok, is_keyword, lex_block};
use super::regex::AwkRegex;
use anyhow::{Result, anyhow, bail};
use std::collections::HashMap;
use std::rc::Rc;

/// Bounds on program shape, which turn a stack overflow into an error message.
/// Parsing recurses with nesting. Evaluation also recurses down the left side
/// of operator chains (`a + a + ...`), whose combined depth can never exceed
/// the number of binary operators in the program.
const MAX_DEPTH: usize = 400;
const MAX_OPERATORS: usize = 50_000;

/// Parse the source of an `@{ ... }` action. `src` starts just after the
/// opening brace; the result says how much was consumed.
pub fn parse_block(src: &str) -> Result<(Program, usize)> {
    let (toks, consumed) = lex_block(src)?;
    let mut parser = Parser {
        toks: &toks,
        pos: 0,
        depth: 0,
        loops: 0,
        operators: 0,
        prog: Program::default(),
        global_slots: HashMap::new(),
        function_slots: HashMap::new(),
        defined: Vec::new(),
        scope: None,
        calls: Vec::new(),
    };
    parser.program()?;
    Ok((parser.finish()?, consumed))
}

/// A call to a user function, kept until every function body has been seen.
struct CallSite {
    caller: Option<usize>,
    callee: usize,
    /// The variable passed at each position, if the argument is a bare name.
    args: Vec<Option<Var>>,
}

/// The function being parsed.
struct Scope {
    function: usize,
    params: Vec<String>,
    arrays: Vec<bool>,
}

struct Parser<'a> {
    toks: &'a [Tok],
    pos: usize,
    depth: usize,
    loops: usize,
    operators: usize,
    prog: Program,
    global_slots: HashMap<String, usize>,
    function_slots: HashMap<String, usize>,
    defined: Vec<bool>,
    scope: Option<Scope>,
    calls: Vec<CallSite>,
}

impl Parser<'_> {
    // -- tokens -------------------------------------------------------------

    fn peek(&self) -> Option<&Tok> {
        self.toks.get(self.pos)
    }

    fn eat(&mut self, t: &Tok) -> bool {
        let found = self.peek() == Some(t);
        self.pos += usize::from(found);
        found
    }

    fn expect(&mut self, t: &Tok, what: &str) -> Result<()> {
        if !self.eat(t) {
            bail!("awk: expected {what}");
        }
        Ok(())
    }

    fn is_ident(&self, name: &str) -> bool {
        matches!(self.peek(), Some(Tok::Ident(s)) if s == name)
    }

    fn eat_ident(&mut self, name: &str) -> bool {
        let found = self.is_ident(name);
        self.pos += usize::from(found);
        found
    }

    fn skip_newlines(&mut self) {
        while self.eat(&Tok::Newline) {}
    }

    fn skip_terminators(&mut self) {
        while self.eat(&Tok::Semi) || self.eat(&Tok::Newline) {}
    }

    /// Run `parse` one nesting level down.
    fn nested<T>(&mut self, parse: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        if self.depth == MAX_DEPTH {
            bail!("awk: program is nested too deeply");
        }
        self.depth += 1;
        let result = parse(self);
        self.depth -= 1;
        result
    }

    // -- names --------------------------------------------------------------

    fn global(&mut self, name: &str) -> usize {
        if let Some(&slot) = self.global_slots.get(name) {
            return slot;
        }
        let slot = self.prog.globals.len();
        self.prog.globals.push(name.to_owned());
        self.prog.global_arrays.push(false);
        self.global_slots.insert(name.to_owned(), slot);
        slot
    }

    fn resolve(&mut self, name: &str) -> Result<Var> {
        if let Some(scope) = &self.scope {
            if let Some(slot) = scope.params.iter().position(|p| p == name) {
                return Ok(Var::Local(slot));
            }
        }
        if let Some(special) = Special::from_name(name) {
            return Ok(Var::Special(special));
        }
        Ok(Var::Global(self.global(name)))
    }

    fn resolve_array(&mut self, name: &str) -> Result<Var> {
        let var = self.resolve(name)?;
        match var {
            Var::Special(_) => bail!("awk: {name} is not an array"),
            Var::Global(slot) => self.prog.global_arrays[slot] = true,
            Var::Local(slot) => {
                if let Some(scope) = &mut self.scope {
                    scope.arrays[slot] = true;
                }
            }
        }
        Ok(var)
    }

    fn array_name(&mut self, what: &str) -> Result<Var> {
        match self.peek().cloned() {
            Some(Tok::Ident(name)) if !is_keyword(&name) => {
                self.pos += 1;
                self.resolve_array(&name)
            }
            _ => bail!("awk: expected {what}"),
        }
    }

    fn function(&mut self, name: &str) -> usize {
        if let Some(&slot) = self.function_slots.get(name) {
            return slot;
        }
        let slot = self.prog.functions.len();
        self.prog.functions.push(Function {
            name: name.to_owned(),
            ..Function::default()
        });
        self.defined.push(false);
        self.function_slots.insert(name.to_owned(), slot);
        slot
    }

    // -- program ------------------------------------------------------------

    fn program(&mut self) -> Result<()> {
        loop {
            self.skip_terminators();
            if self.peek().is_none() {
                return Ok(());
            }
            if self.eat_ident("BEGIN") {
                let block = self.block()?;
                self.prog.begin.extend(block);
            } else if self.eat_ident("END") {
                let block = self.block()?;
                self.prog.end.extend(block);
            } else if self.eat_ident("function") || self.eat_ident("func") {
                self.function_definition()?;
            } else {
                let rule = self.rule()?;
                self.prog.main.push(rule);
            }
        }
    }

    /// One main-program item. `se` accepts bare statements here as well as
    /// awk's `pattern { action }`, so an expression is read first and then
    /// classified: it is a pattern if a block follows, or if evaluating it for
    /// its side effects alone would be pointless.
    fn rule(&mut self) -> Result<Rule> {
        let stmt = self.statement()?;
        let Stmt::Expr(expr) = stmt else {
            return Ok(Rule {
                pattern: Pattern::Always,
                body: vec![stmt],
            });
        };
        let pattern = if self.eat(&Tok::Comma) {
            self.skip_newlines();
            let to = self.expr()?;
            self.prog.ranges += 1;
            Pattern::Range(expr, to, self.prog.ranges - 1)
        } else {
            let acts = matches!(
                expr,
                Expr::Assign(..)
                    | Expr::Update(..)
                    | Expr::Incr { .. }
                    | Expr::Call(..)
                    | Expr::Builtin(
                        Builtin::Sub | Builtin::Gsub | Builtin::Split | Builtin::Srand,
                        _
                    )
            );
            if acts && self.peek() != Some(&Tok::LBrace) {
                return Ok(Rule {
                    pattern: Pattern::Always,
                    body: vec![Stmt::Expr(expr)],
                });
            }
            Pattern::When(expr)
        };
        let body = if self.peek() == Some(&Tok::LBrace) {
            self.block()?
        } else {
            vec![Stmt::Print(Vec::new())]
        };
        Ok(Rule { pattern, body })
    }

    fn function_definition(&mut self) -> Result<()> {
        let name = match self.peek().cloned() {
            Some(Tok::Func(name) | Tok::Ident(name)) if !is_keyword(&name) => name,
            _ => bail!("awk: expected a function name"),
        };
        self.pos += 1;
        if Builtin::from_name(&name).is_some() || Special::from_name(&name).is_some() {
            bail!("awk: '{name}' is a built-in name");
        }
        self.expect(&Tok::LParen, "'(' after the function name")?;
        let mut params: Vec<String> = Vec::new();
        while !self.eat(&Tok::RParen) {
            if !params.is_empty() {
                self.expect(&Tok::Comma, "',' between parameters")?;
            }
            match self.peek().cloned() {
                Some(Tok::Ident(p)) if !is_keyword(&p) && Special::from_name(&p).is_none() => {
                    if params.contains(&p) || p == name {
                        bail!("awk: parameter '{p}' of {name}() is already in use");
                    }
                    self.pos += 1;
                    params.push(p);
                }
                _ => bail!("awk: expected a parameter name in {name}()"),
            }
        }
        self.skip_newlines();

        let function = self.function(&name);
        if std::mem::replace(&mut self.defined[function], true) {
            bail!("awk: function {name}() is defined twice");
        }
        self.scope = Some(Scope {
            function,
            arrays: vec![false; params.len()],
            params,
        });
        let body = self.block()?;
        let scope = self.scope.take().expect("set above");
        self.prog.functions[function].params = scope.arrays;
        self.prog.functions[function].body = body;
        Ok(())
    }

    /// Check calls and work out which parameters are arrays. A parameter is one
    /// if its own body says so, or if it is passed to, or receives, a name that
    /// is, so iterate until nothing changes.
    fn finish(mut self) -> Result<Program> {
        for (function, defined) in self.prog.functions.iter().zip(&self.defined) {
            if !defined {
                bail!("awk: unknown function '{}'", function.name);
            }
        }
        for call in &self.calls {
            let callee = &self.prog.functions[call.callee];
            if call.args.len() > callee.params.len() {
                bail!("awk: too many arguments to {}()", callee.name);
            }
        }
        let prog = &mut self.prog;
        let mut changed = true;
        while changed {
            changed = false;
            for call in &self.calls {
                for (i, arg) in call.args.iter().enumerate() {
                    let is_array = match (arg, call.caller) {
                        (Some(Var::Global(slot)), _) => prog.global_arrays[*slot],
                        (Some(Var::Local(slot)), Some(f)) => prog.functions[f].params[*slot],
                        _ => false,
                    };
                    let wants_array = prog.functions[call.callee].params[i];
                    if is_array == wants_array {
                        continue;
                    }
                    changed = true;
                    if is_array {
                        prog.functions[call.callee].params[i] = true;
                        continue;
                    }
                    match (arg, call.caller) {
                        (Some(Var::Global(slot)), _) => prog.global_arrays[*slot] = true,
                        (Some(Var::Local(slot)), Some(f)) => {
                            prog.functions[f].params[*slot] = true;
                        }
                        _ => bail!(
                            "awk: argument {} of {}() must be an array",
                            i + 1,
                            prog.functions[call.callee].name
                        ),
                    }
                }
            }
        }
        Ok(self.prog)
    }

    // -- statements ---------------------------------------------------------

    fn block(&mut self) -> Result<Vec<Stmt>> {
        self.expect(&Tok::LBrace, "'{'")?;
        let mut stmts = Vec::new();
        loop {
            self.skip_terminators();
            if self.eat(&Tok::RBrace) {
                return Ok(stmts);
            }
            if self.peek().is_none() {
                bail!("awk: unterminated '{{' block");
            }
            stmts.push(self.statement()?);
        }
    }

    fn statement(&mut self) -> Result<Stmt> {
        self.nested(Self::statement_inner)
    }

    fn statement_inner(&mut self) -> Result<Stmt> {
        let keyword = match self.peek() {
            Some(Tok::LBrace) => return Ok(Stmt::Block(self.block()?)),
            Some(Tok::Ident(name)) if is_keyword(name) => name.clone(),
            _ => return Ok(Stmt::Expr(self.expr()?)),
        };
        self.pos += 1;
        match keyword.as_str() {
            "print" => Ok(Stmt::Print(self.print_args()?)),
            "printf" => {
                let args = self.print_args()?;
                if args.is_empty() {
                    bail!("awk: printf needs a format string");
                }
                Ok(Stmt::Printf(args))
            }
            "if" => self.if_stmt(),
            "while" => {
                let cond = self.condition("while")?;
                Ok(Stmt::While(cond, self.loop_body()?))
            }
            "do" => {
                let body = self.loop_body()?;
                self.skip_terminators();
                if !self.eat_ident("while") {
                    bail!("awk: expected 'while' after the do body");
                }
                Ok(Stmt::DoWhile(body, self.condition("while")?))
            }
            "for" => self.for_stmt(),
            "delete" => {
                let array = self.array_name("array name after 'delete'")?;
                let indices = if self.eat(&Tok::LBracket) {
                    self.indices()?
                } else {
                    Vec::new()
                };
                Ok(Stmt::Delete { array, indices })
            }
            "break" | "continue" if self.loops == 0 => {
                bail!("awk: {keyword} outside a loop")
            }
            "break" => Ok(Stmt::Break),
            "continue" => Ok(Stmt::Continue),
            "next" => Ok(Stmt::Next),
            "exit" => Ok(Stmt::Exit(self.optional_expr()?)),
            "return" if self.scope.is_none() => bail!("awk: return outside a function"),
            "return" => Ok(Stmt::Return(self.optional_expr()?)),
            "getline" => bail!("awk: getline is not supported; se supplies the records"),
            other => bail!("awk: unexpected '{other}'"),
        }
    }

    fn at_statement_end(&self) -> bool {
        match self.peek() {
            None | Some(Tok::Semi | Tok::Newline | Tok::RBrace) => true,
            // `se` lets a rule follow a statement without a separator.
            Some(Tok::Ident(name)) => matches!(name.as_str(), "BEGIN" | "END" | "else"),
            _ => false,
        }
    }

    fn optional_expr(&mut self) -> Result<Option<Expr>> {
        if self.at_statement_end() {
            Ok(None)
        } else {
            self.expr().map(Some)
        }
    }

    /// Arguments of `print`/`printf`, with or without parentheses around the
    /// whole list.
    fn print_args(&mut self) -> Result<Vec<Expr>> {
        if self.at_statement_end() {
            return Ok(Vec::new());
        }
        if self.peek() == Some(&Tok::LParen) {
            // `(a, b)` is the list only if nothing follows it; `(a)(b)` and
            // `(a, b) in c` are expressions.
            let start = self.pos;
            self.pos += 1;
            let list = self.expr_list(&Tok::RParen)?;
            if self.at_statement_end() {
                return Ok(list);
            }
            self.pos = start;
        }
        let mut args = vec![self.print_arg()?];
        while self.eat(&Tok::Comma) {
            self.skip_newlines();
            args.push(self.print_arg()?);
        }
        Ok(args)
    }

    /// In awk an unparenthesized `>` here redirects output to a file. Treating
    /// it as a comparison would silently print 0 or 1 instead.
    fn print_arg(&mut self) -> Result<Expr> {
        let start = self.pos;
        let arg = self.expr()?;
        let mut nesting = 0usize;
        for tok in &self.toks[start..self.pos] {
            match tok {
                Tok::LParen | Tok::LBracket => nesting += 1,
                Tok::RParen | Tok::RBracket => nesting -= 1,
                Tok::Gt if nesting == 0 => bail!(
                    "awk: output redirection is not supported; put a '>' comparison in parentheses"
                ),
                _ => {}
            }
        }
        Ok(arg)
    }

    fn condition(&mut self, keyword: &str) -> Result<Expr> {
        self.expect(&Tok::LParen, &format!("'(' after {keyword}"))?;
        let cond = self.expr()?;
        self.expect(&Tok::RParen, "')'")?;
        Ok(cond)
    }

    /// The statement controlled by `if`, `for`, and so on. A lone `;` is an
    /// empty statement.
    fn body(&mut self) -> Result<Box<Stmt>> {
        self.skip_newlines();
        if self.eat(&Tok::Semi) {
            return Ok(Box::new(Stmt::Block(Vec::new())));
        }
        self.statement().map(Box::new)
    }

    fn loop_body(&mut self) -> Result<Box<Stmt>> {
        self.loops += 1;
        let body = self.body();
        self.loops -= 1;
        body
    }

    fn if_stmt(&mut self) -> Result<Stmt> {
        let cond = self.condition("if")?;
        let then = self.body()?;
        let after = self.pos;
        self.skip_terminators();
        let otherwise = if self.eat_ident("else") {
            Some(self.body()?)
        } else {
            self.pos = after;
            None
        };
        Ok(Stmt::If(cond, then, otherwise))
    }

    fn for_stmt(&mut self) -> Result<Stmt> {
        self.expect(&Tok::LParen, "'(' after for")?;
        // `for (k in a)`, as opposed to `for (k in a; ...; ...)`.
        if let [
            Tok::Ident(var),
            Tok::Ident(keyword),
            Tok::Ident(_),
            Tok::RParen,
            ..,
        ] = &self.toks[self.pos..]
        {
            if keyword == "in" && !is_keyword(var) {
                let var = LValue::Var(self.resolve(&var.clone())?);
                self.pos += 2;
                let array = self.array_name("array name after 'in'")?;
                self.expect(&Tok::RParen, "')'")?;
                let body = self.loop_body()?;
                return Ok(Stmt::ForIn { var, array, body });
            }
        }
        let init = self.for_clause(&Tok::Semi)?;
        self.expect(&Tok::Semi, "';' in for")?;
        let cond = if self.peek() == Some(&Tok::Semi) {
            None
        } else {
            Some(self.expr()?)
        };
        self.expect(&Tok::Semi, "';' in for")?;
        let post = self.for_clause(&Tok::RParen)?;
        self.expect(&Tok::RParen, "')'")?;
        let body = self.loop_body()?;
        Ok(Stmt::For {
            init,
            cond,
            post,
            body,
        })
    }

    fn for_clause(&mut self, end: &Tok) -> Result<Option<Box<Stmt>>> {
        if self.peek() == Some(end) {
            return Ok(None);
        }
        // Statements that jump would leave the clause, not the loop.
        let loops = std::mem::take(&mut self.loops);
        let clause = self.statement();
        self.loops = loops;
        clause.map(|s| Some(Box::new(s)))
    }

    // -- expressions, loosest binding first ----------------------------------

    fn expr(&mut self) -> Result<Expr> {
        self.nested(Self::assignment)
    }

    /// Expressions up to `end`, which is consumed.
    fn expr_list(&mut self, end: &Tok) -> Result<Vec<Expr>> {
        let mut list = Vec::new();
        if self.eat(end) {
            return Ok(list);
        }
        loop {
            list.push(self.expr()?);
            if self.eat(end) {
                return Ok(list);
            }
            self.expect(&Tok::Comma, "',' or a closing bracket")?;
        }
    }

    fn indices(&mut self) -> Result<Vec<Expr>> {
        let indices = self.expr_list(&Tok::RBracket)?;
        if indices.is_empty() {
            bail!("awk: empty array subscript");
        }
        Ok(indices)
    }

    fn assignment(&mut self) -> Result<Expr> {
        let left = self.ternary()?;
        let op = match self.peek() {
            Some(Tok::Assign) => None,
            Some(Tok::AddAssign) => Some(BinOp::Add),
            Some(Tok::SubAssign) => Some(BinOp::Sub),
            Some(Tok::MulAssign) => Some(BinOp::Mul),
            Some(Tok::DivAssign) => Some(BinOp::Div),
            Some(Tok::ModAssign) => Some(BinOp::Mod),
            Some(Tok::PowAssign) => Some(BinOp::Pow),
            _ => return Ok(left),
        };
        self.pos += 1;
        let target = to_lvalue(left)?;
        self.skip_newlines();
        let right = Box::new(self.expr()?);
        Ok(match op {
            None => Expr::Assign(target, right),
            Some(op) => Expr::Update(op, target, right),
        })
    }

    fn ternary(&mut self) -> Result<Expr> {
        let cond = self.or()?;
        if !self.eat(&Tok::Question) {
            return Ok(cond);
        }
        self.skip_newlines();
        let yes = self.expr()?;
        self.skip_newlines();
        self.expect(&Tok::Colon, "':' in ?:")?;
        self.skip_newlines();
        let no = self.expr()?;
        Ok(Expr::Ternary(Box::new(cond), Box::new(yes), Box::new(no)))
    }

    /// Parse `operand (op operand)*`, left-associative. `step` consumes one
    /// operator and its right operand, or returns the left side unchanged.
    fn chain(
        &mut self,
        first: Expr,
        mut step: impl FnMut(&mut Self, Expr) -> Result<(Expr, bool)>,
    ) -> Result<Expr> {
        let mut left = first;
        loop {
            let (next, again) = step(self, left)?;
            left = next;
            if !again {
                return Ok(left);
            }
            self.operators += 1;
            if self.operators > MAX_OPERATORS {
                bail!("awk: program has more than {MAX_OPERATORS} operators");
            }
        }
    }

    fn logical(
        &mut self,
        tok: &Tok,
        op: LogOp,
        operand: fn(&mut Self) -> Result<Expr>,
    ) -> Result<Expr> {
        let first = operand(self)?;
        self.chain(first, |p, left| {
            if !p.eat(tok) {
                return Ok((left, false));
            }
            p.skip_newlines();
            let right = operand(p)?;
            Ok((Expr::Logical(op, Box::new(left), Box::new(right)), true))
        })
    }

    fn or(&mut self) -> Result<Expr> {
        self.logical(&Tok::Or, LogOp::Or, Self::and)
    }

    fn and(&mut self) -> Result<Expr> {
        self.logical(&Tok::And, LogOp::And, Self::membership)
    }

    fn membership(&mut self) -> Result<Expr> {
        let first = self.matching()?;
        self.chain(first, |p, left| {
            if !p.eat_ident("in") {
                return Ok((left, false));
            }
            let array = p.array_name("array name after 'in'")?;
            Ok((Expr::In(vec![left], array), true))
        })
    }

    fn matching(&mut self) -> Result<Expr> {
        let first = self.comparison()?;
        self.chain(first, |p, left| {
            let negate = match p.peek() {
                Some(Tok::Match) => false,
                Some(Tok::NoMatch) => true,
                _ => return Ok((left, false)),
            };
            p.pos += 1;
            let re = p.comparison()?;
            let matching = Expr::Match {
                text: Box::new(left),
                re: Box::new(re),
                negate,
            };
            Ok((matching, true))
        })
    }

    fn comparison(&mut self) -> Result<Expr> {
        let left = self.concat()?;
        let op = match self.peek() {
            Some(Tok::Lt) => BinOp::Lt,
            Some(Tok::Le) => BinOp::Le,
            Some(Tok::Gt) => BinOp::Gt,
            Some(Tok::Ge) => BinOp::Ge,
            Some(Tok::Eq) => BinOp::Eq,
            Some(Tok::Ne) => BinOp::Ne,
            _ => return Ok(left),
        };
        self.pos += 1;
        let right = self.concat()?;
        Ok(Expr::Binary(op, Box::new(left), Box::new(right)))
    }

    fn concat(&mut self) -> Result<Expr> {
        let first = self.additive()?;
        if !self.starts_operand() {
            return Ok(first);
        }
        let mut parts = vec![first];
        while self.starts_operand() {
            parts.push(self.additive()?);
        }
        Ok(Expr::Concat(parts))
    }

    /// Whether the next token can begin another concatenated operand. `+` and
    /// `-` cannot: `a -1` is subtraction.
    fn starts_operand(&self) -> bool {
        match self.peek() {
            Some(
                Tok::Num(_)
                | Tok::Str(_)
                | Tok::Func(_)
                | Tok::Dollar
                | Tok::LParen
                | Tok::Not
                | Tok::Incr
                | Tok::Decr,
            ) => true,
            Some(Tok::Ident(name)) => !is_keyword(name),
            _ => false,
        }
    }

    fn arithmetic(
        &mut self,
        ops: &[(Tok, BinOp)],
        operand: fn(&mut Self) -> Result<Expr>,
    ) -> Result<Expr> {
        let first = operand(self)?;
        self.chain(first, |p, left| {
            let Some(&(_, op)) = ops.iter().find(|(tok, _)| p.peek() == Some(tok)) else {
                return Ok((left, false));
            };
            p.pos += 1;
            let right = operand(p)?;
            Ok((Expr::Binary(op, Box::new(left), Box::new(right)), true))
        })
    }

    fn additive(&mut self) -> Result<Expr> {
        const OPS: &[(Tok, BinOp)] = &[(Tok::Plus, BinOp::Add), (Tok::Minus, BinOp::Sub)];
        self.arithmetic(OPS, Self::multiplicative)
    }

    fn multiplicative(&mut self) -> Result<Expr> {
        const OPS: &[(Tok, BinOp)] = &[
            (Tok::Star, BinOp::Mul),
            (Tok::Slash, BinOp::Div),
            (Tok::Percent, BinOp::Mod),
        ];
        self.arithmetic(OPS, Self::unary)
    }

    fn unary(&mut self) -> Result<Expr> {
        let op = match self.peek() {
            Some(Tok::Not) => UnOp::Not,
            Some(Tok::Minus) => UnOp::Neg,
            Some(Tok::Plus) => UnOp::Pos,
            _ => return self.power(),
        };
        self.pos += 1;
        let operand = self.nested(Self::unary)?;
        Ok(Expr::Unary(op, Box::new(operand)))
    }

    fn power(&mut self) -> Result<Expr> {
        let base = self.postfix()?;
        if !self.eat(&Tok::Caret) {
            return Ok(base);
        }
        // Right-associative, and the exponent may carry a sign: `2^-3`.
        let exponent = self.nested(Self::unary)?;
        Ok(Expr::Binary(BinOp::Pow, Box::new(base), Box::new(exponent)))
    }

    fn incr(&self) -> Option<f64> {
        match self.peek() {
            Some(Tok::Incr) => Some(1.0),
            Some(Tok::Decr) => Some(-1.0),
            _ => None,
        }
    }

    fn postfix(&mut self) -> Result<Expr> {
        if let Some(delta) = self.incr() {
            self.pos += 1;
            let lvalue = to_lvalue(self.nested(Self::primary)?)?;
            return Ok(Expr::Incr {
                lvalue,
                delta,
                pre: true,
            });
        }
        let value = self.primary()?;
        let is_lvalue = matches!(value, Expr::Var(_) | Expr::Field(_) | Expr::Index(..));
        match self.incr() {
            Some(delta) if is_lvalue => {
                self.pos += 1;
                Ok(Expr::Incr {
                    lvalue: to_lvalue(value)?,
                    delta,
                    pre: false,
                })
            }
            _ => Ok(value),
        }
    }

    fn primary(&mut self) -> Result<Expr> {
        let Some(tok) = self.peek().cloned() else {
            bail!("awk: unexpected end of program in expression");
        };
        self.pos += 1;
        match tok {
            Tok::Num(n) => Ok(Expr::Num(n)),
            Tok::Str(s) => Ok(Expr::Str(s)),
            Tok::Regex(re) => Ok(Expr::Regex(Rc::new(AwkRegex::new(&re)?))),
            Tok::Dollar => {
                // `$` binds tighter than `++`, so `$i++` increments the field,
                // while `$++i` and `$-1` take a prefixed operand.
                let operand = self.nested(|p| match p.peek() {
                    Some(Tok::Incr | Tok::Decr) => p.postfix(),
                    Some(Tok::Minus | Tok::Plus | Tok::Not) => p.unary(),
                    _ => p.primary(),
                })?;
                Ok(Expr::Field(Box::new(operand)))
            }
            Tok::LParen => {
                let mut list = self.expr_list(&Tok::RParen)?;
                if list.len() == 1 {
                    return Ok(list.remove(0));
                }
                if list.is_empty() || !self.eat_ident("in") {
                    bail!("awk: a parenthesized list must be followed by 'in'");
                }
                Ok(Expr::In(list, self.array_name("array name after 'in'")?))
            }
            Tok::Func(name) => {
                self.pos += 1; // the '(' the lexer saw
                self.call(&name)
            }
            Tok::Ident(name) if name == "getline" => {
                bail!("awk: getline is not supported; se supplies the records")
            }
            Tok::Ident(name) if is_keyword(&name) => {
                bail!("awk: unexpected keyword '{name}' in expression")
            }
            Tok::Ident(name) => {
                if let Some(builtin) = Builtin::from_name(&name) {
                    // Built-ins may have a space before the parenthesis, and
                    // `length` may omit the parentheses entirely.
                    if self.eat(&Tok::LParen) {
                        return self.call(&name);
                    }
                    if builtin == Builtin::Length {
                        return Ok(Expr::Builtin(builtin, Vec::new()));
                    }
                    bail!("awk: expected '(' after {name}");
                }
                if self.eat(&Tok::LBracket) {
                    let array = self.resolve_array(&name)?;
                    return Ok(Expr::Index(array, self.indices()?));
                }
                self.resolve(&name).map(Expr::Var)
            }
            other => bail!("awk: unexpected token {other:?} in expression"),
        }
    }

    /// Finish a call whose opening parenthesis has been consumed.
    fn call(&mut self, name: &str) -> Result<Expr> {
        let Some(builtin) = Builtin::from_name(name) else {
            let args = self.expr_list(&Tok::RParen)?;
            let callee = self.function(name);
            self.calls.push(CallSite {
                caller: self.scope.as_ref().map(|s| s.function),
                callee,
                args: args
                    .iter()
                    .map(|arg| match arg {
                        Expr::Var(var) => Some(*var),
                        _ => None,
                    })
                    .collect(),
            });
            return Ok(Expr::Call(callee, args));
        };
        // `split` names an array, which must not be read as a scalar.
        if builtin == Builtin::Split {
            let text = self.expr()?;
            self.expect(&Tok::Comma, "',' in split()")?;
            let array = self
                .array_name("an array name")
                .map_err(|_| anyhow!("awk: split() 2nd argument must be an array name"))?;
            let mut args = vec![text, Expr::Var(array)];
            if self.eat(&Tok::Comma) {
                args.push(self.expr()?);
            }
            self.expect(&Tok::RParen, "')' after split()")?;
            return Ok(Expr::Builtin(builtin, args));
        }
        let args = self.expr_list(&Tok::RParen)?;
        let (least, most) = builtin.arity();
        if !(least..=most).contains(&args.len()) {
            bail!("awk: wrong number of arguments to {}()", builtin.name());
        }
        if matches!(builtin, Builtin::Sub | Builtin::Gsub) {
            if let Some(target) = args.get(2) {
                to_lvalue(target.clone())
                    .map_err(|_| anyhow!("awk: {name}() 3rd argument must be assignable"))?;
            }
        }
        Ok(Expr::Builtin(builtin, args))
    }
}

fn to_lvalue(e: Expr) -> Result<LValue> {
    match e {
        Expr::Var(var) => Ok(LValue::Var(var)),
        Expr::Field(index) => Ok(LValue::Field(index)),
        Expr::Index(array, indices) => Ok(LValue::Index(array, indices)),
        _ => Err(anyhow!("awk: invalid assignment target")),
    }
}
