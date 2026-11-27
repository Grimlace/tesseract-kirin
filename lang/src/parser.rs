//! Tokens to the syntax tree (design §11.3).
//!
//! A statement is a declaration (`x :: v`, `x := v`, `x: T = v`,
//! `x: T : v`), an assignment (`x = v`), navigation (`> path`, `<<<`), or a
//! pipeline. A pipeline starts with a command call (`name arg --flag`) or an
//! expression, and continues with `| call`. Command arguments are
//! expressions separated by spaces; operators bind tighter than the space,
//! so `where size > 1MB` is one argument.

use crate::ast::*;
use crate::lexer::{Piece, Tok, Token, lex};
use crate::{Error, Span};
use alloc::boxed::Box;
use alloc::format;
use alloc::rc::Rc;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

const KEYWORDS: &[&str] = &["true", "false", "none", "some", "ok", "err", "fn", "if", "else", "not", "and", "or", "record", "nothing", "import", "with"];

/// One expression from `code`, which starts at byte `at` of the whole
/// input (for error positions): the inside of a string's `{...}`.
fn parse_expr_at(code: &str, at: usize) -> Result<Expr, Error> {
    let shift = |e: Error| Error::new(e.message, e.span.start + at..e.span.end + at);
    let mut toks = lex(code).map_err(shift)?;
    for t in &mut toks {
        t.span = t.span.start + at..t.span.end + at;
    }
    let mut p = Parser { toks, pos: 0 };
    let start = p.peek().span.start;
    let e = match p.pipeline()? {
        Pipeline { head: Stage::Expr(e), rest } if rest.is_empty() => e,
        pipe => Expr { kind: ExprKind::Pipeline(Box::new(pipe)), span: p.since(start) },
    };
    if !p.at(&Tok::Eof) {
        return Err(p.error_here("expected `}` after the expression"));
    }
    Ok(e)
}

pub fn parse(src: &str) -> Result<Block, Error> {
    let mut p = Parser { toks: lex(src)?, pos: 0 };
    let block = p.statements(&Tok::Eof)?;
    Ok(block)
}

struct Parser {
    toks: Vec<Token>,
    pos: usize,
}

impl Parser {
    fn peek(&self) -> &Token {
        &self.toks[self.pos.min(self.toks.len() - 1)]
    }

    fn peek_at(&self, n: usize) -> &Token {
        &self.toks[(self.pos + n).min(self.toks.len() - 1)]
    }

    fn bump(&mut self) -> Token {
        let t = self.peek().clone();
        if self.pos < self.toks.len() - 1 {
            self.pos += 1;
        }
        t
    }

    fn at(&self, tok: &Tok) -> bool {
        &self.peek().tok == tok
    }

    fn at_name(&self, name: &str) -> bool {
        matches!(&self.peek().tok, Tok::Name(n) if n == name)
    }

    fn error_here(&self, message: impl Into<String>) -> Error {
        Error::new(message, self.peek().span.clone())
    }

    fn expect(&mut self, tok: Tok, what: &str) -> Result<Token, Error> {
        if self.at(&tok) { Ok(self.bump()) } else { Err(self.error_here(format!("expected {what}"))) }
    }

    fn skip_newlines(&mut self) {
        while self.at(&Tok::Newline) {
            self.bump();
        }
    }

    /// The span from `start` to the end of the last consumed token.
    fn since(&self, start: usize) -> Span {
        let end = self.toks[self.pos.saturating_sub(1)].span.end;
        start..end.max(start)
    }

    // -----------------------------------------------------------------
    // Statements

    fn statements(&mut self, end: &Tok) -> Result<Block, Error> {
        let mut out = Vec::new();
        loop {
            self.skip_newlines();
            if self.at(end) {
                return Ok(out);
            }
            if self.at(&Tok::Eof) {
                return Err(self.error_here("unexpected end of input: is a `}` missing?"));
            }
            out.push(self.statement()?);
            if !(self.at(&Tok::Newline) || self.at(end) || self.at(&Tok::Eof)) {
                return Err(self.error_here("expected the end of the statement (a new line or `;`)"));
            }
        }
    }

