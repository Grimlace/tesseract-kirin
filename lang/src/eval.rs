//! The evaluator.
//!
//! Names resolve through scopes: block scopes inside the global one.
//! Closures capture the non-global names visible where they're made (by
//! value) and see globals live, so top-level functions can call themselves.
//!
//! A command call `name args` runs, in order: a closure bound to `name`, a
//! built-in (`where`, `each`, ...), or a host command (everything that
//! touches the system: `list`, protocol methods). Short forms (`lt`) expand
//! first (design §11.2).

use crate::ast::*;
use crate::short;
use crate::value::{ClosureValue, Value};
use crate::{Error, Span};
use alloc::boxed::Box;
use alloc::format;
use alloc::rc::Rc;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::cmp::Ordering;

/// Where to move (`> path`, `<<<`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Navigation<'a> {
    Into(&'a str),
    Up(u32),
}

/// Everything outside the language: the system's commands and the current
/// directory.
/// What kind of value a command's argument is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArgKind {
    /// A path: a word, a string or a path literal.
    Path,
    /// Text: a word or a string.
    Text,
    Any,
}

/// One argument a command declares.
#[derive(Clone, Copy, Debug)]
pub struct Arg {
    pub name: &'static str,
    pub kind: ArgKind,
    pub optional: bool,
}

impl Arg {
    pub const fn path(name: &'static str) -> Arg {
        Arg { name, kind: ArgKind::Path, optional: false }
    }
    pub const fn text(name: &'static str) -> Arg {
        Arg { name, kind: ArgKind::Text, optional: false }
    }
    pub const fn any(name: &'static str) -> Arg {
        Arg { name, kind: ArgKind::Any, optional: false }
    }
    pub const fn optional(self) -> Arg {
        Arg { optional: true, ..self }
    }
}

pub trait Host {
    /// Run command `name` (short forms already expanded) with the
    /// pipeline's `input`. `None` if there's no such command.
    fn command(&mut self, name: &str, input: Value, args: Vec<Value>, flags: &[String]) -> Option<core::result::Result<Value, String>>;

    fn navigate(&mut self, to: Navigation) -> core::result::Result<(), String>;

    /// The value of an import: a file (`"./x.kirin"`, relative to the
    /// importing file) or a module of the standard library (`"kirin:x"`).
    fn import(&mut self, spec: &str) -> core::result::Result<Value, String> {
        Err(alloc::format!("can't import `{spec}` here"))
    }

    /// The arguments command `name` takes, if it declares them: they're
    /// checked before it runs, and words become paths where paths go.
    fn signature(&self, name: &str) -> Option<Vec<Arg>> {
        let _ = name;
        None
    }

    /// Whether `name` is one of the host's commands (for error hints).
    fn is_command(&self, name: &str) -> bool {
        let _ = name;
        false
    }
}

struct Binding {
    value: Value,
    mutable: bool,
    ty: Option<TypeExpr>,
}

type Scope = Vec<(String, Binding)>;

type Result<T> = core::result::Result<T, Error>;

pub struct Interpreter<H: Host> {
    pub host: H,
    /// `scopes[0]` is the global scope.
    scopes: Vec<Scope>,
    /// What's being run.
    source: Option<Rc<crate::Source>>,
}

const BUILTINS: &[&str] = &["where", "sort-by", "each", "first", "last", "length", "reverse", "fail", "join", "replace", "starts-with", "ends-with"];

impl<H: Host> Interpreter<H> {
    pub fn new(host: H) -> Self {
        Interpreter { host, scopes: vec![Vec::new()], source: None }
    }

    /// Parse and run `src`; the value of the last statement.
    pub fn run(&mut self, src: &str) -> Result<Value> {
        self.run_named("input", src)
    }

    /// Run `src`, known as `name` in errors that surface elsewhere (a file
    /// path, for imports).
    pub fn run_named(&mut self, name: &str, src: &str) -> Result<Value> {
        self.source = Some(Rc::new(crate::Source { name: name.into(), text: src.into() }));
        let program = crate::parser::parse(src)?;
        let mut last = Value::Nothing;
        for stmt in &program {
            last = self.stmt(stmt)?;
        }
        Ok(last)
    }

    /// A global's value.
    pub fn global(&self, name: &str) -> Option<&Value> {
        self.scopes[0].iter().rev().find(|(n, _)| n == name).map(|(_, b)| &b.value)
    }

    // -----------------------------------------------------------------
    // Names

    fn lookup(&self, name: &str) -> Option<&Binding> {
        self.scopes.iter().rev().flat_map(|s| s.iter().rev()).find(|(n, _)| n == name).map(|(_, b)| b)
    }

    fn lookup_mut(&mut self, name: &str) -> Option<&mut Binding> {
        self.scopes.iter_mut().rev().flat_map(|s| s.iter_mut().rev()).find(|(n, _)| n == name).map(|(_, b)| b)
    }

