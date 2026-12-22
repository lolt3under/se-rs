//! Statement execution and printing.

use super::*;
use crate::awk::printf::sprintf;
use std::sync::atomic::Ordering;

impl Interp {
    // -- statements ----------------------------------------------------------

    pub(super) fn step(&mut self) -> Result<()> {
        self.spend(1)
    }

    pub(super) fn spend(&mut self, steps: u64) -> Result<()> {
        self.steps_left = self.steps_left.saturating_sub(steps);
        if self.steps_left == 0 {
            bail!("awk: step limit reached");
        }
        if let Some(interrupt) = &self.interrupt {
            if interrupt.load(Ordering::Relaxed) {
                bail!("awk: interrupted");
            }
        }
        Ok(())
    }

    /// Account for a string of `len` bytes that the program just built.
    pub(super) fn built(&mut self, len: usize) -> Result<()> {
        if len > MAX_STRING {
            bail!("awk: string is longer than {MAX_STRING} bytes");
        }
        self.spend(len as u64 / 64)
    }

    pub(super) fn exec_all(&mut self, stmts: &[Stmt], out: &Output) -> Result<Flow> {
        for stmt in stmts {
            match self.exec(stmt, out)? {
                Flow::Normal => {}
                flow => return Ok(flow),
            }
        }
        Ok(Flow::Normal)
    }

    /// Run a loop body. `Some` means leave the loop with that flow.
    pub(super) fn iterate(&mut self, body: &Stmt, out: &Output) -> Result<Option<Flow>> {
        self.step()?;
        Ok(match self.exec(body, out)? {
            Flow::Normal | Flow::Continue => None,
            Flow::Break => Some(Flow::Normal),
            flow => Some(flow),
        })
    }

    pub(super) fn exec(&mut self, stmt: &Stmt, out: &Output) -> Result<Flow> {
        self.step()?;
        match stmt {
            Stmt::Block(stmts) => return self.exec_all(stmts, out),
            Stmt::Expr(e) => self.discard(e, out)?,
            Stmt::Print(args) => {
                let mut line = std::mem::take(&mut self.line);
                line.clear();
                self.print_line(args, &mut line, out)?;
                out.bytes(&line);
                self.line = line;
            }
            Stmt::Printf(args) => {
                let text = self.format(args, out)?;
                out.bytes(&text);
            }
            Stmt::If(cond, then, otherwise) => {
                if self.truthy(cond, out)? {
                    return self.exec(then, out);
                } else if let Some(otherwise) = otherwise {
                    return self.exec(otherwise, out);
                }
            }
            Stmt::While(cond, body) => {
                while self.truthy(cond, out)? {
                    if let Some(flow) = self.iterate(body, out)? {
                        return Ok(flow);
                    }
                }
            }
            Stmt::DoWhile(body, cond) => loop {
                if let Some(flow) = self.iterate(body, out)? {
                    return Ok(flow);
                }
                if !self.truthy(cond, out)? {
                    break;
                }
            },
            Stmt::For {
                init,
                cond,
                post,
                body,
            } => {
                if let Some(init) = init {
                    self.exec(init, out)?;
                }
                loop {
                    if let Some(cond) = cond {
                        if !self.truthy(cond, out)? {
                            break;
                        }
                    }
                    if let Some(flow) = self.iterate(body, out)? {
                        return Ok(flow);
                    }
                    if let Some(post) = post {
                        self.exec(post, out)?;
                    }
                }
            }
            Stmt::ForIn { var, array, body } => {
                let array = self.array(*array)?;
                let place = self.place(var, out)?;
                for key in self.arrays[array].keys() {
                    // Elements deleted by the body are not visited.
                    if !self.arrays[array].entries.contains_key(&key) {
                        continue;
                    }
                    self.store(&place, Value::Input(Rc::from(key)))?;
                    if let Some(flow) = self.iterate(body, out)? {
                        return Ok(flow);
                    }
                }
            }
            Stmt::Delete { array, indices } => {
                let array = self.array(*array)?;
                if indices.is_empty() {
                    self.arrays[array] = Array::default();
                } else {
                    self.with_key(indices, out, |ip, key| ip.arrays[array].entries.remove(key))?;
                }
            }
            Stmt::Break => return Ok(Flow::Break),
            Stmt::Continue => return Ok(Flow::Continue),
            Stmt::Next => return Ok(Flow::Next),
            Stmt::Exit(status) => {
                if let Some(status) = status {
                    let status = self.num(status, out)?;
                    self.exit_status = Some(status as i64 as i32 & 0xff);
                }
                return Ok(Flow::Exit);
            }
            Stmt::Return(value) => {
                return Ok(Flow::Return(match value {
                    Some(e) => self.eval(e, out)?,
                    None => Value::Uninit,
                }));
            }
        }
        Ok(Flow::Normal)
    }

    /// Evaluate for side effects. Skips building a result that is not wanted.
    pub(super) fn discard(&mut self, e: &Expr, out: &Output) -> Result<()> {
        match e {
            Expr::Update(..) | Expr::Incr { .. } => self.num(e, out).map(drop),
            _ => self.eval(e, out).map(drop),
        }
    }

    pub(super) fn print_line(
        &mut self,
        args: &[Expr],
        line: &mut Vec<u8>,
        out: &Output,
    ) -> Result<()> {
        if args.is_empty() {
            self.rebuild();
            line.extend_from_slice(&self.record.text);
        }
        for (i, arg) in args.iter().enumerate() {
            if i > 0 {
                line.extend_from_slice(&self.specials.ofs);
            }
            // Only a printed number uses OFMT; numbers inside a concatenation
            // are converted with CONVFMT.
            match arg {
                Expr::Concat(_) | Expr::Str(_) | Expr::Field(_) => self.append(arg, line, out)?,
                _ => {
                    let value = self.eval(arg, out)?;
                    value.append(&self.specials.ofmt, line);
                }
            }
        }
        line.extend_from_slice(&self.specials.ors);
        Ok(())
    }

    pub(super) fn format(&mut self, args: &[Expr], out: &Output) -> Result<Vec<u8>> {
        let format = self.text(&args[0], out)?;
        let mut values = Vec::with_capacity(args.len() - 1);
        for arg in &args[1..] {
            values.push(self.eval(arg, out)?);
        }
        let mut text = Vec::new();
        sprintf(&format, &values, &self.specials.convfmt, &mut text)?;
        self.built(text.len())?;
        Ok(text)
    }
}