    fn statement(&mut self) -> Result<Stmt, Error> {
        let start = self.peek().span.start;
        match self.peek().tok.clone() {
            Tok::Gt => {
                self.bump();
                let to = match self.peek().tok.clone() {
                    Tok::Path(p) => {
                        let span = self.bump().span;
                        Expr { kind: ExprKind::Path(p), span }
                    }
                    // `> documents`: a bare word is a relative path here.
                    Tok::Name(n) => {
                        let span = self.bump().span;
                        Expr { kind: ExprKind::Path(n), span }
                    }
                    Tok::LParen | Tok::Str(_) => self.primary()?,
                    _ => return Err(self.error_here("expected a path after `>`")),
                };
                Ok(Stmt::Nav { to: Nav::Into(to), span: self.since(start) })
            }
            Tok::Name(n) if n == "import" => {
                self.bump();
                let name = match self.peek().tok.clone() {
                    Tok::Name(n) if !KEYWORDS.contains(&n.as_str()) => {
                        self.bump();
                        Some(n)
                    }
                    _ => None,
                };
                let Tok::Str(spec) = self.peek().tok.clone() else {
                    return Err(self.error_here("expected what to import, in quotes: `import \"./file.kirin\"` or `import \"kirin:files\"`"));
                };
                self.bump();
                Ok(Stmt::Import { name, spec, span: self.since(start) })
            }
            Tok::Lt => {
                let mut levels = 0;
                while self.at(&Tok::Lt) {
                    self.bump();
                    levels += 1;
                }
                Ok(Stmt::Nav { to: Nav::Up(levels), span: self.since(start) })
            }
            Tok::Name(name) if !KEYWORDS.contains(&name.as_str()) => {
                let next = self.peek_at(1).tok.clone();
                if let Some((left, right)) = name.split_once(':') {
                    if matches!(next, Tok::Eq | Tok::Colon | Tok::ColonEq | Tok::ColonColon) {
                        return Err(Error::new(
                            format!("put a space after the colon: `{left}: {right} ...` (`{name}` reads as a command name)"),
                            self.peek().span.clone(),
                        ));
                    }
                }
                match next {
                    Tok::ColonColon | Tok::ColonEq => {
                        self.bump();
                        let mutable = self.bump().tok == Tok::ColonEq;
                        self.skip_newlines();
                        let value = self.pipeline_value()?;
                        Ok(Stmt::Decl { name, ty: None, mutable, value, span: self.since(start) })
                    }
                    Tok::Colon => {
                        self.bump();
                        self.bump();
                        let ty = self.type_expr()?;
                        let mutable = match self.peek().tok {
                            Tok::Eq => true,
                            Tok::Colon => false,
                            _ => {
                                return Err(self.error_here(format!(
                                    "expected `=` (mutable) or `:` (constant) after the type: every declaration has a value, e.g. `{name}: {ty} = ...`"
                                )));
                            }
                        };
                        self.bump();
                        self.skip_newlines();
                        let value = self.pipeline_value()?;
                        Ok(Stmt::Decl { name, ty: Some(ty), mutable, value, span: self.since(start) })
                    }
                    Tok::Eq => {
                        self.bump();
                        self.bump();
                        self.skip_newlines();
                        let value = self.pipeline_value()?;
                        Ok(Stmt::Assign { name, value, span: self.since(start) })
                    }
                    _ => Ok(Stmt::Pipeline(self.pipeline()?)),
                }
            }
            _ => Ok(Stmt::Pipeline(self.pipeline()?)),
        }
    }

    /// Whether the token after a leading name makes the statement an
    /// expression (`x + 1`, `x.field`) rather than a command call.
    fn continues_expression(&self) -> bool {
        let next = self.peek_at(1);
        (next.tok == Tok::Dot && !next.space_before) || self.binop_at(1).is_some()
    }

    /// The right side of a declaration or assignment: a whole pipeline,
    /// so `files := list /home | where size > 1MB` works.
    fn pipeline_value(&mut self) -> Result<Expr, Error> {
        let start = self.peek().span.start;
        Ok(match self.pipeline()? {
            Pipeline { head: Stage::Expr(e), rest } if rest.is_empty() => e,
            p => Expr { kind: ExprKind::Pipeline(Box::new(p)), span: self.since(start) },
        })
    }