    fn declare(&mut self, name: &str, binding: Binding, span: &Span) -> Result<()> {
        let scope = self.scopes.last_mut().expect("there is always a global scope");
        if scope.iter().any(|(n, _)| n == name) {
            return Err(Error::new(format!("`{name}` is already declared here; assign with `{name} = ...` if it's mutable"), span.clone()));
        }
        scope.push((name.to_string(), binding));
        Ok(())
    }

    fn scoped<T>(&mut self, scope: Scope, f: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        self.scopes.push(scope);
        let result = f(self);
        self.scopes.pop();
        result
    }

    // -----------------------------------------------------------------
    // Statements

    fn stmt(&mut self, stmt: &Stmt) -> Result<Value> {
        match stmt {
            Stmt::Decl { name, ty, mutable, value, span } => {
                let mut v = self.expr(value)?;
                if let Some(ty) = ty {
                    v = self.check(v, ty).map_err(|m| Error::new(format!("`{name}`: {m}"), span.clone()))?;
                }
                self.declare(name, Binding { value: v, mutable: *mutable, ty: ty.clone() }, span)?;
                Ok(Value::Nothing)
            }
            Stmt::Assign { name, value, span } => {
                let v = self.expr(value)?;
                let Some(binding) = self.lookup(name) else {
                    return Err(Error::new(format!("`{name}` isn't declared; declare it with `{name} := ...`"), span.clone()));
                };
                if !binding.mutable {
                    return Err(Error::new(format!("`{name}` is a constant (declared with `::` or `: T :`)"), span.clone()));
                }
                let v = match binding.ty.clone() {
                    Some(ty) => self.check(v, &ty).map_err(|m| Error::new(format!("`{name}`: {m}"), span.clone()))?,
                    None => v,
                };
                self.lookup_mut(name).expect("found above").value = v;
                Ok(Value::Nothing)
            }
            Stmt::Nav { to, span } => {
                let result = match to {
                    Nav::Up(n) => self.host.navigate(Navigation::Up(*n)),
                    Nav::Into(e) => match self.expr(e)? {
                        Value::Path(p) | Value::Str(p) => self.host.navigate(Navigation::Into(&p)),
                        v => return Err(Error::new(format!("`>` needs a path, got a {}", v.kind()), span.clone())),
                    },
                };
                result.map_err(|m| Error::new(m, span.clone()))?;
                Ok(Value::Nothing)
            }
            Stmt::Import { name, spec, span } => {
                let value = self.host.import(spec).map_err(|m| Error::new(m, span.clone()))?;
                let name = match name {
                    Some(n) => n.clone(),
                    None => import_name(spec),
                };
                self.declare(&name, Binding { value, mutable: false, ty: None }, span)?;
                Ok(Value::Nothing)
            }
            Stmt::Pipeline(p) => self.pipeline(p),
        }
    }

    fn pipeline(&mut self, p: &Pipeline) -> Result<Value> {
        let mut value = match &p.head {
            Stage::Expr(e) => self.expr(e)?,
            Stage::Call(c) => self.call(c, Value::Nothing)?,
        };
        for c in &p.rest {
            value = self.call(c, value)?;
        }
        Ok(value)
    }

    fn block(&mut self, body: &Block) -> Result<Value> {
        self.scoped(Vec::new(), |me| {
            let mut last = Value::Nothing;
            for s in body {
                last = me.stmt(s)?;
            }
            Ok(last)
        })
    }

    // -----------------------------------------------------------------
    // Calls

    fn call(&mut self, c: &Call, input: Value) -> Result<Value> {
        let err = |m: String| Error::new(m, c.span.clone());
        if !c.name.contains(':') {
            if let Some(binding) = self.lookup(&c.name) {
                let value = binding.value.clone();
                return match value {
                    Value::Closure(closure) => {
                        let mut args = Vec::new();
                        if !matches!(input, Value::Nothing) {
                            args.push(input);
                        }
                        for a in &c.args {
                            args.push(self.expr(a)?);
                        }
                        let mut named = Vec::new();
                        for (n, a) in &c.named {
                            named.push((n.clone(), self.expr(a)?));
                        }
                        self.call_with(&closure, args, named, &c.span)
                    }
                    v if c.args.is_empty() && c.flags.is_empty() && matches!(input, Value::Nothing) => Ok(v),
                    v => Err(err(format!("`{}` is a {}, not a command", c.name, v.kind()))),
                };
            }
        }
        let expanded = short::expand(&c.name);
        let name = expanded.as_deref().unwrap_or(&c.name);
        if BUILTINS.contains(&name) {
            return self.builtin(name, c, input);
        }
        if let Some((n, _)) = c.named.first() {
            return Err(err(format!("`{name}` is a command, not a function: it takes no named arguments (`{n}:`)")));
        }
        // A function whose parameters all have defaults, piped into a
        // command, is called first: `$doom | pkg:install os`.
        let input = match input {
            Value::Closure(f) if f.code.params.iter().all(|p| p.default.is_some()) => self.call_with(&f, Vec::new(), Vec::new(), &c.span)?,
            other => other,
        };
        let mut args = Vec::with_capacity(c.args.len());
        for a in &c.args {
            args.push(self.expr(a)?);
        }
        // Commands that declare their arguments get them checked, and
        // words and strings where a path is expected become paths.
        if let Some(sig) = self.host.signature(name) {
            let required = sig.iter().filter(|a| !a.optional).count();
            if args.len() < required || args.len() > sig.len() {
                let usage: Vec<String> = sig.iter().map(|a| if a.optional { format!("[{}]", a.name) } else { a.name.to_string() }).collect();
                return Err(err(format!("`{name}` takes {}: {name} {}", if sig.len() == 1 { "one argument".into() } else { format!("{required} to {} arguments", sig.len()) }, usage.join(" "))));
            }
            for (a, spec) in args.iter_mut().zip(&sig) {
                match (spec.kind, &*a) {
                    (ArgKind::Path, Value::Str(s)) => *a = Value::Path(s.clone()),
                    (ArgKind::Path, Value::Path(_)) | (ArgKind::Any, _) => {}
                    (ArgKind::Text, Value::Str(_) | Value::Path(_)) => {}
                    (kind, v) => {
                        let want = if kind == ArgKind::Path { "a path" } else { "text" };
                        return Err(err(format!("`{name}`: `{}` must be {want}, not a {}", spec.name, v.kind())));
                    }
                }
            }
        }
        match self.host.command(name, input, args, &c.flags) {
            Some(result) => result.map_err(err),
            None => Err(err(format!("unknown command `{}`", c.name))),
        }
    }

    pub fn call_closure(&mut self, closure: &Rc<ClosureValue>, args: Vec<Value>, span: &Span) -> Result<Value> {
        self.call_with(closure, args, Vec::new(), span)
    }

    /// Call with positional arguments, then named ones; parameters given
    /// neither take their defaults.
    pub fn call_with(&mut self, closure: &Rc<ClosureValue>, args: Vec<Value>, mut named: Vec<(String, Value)>, span: &Span) -> Result<Value> {
        let code = &closure.code;
        let e = |m: String| Error::new(m, span.clone());
        if args.len() > code.params.len() {
            return Err(e(format!("expected at most {} arguments, got {}", code.params.len(), args.len())));
        }
        if let Some((n, _)) = named.iter().find(|(n, _)| !code.params.iter().any(|p| p.name == *n)) {
            let names: Vec<&str> = code.params.iter().map(|p| p.name.as_str()).collect();
            return Err(e(format!("no parameter `{n}` (there are: {})", names.join(", "))));
        }
        let captured: Scope =
            closure.captured.iter().map(|(n, v)| (n.clone(), Binding { value: v.clone(), mutable: false, ty: None })).collect();
        // Run with globals, the captured names and the parameters only.
        let saved = self.scopes.split_off(1);
        self.scopes.push(captured);
        self.scopes.push(Vec::new());
        // Its own file is the source while it runs: closures made in it
        // (a build step from `kirin:build`) take their text from there.
        let caller_source = match &closure.source {
            Some(s) => self.source.replace(s.clone()),
            None => self.source.clone(),
        };
        let mut args = args.into_iter();
        let mut bound: Result<()> = Ok(());
        for p in &code.params {
            let given = match args.next() {
                Some(a) => {
                    if named.iter().any(|(n, _)| *n == p.name) {
                        bound = Err(e(format!("`{}` given twice", p.name)));
                        break;
                    }
                    Some(a)
                }
                None => named.iter().position(|(n, _)| *n == p.name).map(|i| named.swap_remove(i).1),
            };
            let value = match (given, &p.default) {
                (Some(v), _) => Ok(v),
                (None, Some(default)) => self.expr(default).map_err(|e| in_source(e, &closure.source)),
                (None, None) => Err(e(format!("missing argument `{}`", p.name))),
            };
            let value = match value {
                Ok(v) => v,
                Err(err) => {
                    bound = Err(err);
                    break;
                }
            };
            let value = match &p.ty {
                Some(ty) => match self.check(value, ty) {
                    Ok(v) => v,
                    Err(m) => {
                        bound = Err(e(format!("argument `{}`: {m}", p.name)));
                        break;
                    }
                },
                None => value,
            };
            self.scopes.last_mut().unwrap().push((p.name.clone(), Binding { value, mutable: false, ty: p.ty.clone() }));
        }
        let result = bound.and_then(|()| self.block(&code.body).map_err(|e| in_source(e, &closure.source)));
        self.source = caller_source;
        self.scopes.truncate(1);
        self.scopes.extend(saved);
        let value = result?;
        match &code.ret {
            Some(ty) => self.check(value, ty).map_err(|m| Error::new(format!("return value: {m}"), span.clone())),
            None => Ok(value),
        }
    }