    fn pipeline(&mut self) -> Result<Pipeline, Error> {
        let head = match &self.peek().tok {
            Tok::Name(n) if !KEYWORDS.contains(&n.as_str()) && !self.continues_expression() => Stage::Call(self.call()?),
            _ => Stage::Expr(self.expr()?),
        };
        let mut rest = Vec::new();
        while self.at(&Tok::Pipe) {
            self.bump();
            self.skip_newlines();
            match &self.peek().tok {
                Tok::Name(n) if !KEYWORDS.contains(&n.as_str()) => rest.push(self.call()?),
                _ => return Err(self.error_here("expected a command after `|`")),
            }
        }
        Ok(Pipeline { head, rest })
    }

    fn call(&mut self) -> Result<Call, Error> {
        let start = self.peek().span.start;
        let Tok::Name(name) = self.bump().tok else { unreachable!("callers check for a name") };
        let mut args = Vec::new();
        let mut named = Vec::new();
        let mut flags = Vec::new();
        loop {
            match &self.peek().tok {
                Tok::Pipe | Tok::Newline | Tok::Eof | Tok::RParen | Tok::RBrace | Tok::RBracket | Tok::Comma => break,
                Tok::Flag(f) => {
                    flags.push(f.clone());
                    self.bump();
                }
                // `opt: "-O3"`: a named argument.
                Tok::Name(n) if self.peek_at(1).tok == Tok::Colon && !KEYWORDS.contains(&n.as_str()) => {
                    let n = n.clone();
                    self.bump();
                    self.bump();
                    named.push((n, self.expr()?));
                }
                _ => args.push(self.expr()?),
            }
        }
        Ok(Call { name, args, named, flags, span: self.since(start) })
    }

    // -----------------------------------------------------------------
    // Expressions

    /// The binary operator at token `n` ahead, with its precedence.
    fn binop_at(&self, n: usize) -> Option<(BinOp, u8)> {
        let t = self.peek_at(n);
        Some(match &t.tok {
            Tok::Name(s) if s == "with" => (BinOp::With, 3),
            Tok::Name(s) if s == "or" => (BinOp::Or, 1),
            Tok::Name(s) if s == "and" => (BinOp::And, 2),
            Tok::EqEq => (BinOp::Eq, 4),
            Tok::NotEq => (BinOp::Ne, 4),
            Tok::Lt => (BinOp::Lt, 4),
            Tok::Le => (BinOp::Le, 4),
            Tok::Gt => (BinOp::Gt, 4),
            Tok::Ge => (BinOp::Ge, 4),
            Tok::Plus => (BinOp::Add, 5),
            // `a - b` and `a-b`... is a name; `f -1` passes a negative
            // number: binary only with the same spacing on both sides.
            Tok::Minus if t.space_before == self.peek_at(n + 1).space_before => (BinOp::Sub, 5),
            Tok::Star => (BinOp::Mul, 6),
            Tok::Slash => (BinOp::Div, 6),
            Tok::Percent => (BinOp::Rem, 6),
            _ => return None,
        })
    }

    pub fn expr(&mut self) -> Result<Expr, Error> {
        self.binary(1)
    }

    fn binary(&mut self, min: u8) -> Result<Expr, Error> {
        let start = self.peek().span.start;
        let mut lhs = if min <= 3 && self.at_name("not") {
            self.bump();
            let operand = self.binary(3)?;
            Expr { kind: ExprKind::Unary(UnOp::Not, Box::new(operand)), span: self.since(start) }
        } else {
            self.unary()?
        };
        while let Some((op, prec)) = self.binop_at(0) {
            if prec < min {
                break;
            }
            self.bump();
            self.skip_newlines();
            // Comparisons don't chain: `a < b < c` is an error.
            let rhs = self.binary(prec + 1)?;
            if prec == 4 && self.binop_at(0).is_some_and(|(_, p)| p == 4) {
                return Err(self.error_here("comparisons don't chain; combine them with `and`"));
            }
            lhs = Expr { kind: ExprKind::Binary(op, Box::new(lhs), Box::new(rhs)), span: self.since(start) };
        }
        Ok(lhs)
    }