    /// Evaluate `e` with a row's fields in scope (and the row as `it`).
    fn in_row(&mut self, row: &Value, e: &Expr) -> Result<Value> {
        let mut scope: Scope = vec![("it".into(), Binding { value: row.clone(), mutable: false, ty: None })];
        if let Value::Record(fields) = row {
            for (k, v) in fields {
                scope.push((k.clone(), Binding { value: v.clone(), mutable: false, ty: None }));
            }
        }
        self.scoped(scope, |me| me.expr(e))
    }

    fn builtin(&mut self, name: &str, c: &Call, input: Value) -> Result<Value> {
        let err = |m: String| Error::new(m, c.span.clone());
        let known_flags: &[&str] = if name == "sort-by" { &["reverse"] } else { &[] };
        if let Some(f) = c.flags.iter().find(|f| !known_flags.contains(&f.as_str())) {
            return Err(err(format!("`{name}` has no flag `--{f}`")));
        }
        let arg = |i: usize| c.args.get(i);
        let list = |input: Value| match input {
            Value::List(items) => Ok(items),
            v => Err(err(format!("`{name}` works on a list, got a {}", v.kind()))),
        };
        match name {
            "where" => {
                let cond = arg(0).ok_or_else(|| err("`where` needs a condition: `where size > 1MB`".into()))?;
                let mut out = Vec::new();
                for row in list(input)? {
                    match self.in_row(&row, cond)? {
                        Value::Bool(true) => out.push(row),
                        Value::Bool(false) => {}
                        v => return Err(Error::new(format!("a condition must be a bool, got a {}", v.kind()), cond.span.clone())),
                    }
                }
                Ok(Value::List(out))
            }
            "sort-by" => {
                let key = arg(0).ok_or_else(|| err("`sort-by` needs a key: `sort-by size`".into()))?;
                let mut keyed = Vec::new();
                for row in list(input)? {
                    // `sort-by size`: a bare word names a field.
                    let k = match (&key.kind, &row) {
                        (ExprKind::Word(field), Value::Record(fields)) => fields
                            .iter()
                            .find(|(n, _)| n == field)
                            .map(|(_, v)| v.clone())
                            .ok_or_else(|| err(format!("a row has no field `{field}`")))?,
                        _ => self.in_row(&row, key)?,
                    };
                    keyed.push((k, row));
                }
                let mut failure = None;
                keyed.sort_by(|(a, _), (b, _)| {
                    a.compare(b).unwrap_or_else(|| {
                        failure.get_or_insert_with(|| format!("can't order a {} against a {}", a.kind(), b.kind()));
                        Ordering::Equal
                    })
                });
                if let Some(m) = failure {
                    return Err(err(m));
                }
                let mut rows: Vec<Value> = keyed.into_iter().map(|(_, r)| r).collect();
                if c.flags.iter().any(|f| f == "reverse") {
                    rows.reverse();
                }
                Ok(Value::List(rows))
            }
            "each" => {
                let f = match arg(0).map(|a| self.expr(a)).transpose()? {
                    Some(Value::Closure(f)) => f,
                    _ => return Err(err("`each` needs a closure: `each { |x| x.name }`".into())),
                };
                let mut out = Vec::new();
                for row in list(input)? {
                    out.push(self.call_closure(&f, vec![row], &c.span)?);
                }
                Ok(Value::List(out))
            }
            "first" | "last" => {
                let mut items = list(input)?;
                if name == "last" {
                    items.reverse();
                }
                match arg(0).map(|a| self.expr(a)).transpose()? {
                    None => items.into_iter().next().ok_or_else(|| err(format!("`{name}` of an empty list"))),
                    Some(Value::Int(n)) if n >= 0 => {
                        let mut taken: Vec<Value> = items.into_iter().take(n as usize).collect();
                        if name == "last" {
                            taken.reverse();
                        }
                        Ok(Value::List(taken))
                    }
                    Some(v) => Err(err(format!("`{name}` takes a count, got a {}", v.kind()))),
                }
            }
            "length" => match input {
                Value::List(items) => Ok(Value::Int(items.len() as i128)),
                Value::Str(s) => Ok(Value::Int(s.chars().count() as i128)),
                Value::Record(fields) => Ok(Value::Int(fields.len() as i128)),
                v => Err(err(format!("a {} has no length", v.kind()))),
            },
            // `$name | starts-with "."`
            "starts-with" | "ends-with" => {
                let (Value::Str(text) | Value::Path(text)) = input else { return Err(err(format!("`{name}` takes text as its input"))) };
                let affix = match arg(0).map(|a| self.expr(a)).transpose()? {
                    Some(Value::Str(s)) => s,
                    _ => return Err(err(format!("`{name}` takes the text to look for: {name} \".\""))),
                };
                Ok(Value::Bool(if name == "starts-with" { text.starts_with(&affix) } else { text.ends_with(&affix) }))
            }
            // `[a, b] | join ", "`: the items as text, between separators.
            "join" => {
                let sep = match arg(0).map(|a| self.expr(a)).transpose()? {
                    None => String::new(),
                    Some(Value::Str(s)) => s,
                    Some(v) => return Err(err(format!("`join` takes text to put between items, not a {}", v.kind()))),
                };
                let parts: Vec<String> = list(input)?
                    .iter()
                    .map(|v| match v {
                        Value::Str(s) | Value::Path(s) => s.clone(),
                        v => crate::value::show(v),
                    })
                    .collect();
                Ok(Value::Str(parts.join(&sep)))
            }
            // `$system | replace $openssl $my-openssl`: every value equal to
            // the first, anywhere inside, becomes the second.
            "replace" => {
                let (Some(old), Some(new)) = (arg(0), arg(1)) else { return Err(err("`replace` takes what to replace and what with: replace $old $new".into())) };
                let (old, new) = (self.expr(old)?, self.expr(new)?);
                fn walk(v: Value, old: &Value, new: &Value, n: &mut usize) -> Value {
                    if v == *old {
                        *n += 1;
                        return new.clone();
                    }
                    match v {
                        Value::List(items) => Value::List(items.into_iter().map(|x| walk(x, old, new, n)).collect()),
                        Value::Record(fields) => Value::Record(fields.into_iter().map(|(k, x)| (k, walk(x, old, new, n))).collect()),
                        Value::Option(Some(x)) => Value::Option(Some(Box::new(walk(*x, old, new, n)))),
                        other => other,
                    }
                }
                let mut replaced = 0;
                let out = walk(input, &old, &new, &mut replaced);
                if replaced == 0 {
                    return Err(err("nothing to replace: the value isn't in there".into()));
                }
                Ok(out)
            }
            "reverse" => {
                let mut items = list(input)?;
                items.reverse();
                Ok(Value::List(items))
            }
            "fail" => match arg(0).map(|a| self.expr(a)).transpose()? {
                Some(Value::Str(m)) => Err(err(m)),
                Some(v) => Err(err(format!("{v}"))),
                None => Err(err("failed".into())),
            },
            _ => unreachable!("BUILTINS lists every built-in"),
        }
    }

    // -----------------------------------------------------------------
    // Expressions

    pub fn expr(&mut self, e: &Expr) -> Result<Value> {
        let err = |m: String| Error::new(m, e.span.clone());
        Ok(match &e.kind {
            ExprKind::Nothing => Value::Nothing,
            ExprKind::Bool(b) => Value::Bool(*b),
            ExprKind::Int(i) => Value::Int(*i as i128),
            ExprKind::Float(x) => Value::Float(*x),
            ExprKind::Size(b) => Value::Size(*b),
            ExprKind::Duration(d) => Value::Duration(*d),
            ExprKind::Str(s) => Value::Str(s.clone()),
            ExprKind::Path(p) => Value::Path(p.clone()),
            ExprKind::Case(c) => Value::Case(c.clone()),
            ExprKind::Var(n) => match self.lookup(n) {
                Some(b) => b.value.clone(),
                None => {
                    let close = self.scopes.iter().flatten().map(|(k, _)| k.as_str()).filter(|k| distance(k, n) <= 2.min(n.len() / 2)).min_by_key(|k| distance(k, n));
                    return Err(err(match close {
                        Some(k) => format!("`${n}` isn't declared; did you mean `${k}`?"),
                        None => format!("`${n}` isn't declared (declare it with `{n} :: ...`)"),
                    }));
                }
            },
            ExprKind::VarPath(n, rest) => match self.lookup(n).map(|b| &b.value) {
                Some(Value::Str(base) | Value::Path(base)) => Value::Path(format!("{}/{rest}", base.trim_end_matches('/'))),
                Some(v) => return Err(err(format!("`${n}/{rest}`: `${n}` is a {}, not a path", v.kind()))),
                None => return Err(err(format!("`${n}` isn't declared (declare it with `{n} :: ...`)"))),
            },
            ExprKind::Word(w) => Value::Str(w.clone()),
            ExprKind::Interp(parts) => {
                let mut out = String::new();
                for part in parts {
                    match part {
                        Part::Text(t) => out.push_str(t),
                        Part::Code(e) => match self.expr(e)? {
                            Value::Str(s) | Value::Path(s) => out.push_str(&s),
                            v => out.push_str(&crate::value::show(&v)),
                        },
                    }
                }
                Value::Str(out)
            }
            ExprKind::List(items) => {
                let mut out = Vec::with_capacity(items.len());
                for i in items {
                    out.push(self.expr(i)?);
                }
                Value::List(out)
            }
            ExprKind::Record(fields) => {
                let mut out = Vec::with_capacity(fields.len());
                for (k, v) in fields {
                    out.push((k.clone(), self.expr(v)?));
                }
                Value::Record(out)
            }
            ExprKind::Variant(name, payload) => {
                let payload = match payload {
                    Some(p) => Some(Box::new(self.expr(p)?)),
                    None => None,
                };
                match name.as_str() {
                    "none" => Value::Option(None),
                    "some" => Value::Option(payload),
                    "ok" => Value::Result(Ok(payload)),
                    _ => Value::Result(Err(payload)),
                }
            }
            ExprKind::Apply(f, args, named) => {
                let callee = self.expr(f)?;
                let Value::Closure(closure) = callee else { return Err(err(format!("a {} can't be called", callee.kind()))) };
                let mut values = Vec::new();
                for a in args {
                    values.push(self.expr(a)?);
                }
                let mut nv = Vec::new();
                for (n, a) in named {
                    nv.push((n.clone(), self.expr(a)?));
                }
                self.call_with(&closure, values, nv, &e.span)?
            }
            ExprKind::Field(base, field) => {
                let base = self.expr(base)?;
                field_of(&base, field).map_err(err)?
            }
            ExprKind::Unary(op, operand) => {
                let v = self.expr(operand)?;
                match (op, v) {
                    (UnOp::Neg, Value::Int(i)) => Value::Int(i.checked_neg().and_then(crate::value::fit_int).ok_or_else(|| err("overflow".into()))?),
                    (UnOp::Neg, Value::Float(x)) => Value::Float(-x),
                    (UnOp::Neg, Value::Duration(d)) => Value::Duration(-d),
                    (UnOp::Not, Value::Bool(b)) => Value::Bool(!b),
                    (op, v) => return Err(err(format!("can't apply `{}` to a {}", if *op == UnOp::Neg { "-" } else { "not" }, v.kind()))),
                }
            }
            ExprKind::Binary(op, a, b) => {
                // `and`/`or` evaluate their right side only when needed.
                if matches!(op, BinOp::And | BinOp::Or) {
                    let truth = |me: &mut Self, x: &Expr| match me.expr(x)? {
                        Value::Bool(v) => Ok(v),
                        v => Err(Error::new(format!("`and`/`or` need bools, got a {}", v.kind()), x.span.clone())),
                    };
                    let left = truth(self, a)?;
                    return Ok(Value::Bool(match op {
                        BinOp::And => left && truth(self, b)?,
                        _ => left || truth(self, b)?,
                    }));
                }
                let (a, b) = (self.expr(a)?, self.expr(b)?);
                binary(*op, a, b).map_err(err)?
            }
            ExprKind::If { cond, then, otherwise } => match self.expr(cond)? {
                Value::Bool(true) => self.block(then)?,
                Value::Bool(false) => match otherwise {
                    Some(e) => self.expr(e)?,
                    None => Value::Nothing,
                },
                v => return Err(Error::new(format!("`if` needs a bool, got a {}", v.kind()), cond.span.clone())),
            },
            ExprKind::Block(body) => self.block(body)?,
            ExprKind::Closure(code) => {
                // Capture every non-global name visible here, innermost last.
                // Everything visible here, top level included: a function
                // imported from another file keeps that file's names.
                let captured = self.scopes.iter().flat_map(|s| s.iter()).map(|(n, b)| (n.clone(), b.value.clone())).collect();
                let text = self.source.as_ref().and_then(|s| s.text.get(e.span.clone())).map(String::from);
                Value::Closure(Rc::new(ClosureValue { code: code.clone(), captured, source: self.source.clone(), text }))
            }
            ExprKind::Pipeline(p) => self.pipeline(p)?,
            ExprKind::Type(t) => Value::Type(Rc::new(t.clone())),
        })
    }