    fn unary(&mut self) -> Result<Expr, Error> {
        let start = self.peek().span.start;
        if self.at(&Tok::Minus) {
            self.bump();
            let operand = self.unary()?;
            return Ok(Expr { kind: ExprKind::Unary(UnOp::Neg, Box::new(operand)), span: self.since(start) });
        }
        let mut e = self.primary()?;
        loop {
            if self.at(&Tok::Dot) {
                self.bump();
                let Tok::Name(fields) = self.bump().tok else { return Err(Error::new("expected a field name after `.`", self.since(start))) };
                // `$e.a.b`: the lexer reads `a.b` as one word.
                for field in fields.split('.') {
                    e = Expr { kind: ExprKind::Field(Box::new(e), field.into()), span: self.since(start) };
                }
            } else if self.at(&Tok::LParen) && !self.peek().space_before && matches!(e.kind, ExprKind::Var(_) | ExprKind::Field(..) | ExprKind::Apply(..)) {
                // `$f(1, opt: "-O3")`: a call, glued to the function.
                self.bump();
                let (mut args, mut named) = (Vec::new(), Vec::new());
                loop {
                    self.skip_newlines();
                    if self.at(&Tok::RParen) {
                        break;
                    }
                    match self.peek().tok.clone() {
                        Tok::Name(n) if self.peek_at(1).tok == Tok::Colon => {
                            self.bump();
                            self.bump();
                            self.skip_newlines();
                            named.push((n, self.expr()?));
                        }
                        _ => args.push(self.expr()?),
                    }
                    self.skip_newlines();
                    if !self.at(&Tok::RParen) {
                        self.expect(Tok::Comma, "`,` or `)`")?;
                    }
                }
                self.bump();
                e = Expr { kind: ExprKind::Apply(Box::new(e), args, named), span: self.since(start) };
            } else {
                break;
            }
        }
        Ok(e)
    }

    fn primary(&mut self) -> Result<Expr, Error> {
        let start = self.peek().span.start;
        let lit = |p: &mut Self, kind| {
            p.bump();
            Ok(Expr { kind, span: p.since(start) })
        };
        match self.peek().tok.clone() {
            Tok::Int(v) => lit(self, ExprKind::Int(v)),
            Tok::Float(v) => lit(self, ExprKind::Float(v)),
            Tok::Size(v) => lit(self, ExprKind::Size(v)),
            Tok::Duration(v) => lit(self, ExprKind::Duration(v)),
            Tok::Str(s) => lit(self, ExprKind::Str(s)),
            Tok::Var(v) => lit(self, ExprKind::Var(v)),
            Tok::VarPath(v, rest) => lit(self, ExprKind::VarPath(v, rest)),
            Tok::Interp(pieces) => {
                let mut parts = Vec::new();
                for piece in pieces {
                    match piece {
                        Piece::Text(t) => parts.push(Part::Text(t)),
                        Piece::Code(code, at) => parts.push(Part::Code(parse_expr_at(&code, at)?)),
                    }
                }
                lit(self, ExprKind::Interp(parts))
            }
            Tok::Path(p) => lit(self, ExprKind::Path(p)),
            Tok::Case(c) => lit(self, ExprKind::Case(c)),
            Tok::Name(n) => match n.as_str() {
                "true" => lit(self, ExprKind::Bool(true)),
                "false" => lit(self, ExprKind::Bool(false)),
                "nothing" => lit(self, ExprKind::Nothing),
                "none" => lit(self, ExprKind::Variant(n, None)),
                "some" | "ok" | "err" => {
                    self.bump();
                    let payload = if self.at(&Tok::LParen) && !self.peek().space_before {
                        self.bump();
                        let inner = self.expr()?;
                        self.expect(Tok::RParen, "`)`")?;
                        Some(Box::new(inner))
                    } else if n == "some" {
                        return Err(self.error_here("`some` needs a value: `some(x)`"));
                    } else {
                        None
                    };
                    Ok(Expr { kind: ExprKind::Variant(n, payload), span: self.since(start) })
                }
                "fn" => self.function(),
                "if" => self.if_expr(),
                "record" => {
                    let ty = self.type_expr()?;
                    Ok(Expr { kind: ExprKind::Type(ty), span: self.since(start) })
                }
                _ if n.contains(':') => Err(self.error_here(format!(
                    "`{n}` is a command; commands start a statement or follow `|` (wrap it in `( )` to use its value)"
                ))),
                _ => lit(self, ExprKind::Word(n)),
            },
            Tok::LParen => {
                self.bump();
                self.skip_newlines();
                if self.at(&Tok::RParen) {
                    self.bump();
                    return Ok(Expr { kind: ExprKind::Nothing, span: self.since(start) });
                }
                let pipeline = self.pipeline()?;
                self.skip_newlines();
                self.expect(Tok::RParen, "`)`")?;
                let span = self.since(start);
                Ok(match pipeline {
                    Pipeline { head: Stage::Expr(e), rest } if rest.is_empty() => e,
                    p => Expr { kind: ExprKind::Pipeline(Box::new(p)), span },
                })
            }
            Tok::LBracket => {
                self.bump();
                let mut items = Vec::new();
                loop {
                    self.skip_newlines();
                    if self.at(&Tok::RBracket) {
                        break;
                    }
                    items.push(self.expr()?);
                    self.skip_newlines();
                    if !self.at(&Tok::RBracket) {
                        self.expect(Tok::Comma, "`,` or `]`")?;
                    }
                }
                self.bump();
                Ok(Expr { kind: ExprKind::List(items), span: self.since(start) })
            }
            Tok::LBrace => self.brace(),
            Tok::Eof | Tok::Newline => Err(self.error_here("expected a value")),
            _ => Err(self.error_here("expected a value")),
        }
    }