    // -----------------------------------------------------------------
    // Types

    /// Check `v` against `ty`, converting where that's lossless (an int
    /// where a float is expected, record fields into declared order).
    pub fn check(&self, v: Value, ty: &TypeExpr) -> core::result::Result<Value, String> {
        let mismatch = |v: &Value| format!("expected {ty}, got {v} ({})", v.kind());
        let int_range = |v: Value, min: i128, max: i128| match v {
            Value::Int(i) if (min..=max).contains(&i) => Ok(Value::Int(i)),
            Value::Int(i) => Err(format!("{i} doesn't fit in {ty}")),
            v => Err(mismatch(&v)),
        };
        match ty {
            TypeExpr::Name(n) => match n.as_str() {
                "any" => Ok(v),
                "u8" => int_range(v, 0, u8::MAX as i128),
                "u16" => int_range(v, 0, u16::MAX as i128),
                "u32" => int_range(v, 0, u32::MAX as i128),
                "u64" => int_range(v, 0, u64::MAX as i128),
                "s8" => int_range(v, i8::MIN as i128, i8::MAX as i128),
                "s16" => int_range(v, i16::MIN as i128, i16::MAX as i128),
                "s32" => int_range(v, i32::MIN as i128, i32::MAX as i128),
                "s64" => int_range(v, i64::MIN as i128, i64::MAX as i128),
                "int" => int_range(v, crate::value::INT_MIN, crate::value::INT_MAX),
                "f32" | "f64" | "float" => match v {
                    Value::Float(x) => Ok(Value::Float(x)),
                    Value::Int(i) => Ok(Value::Float(i as f64)),
                    v => Err(mismatch(&v)),
                },
                other => {
                    let ok = match (other, &v) {
                        ("bool", Value::Bool(_)) => true,
                        ("string", Value::Str(_)) => true,
                        ("path", Value::Path(_)) => true,
                        ("size", Value::Size(_)) => true,
                        ("duration", Value::Duration(_)) => true,
                        ("nothing", Value::Nothing) => true,
                        ("closure" | "fn", Value::Closure(_)) => true,
                        ("type", Value::Type(_)) => true,
                        ("bool" | "string" | "path" | "size" | "duration" | "nothing" | "closure" | "fn" | "type", _) => false,
                        _ => {
                            // A declared type: `Entry :: record { ... }`.
                            return match self.lookup(other).map(|b| &b.value) {
                                Some(Value::Type(t)) => {
                                    let t = (**t).clone();
                                    self.check(v, &t)
                                }
                                _ => Err(format!("unknown type `{other}`")),
                            };
                        }
                    };
                    if ok { Ok(v) } else { Err(mismatch(&v)) }
                }
            },
            TypeExpr::Generic(n, args) => match (n.as_str(), args.as_slice(), v) {
                ("list", [t], Value::List(items)) => {
                    items.into_iter().map(|i| self.check(i, t)).collect::<core::result::Result<_, _>>().map(Value::List)
                }
                ("option", [_], Value::Option(None)) => Ok(Value::Option(None)),
                ("option", [t], Value::Option(Some(inner))) => Ok(Value::Option(Some(Box::new(self.check(*inner, t)?)))),
                ("list" | "option", [_], v) => Err(mismatch(&v)),
                (_, _, _) => Err(format!("unknown type `{ty}`")),
            },
            TypeExpr::Record(fields) => match v {
                Value::Record(mut given) => {
                    let mut out = Vec::with_capacity(fields.len());
                    for (name, t) in fields {
                        let Some(i) = given.iter().position(|(k, _)| k == name) else { return Err(format!("missing field `{name}` of {ty}")) };
                        let (k, value) = given.remove(i);
                        out.push((k, self.check(value, t)?));
                    }
                    if let Some((extra, _)) = given.first() {
                        return Err(format!("{ty} has no field `{extra}`"));
                    }
                    Ok(Value::Record(out))
                }
                v => Err(mismatch(&v)),
            },
        }
    }
}