    /// `{ ... }`: a record, a closure `{ |x| ... }`, or a closure with no
    /// parameters.
    fn brace(&mut self) -> Result<Expr, Error> {
        let start = self.peek().span.start;
        let mut i = 1;
        while self.peek_at(i).tok == Tok::Newline {
            i += 1;
        }
        let first = self.peek_at(i).tok.clone();
        let second = self.peek_at(i + 1).tok.clone();
        match (&first, &second) {
            (Tok::RBrace, _) => {
                self.bump();
                self.skip_newlines();
                self.bump();
                Ok(Expr { kind: ExprKind::Record(Vec::new()), span: self.since(start) })
            }
            (Tok::Name(_) | Tok::Str(_), Tok::Colon) => self.record(),
            (Tok::Name(n), _) if n.contains(':') => {
                let (k, v) = n.split_once(':').expect("checked");
                Err(Error::new(format!("put a space after the colon: `{k}: {v}`"), self.peek_at(i).span.clone()))
            }
            (Tok::Pipe, _) => {
                self.bump();
                self.skip_newlines();
                self.bump(); // `|`
                let mut params = Vec::new();
                while !self.at(&Tok::Pipe) {
                    params.push(self.param()?);
                    if !self.at(&Tok::Pipe) {
                        self.expect(Tok::Comma, "`,` or `|`")?;
                    }
                }
                self.bump();
                let body = self.statements(&Tok::RBrace)?;
                self.bump();
                Ok(Expr { kind: ExprKind::Closure(Rc::new(Closure { params, ret: None, body })), span: self.since(start) })
            }
            _ => {
                let body = self.block()?;
                Ok(Expr { kind: ExprKind::Closure(Rc::new(Closure { params: Vec::new(), ret: None, body })), span: self.since(start) })
            }
        }
    }

    fn record(&mut self) -> Result<Expr, Error> {
        let start = self.peek().span.start;
        self.bump();
        let mut fields: Vec<(String, Expr)> = Vec::new();
        loop {
            self.skip_newlines();
            if self.at(&Tok::RBrace) {
                break;
            }
            let key = match self.bump().tok {
                Tok::Name(n) | Tok::Str(n) => n,
                _ => return Err(Error::new("expected a field name", self.since(start))),
            };
            if fields.iter().any(|(k, _)| *k == key) {
                return Err(Error::new(format!("field `{key}` given twice"), self.since(start)));
            }
            self.expect(Tok::Colon, "`:` after the field name")?;
            self.skip_newlines();
            fields.push((key, self.expr()?));
            if self.at(&Tok::Comma) {
                self.bump();
            } else if !self.at(&Tok::Newline) && !self.at(&Tok::RBrace) {
                return Err(self.error_here("expected `,` or `}`"));
            }
        }
        self.bump();
        Ok(Expr { kind: ExprKind::Record(fields), span: self.since(start) })
    }