/// `base.field`; on a list of records, the column.
fn field_of(base: &Value, field: &str) -> core::result::Result<Value, String> {
    match base {
        Value::Record(_) => base.field(field).cloned().ok_or_else(|| format!("no field `{field}` in {base}")),
        Value::List(rows) => rows.iter().map(|r| field_of(r, field)).collect::<core::result::Result<_, _>>().map(Value::List),
        v => Err(format!("a {} has no fields", v.kind())),
    }
}

/// Edits (insert, delete, replace a character) from `a` to `b`.
fn distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut prev = row[0];
        row[0] = i + 1;
        for j in 0..b.len() {
            let cur = row[j + 1];
            row[j + 1] = (prev + (ca != b[j]) as usize).min(row[j] + 1).min(cur + 1);
            prev = cur;
        }
    }
    row[b.len()]
}

/// `e`, marked as coming from `source` unless it already says where.
fn in_source(mut e: Error, source: &Option<Rc<crate::Source>>) -> Error {
    if e.source.is_none() {
        e.source = source.clone();
    }
    e
}

/// The name an import binds when it isn't given one: `"kirin:files"` →
/// `files`, `"./pkgs/wasi-sdk.kirin"` → `wasi-sdk`.
pub fn import_name(spec: &str) -> String {
    let last = spec.rsplit(['/', ':']).next().unwrap_or(spec);
    last.strip_suffix(".kirin").unwrap_or(last).into()
}