    fn block(&mut self) -> Result<Block, Error> {
        self.expect(Tok::LBrace, "`{`")?;
        let body = self.statements(&Tok::RBrace)?;
        self.bump();
        Ok(body)
    }

    fn param(&mut self) -> Result<Param, Error> {
        let Tok::Name(name) = self.bump().tok else { return Err(Error::new("expected a parameter name", self.since(self.peek().span.start))) };
        let ty = if self.at(&Tok::Colon) {
            self.bump();
            Some(self.type_expr()?)
        } else {
            None
        };
        let default = if self.at(&Tok::Eq) {
            self.bump();
            Some(self.expr()?)
        } else {
            None
        };
        Ok(Param { name, ty, default })
    }

    fn function(&mut self) -> Result<Expr, Error> {
        let start = self.peek().span.start;
        self.bump(); // fn
        self.expect(Tok::LParen, "`(` after `fn`")?;
        let mut params = Vec::new();
        loop {
            // Parameters may go one per line, with a trailing comma.
            self.skip_newlines();
            if self.at(&Tok::RParen) {
                break;
            }
            params.push(self.param()?);
            self.skip_newlines();
            if !self.at(&Tok::RParen) {
                self.expect(Tok::Comma, "`,` or `)`")?;
            }
        }
        self.bump();
        let ret = if self.at(&Tok::Arrow) {
            self.bump();
            Some(self.type_expr()?)
        } else {
            None
        };
        let body = self.block()?;
        Ok(Expr { kind: ExprKind::Closure(Rc::new(Closure { params, ret, body })), span: self.since(start) })
    }

    fn if_expr(&mut self) -> Result<Expr, Error> {
        let start = self.peek().span.start;
        self.bump(); // if
        let cond = self.expr()?;
        let then = self.block()?;
        // `else` may start the next line.
        let mut i = 0;
        while self.peek_at(i).tok == Tok::Newline {
            i += 1;
        }
        let otherwise = if matches!(&self.peek_at(i).tok, Tok::Name(n) if n == "else") {
            self.skip_newlines();
            self.bump();
            if self.at_name("if") {
                Some(Box::new(self.if_expr()?))
            } else {
                let s = self.peek().span.start;
                let body = self.block()?;
                Some(Box::new(Expr { kind: ExprKind::Block(body), span: self.since(s) }))
            }
        } else {
            None
        };
        Ok(Expr { kind: ExprKind::If { cond: Box::new(cond), then, otherwise }, span: self.since(start) })
    }

    fn type_expr(&mut self) -> Result<TypeExpr, Error> {
        let Tok::Name(name) = self.peek().tok.clone() else { return Err(self.error_here("expected a type")) };
        self.bump();
        if name == "record" {
            self.expect(Tok::LBrace, "`{` after `record`")?;
            let mut fields = Vec::new();
            loop {
                self.skip_newlines();
                if self.at(&Tok::RBrace) {
                    break;
                }
                let Tok::Name(field) = self.bump().tok else { return Err(self.error_here("expected a field name")) };
                self.expect(Tok::Colon, "`:` after the field name")?;
                fields.push((field, self.type_expr()?));
                if self.at(&Tok::Comma) {
                    self.bump();
                }
            }
            self.bump();
            return Ok(TypeExpr::Record(fields));
        }
        if self.at(&Tok::Lt) && !self.peek().space_before {
            self.bump();
            let mut args = Vec::new();
            loop {
                args.push(self.type_expr()?);
                if self.at(&Tok::Comma) {
                    self.bump();
                } else {
                    break;
                }
            }
            self.expect(Tok::Gt, "`>` to close the type")?;
            return Ok(TypeExpr::Generic(name, args));
        }
        Ok(TypeExpr::Name(name.to_string()))
    }
}