fn binary(op: BinOp, a: Value, b: Value) -> core::result::Result<Value, String> {
    use Value::*;
    let overflow = || "arithmetic overflow".to_string();
    let symbol = match op {
        BinOp::Add => "+",
        BinOp::Sub => "-",
        BinOp::Mul => "*",
        BinOp::Div => "/",
        BinOp::Rem => "%",
        BinOp::Eq => "==",
        BinOp::Ne => "!=",
        BinOp::Lt => "<",
        BinOp::Le => "<=",
        BinOp::Gt => ">",
        BinOp::Ge => ">=",
        BinOp::And => "and",
        BinOp::Or => "or",
        BinOp::With => "with",
    };
    let cant = |a: &Value, b: &Value| format!("can't apply `{symbol}` to a {} and a {}", a.kind(), b.kind());
    if op == BinOp::With {
        return match (a, b) {
            (Record(mut base), Record(changes)) => {
                for (k, v) in changes {
                    match base.iter_mut().find(|(n, _)| *n == k) {
                        Some(slot) => slot.1 = v,
                        None => base.push((k, v)),
                    }
                }
                Ok(Record(base))
            }
            (a, b) => Err(cant(&a, &b)),
        };
    }
    match op {
        BinOp::Eq => return Ok(Bool(a == b)),
        BinOp::Ne => return Ok(Bool(a != b)),
        BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
            let order = a.compare(&b).ok_or_else(|| cant(&a, &b))?;
            return Ok(Bool(match op {
                BinOp::Lt => order == Ordering::Less,
                BinOp::Le => order != Ordering::Greater,
                BinOp::Gt => order == Ordering::Greater,
                _ => order != Ordering::Less,
            }));
        }
        _ => {}
    }
    let float = |x: &Value| match x {
        Int(i) => Some(*i as f64),
        Float(f) => Some(*f),
        _ => None,
    };
    Ok(match (op, &a, &b) {
        (BinOp::Add, Int(x), Int(y)) => Int(x.checked_add(*y).and_then(crate::value::fit_int).ok_or_else(overflow)?),
        (BinOp::Sub, Int(x), Int(y)) => Int(x.checked_sub(*y).and_then(crate::value::fit_int).ok_or_else(overflow)?),
        (BinOp::Mul, Int(x), Int(y)) => Int(x.checked_mul(*y).and_then(crate::value::fit_int).ok_or_else(overflow)?),
        (BinOp::Div | BinOp::Rem, Int(_), Int(0)) => return Err("division by zero".into()),
        (BinOp::Div, Int(x), Int(y)) => Int(x.checked_div(*y).and_then(crate::value::fit_int).ok_or_else(overflow)?),
        (BinOp::Rem, Int(x), Int(y)) => Int(x.checked_rem(*y).and_then(crate::value::fit_int).ok_or_else(overflow)?),
        (_, Int(_) | Float(_), Int(_) | Float(_)) => {
            let (x, y) = (float(&a).expect("number"), float(&b).expect("number"));
            Float(match op {
                BinOp::Add => x + y,
                BinOp::Sub => x - y,
                BinOp::Mul => x * y,
                BinOp::Div => x / y,
                _ => x % y,
            })
        }
        (BinOp::Add, Size(x), Size(y)) => Size(x.checked_add(*y).ok_or_else(overflow)?),
        (BinOp::Sub, Size(x), Size(y)) => Size(x.checked_sub(*y).ok_or_else(|| "size went below zero".to_string())?),
        (BinOp::Mul, Size(x), Int(n)) | (BinOp::Mul, Int(n), Size(x)) if *n >= 0 => Size(u64::try_from(*n).ok().and_then(|n| x.checked_mul(n)).ok_or_else(overflow)?),
        (BinOp::Div, Size(x), Int(n)) if *n > 0 => Size(u64::try_from(*n).map_or(0, |n| x / n)),
        (BinOp::Add, Duration(x), Duration(y)) => Duration(x.checked_add(*y).ok_or_else(overflow)?),
        (BinOp::Sub, Duration(x), Duration(y)) => Duration(x.checked_sub(*y).ok_or_else(overflow)?),
        (BinOp::Mul, Duration(x), Int(n)) | (BinOp::Mul, Int(n), Duration(x)) => Duration(i64::try_from(*n).ok().and_then(|n| x.checked_mul(n)).ok_or_else(overflow)?),
        (BinOp::Div, Duration(x), Int(n)) if *n != 0 => Duration(i64::try_from(*n).ok().and_then(|n| x.checked_div(n)).unwrap_or(0)),
        (BinOp::Add, Str(x), Str(y)) => Str(format!("{x}{y}")),
        (BinOp::Add, List(x), List(y)) => List(x.iter().chain(y).cloned().collect()),
        _ => return Err(cant(&a, &b)),
    })
}
