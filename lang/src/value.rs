//! Runtime values. Unlike the wire values of the type system, these carry
//! their own field names, so they print and compare without a schema; they
//! convert to and from typed wire values at protocol calls.

use crate::ast::{Closure, TypeExpr};
use crate::lexer::{duration_units, size_units};
use alloc::boxed::Box;
use alloc::format;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::cmp::Ordering;
use core::fmt::{self, Write};

#[derive(Clone, Debug)]
pub enum Value {
    Nothing,
    Bool(bool),
    /// Any whole number from `s64`'s minimum to `u64`'s maximum (see
    /// [`fit_int`]), so every WIT integer converts without loss.
    Int(i128),
    Float(f64),
    /// Bytes.
    Size(u64),
    /// Nanoseconds.
    Duration(i64),
    Str(String),
    Path(String),
    /// An enum case (`.warn`).
    Case(String),
    List(Vec<Value>),
    Record(Vec<(String, Value)>),
    Option(Option<Box<Value>>),
    Result(Result<Option<Box<Value>>, Option<Box<Value>>>),
    Closure(Rc<ClosureValue>),
    Type(Rc<TypeExpr>),
}

/// A closure and the names it captured.
#[derive(Clone, Debug)]
pub struct ClosureValue {
    pub code: Rc<Closure>,
    pub captured: Vec<(String, Value)>,
    /// Where it was written, so errors inside it point there.
    pub source: Option<Rc<crate::Source>>,
    /// Its text as written (`{ … }`): what a package's derivation hashes
    /// for a Kirin build step.
    pub text: Option<String>,
}

/// The range of `int`: every `s64` and every `u64`.
pub const INT_MIN: i128 = i64::MIN as i128;
pub const INT_MAX: i128 = u64::MAX as i128;

/// `i` if it's in [`INT_MIN`]`..=`[`INT_MAX`].
pub fn fit_int(i: i128) -> Option<i128> {
    (INT_MIN..=INT_MAX).contains(&i).then_some(i)
}

impl Value {
    /// The name of the value's kind, for error messages.
    pub fn kind(&self) -> &'static str {
        match self {
            Value::Nothing => "nothing",
            Value::Bool(_) => "bool",
            Value::Int(_) => "int",
            Value::Float(_) => "float",
            Value::Size(_) => "size",
            Value::Duration(_) => "duration",
            Value::Str(_) => "string",
            Value::Path(_) => "path",
            Value::Case(_) => "case",
            Value::List(_) => "list",
            Value::Record(_) => "record",
            Value::Option(_) => "option",
            Value::Result(_) => "result",
            Value::Closure(_) => "closure",
            Value::Type(_) => "type",
        }
    }

    pub fn field(&self, name: &str) -> Option<&Value> {
        match self {
            Value::Record(fields) => fields.iter().find(|(k, _)| k == name).map(|(_, v)| v),
            _ => None,
        }
    }

    /// Ordering for comparisons and sorting; `None` for kinds that don't
    /// compare.
    pub fn compare(&self, other: &Value) -> Option<Ordering> {
        use Value::*;
        match (self, other) {
            (Int(a), Int(b)) => Some(a.cmp(b)),
            (Float(a), Float(b)) => a.partial_cmp(b),
            (Int(a), Float(b)) => (*a as f64).partial_cmp(b),
            (Float(a), Int(b)) => a.partial_cmp(&(*b as f64)),
            (Size(a), Size(b)) => Some(a.cmp(b)),
            (Duration(a), Duration(b)) => Some(a.cmp(b)),
            (Str(a), Str(b)) | (Path(a), Path(b)) | (Case(a), Case(b)) => Some(a.cmp(b)),
            (Bool(a), Bool(b)) => Some(a.cmp(b)),
            _ => None,
        }
    }
}

impl PartialEq for Value {
    fn eq(&self, other: &Value) -> bool {
        use Value::*;
        match (self, other) {
            (Nothing, Nothing) => true,
            (List(a), List(b)) => a == b,
            (Record(a), Record(b)) => a == b,
            (Option(a), Option(b)) => a == b,
            (Result(a), Result(b)) => a == b,
            (Closure(a), Closure(b)) => Rc::ptr_eq(a, b),
            (Type(a), Type(b)) => a == b,
            _ => self.compare(other) == Some(Ordering::Equal),
        }
    }
}

/// `amount` in the largest unit that divides it exactly.
fn with_unit<T: Copy + Into<i128>>(amount: T, units: &[(&str, T)], f: &mut fmt::Formatter) -> fmt::Result {
    let amount: i128 = amount.into();
    for (name, scale) in units.iter().rev() {
        let scale: i128 = (*scale).into();
        if amount != 0 && amount % scale == 0 {
            return write!(f, "{}{name}", amount / scale);
        }
    }
    write!(f, "{amount}{}", units[0].0)
}

fn write_str_literal(s: &str, f: &mut fmt::Formatter) -> fmt::Result {
    f.write_char('"')?;
    for c in s.chars() {
        match c {
            '"' => f.write_str("\\\"")?,
            '\\' => f.write_str("\\\\")?,
            '\n' => f.write_str("\\n")?,
            '\t' => f.write_str("\\t")?,
            '\r' => f.write_str("\\r")?,
            // The same rule as the type system's text form (design §6.7).
            c if c.is_control() || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{200b}' | '\u{feff}') => {
                write!(f, "\\u{{{:x}}}", c as u32)?
            }
            c => f.write_char(c)?,
        }
    }
    f.write_char('"')
}

/// The text form: Kirin literals, so printed values read back as source.
impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Value::Nothing => f.write_str("nothing"),
            Value::Bool(b) => write!(f, "{b}"),
            Value::Int(i) => write!(f, "{i}"),
            Value::Float(x) => write!(f, "{x:?}"),
            Value::Size(b) => {
                // Prefer decimal units unless the binary one is exact and
                // the decimal one isn't.
                let units = size_units();
                let decimal: Vec<(&str, u64)> = units.iter().copied().filter(|(n, _)| !n.contains('i')).collect();
                let binary: Vec<(&str, u64)> = units.iter().copied().filter(|(n, _)| n.contains('i') || *n == "B").collect();
                let exact = |us: &[(&str, u64)]| us.iter().skip(1).any(|(_, s)| *b != 0 && b % s == 0);
                if !exact(&decimal) && exact(&binary) { with_unit(*b, &binary, f) } else { with_unit(*b, &decimal, f) }
            }
            Value::Duration(ns) => with_unit(*ns, duration_units(), f),
            Value::Str(s) => write_str_literal(s, f),
            Value::Path(p) => f.write_str(p),
            Value::Case(c) => write!(f, ".{c}"),
            Value::List(items) => {
                f.write_char('[')?;
                for (i, v) in items.iter().enumerate() {
                    if i > 0 {
                        f.write_str(", ")?;
                    }
                    write!(f, "{v}")?;
                }
                f.write_char(']')
            }
            Value::Record(fields) => {
                if fields.is_empty() {
                    return f.write_str("{}");
                }
                f.write_str("{ ")?;
                for (i, (k, v)) in fields.iter().enumerate() {
                    if i > 0 {
                        f.write_str(", ")?;
                    }
                    write!(f, "{k}: {v}")?;
                }
                f.write_str(" }")
            }
            Value::Option(None) => f.write_str("none"),
            Value::Option(Some(v)) => write!(f, "some({v})"),
            Value::Result(r) => {
                let (name, payload) = match r {
                    Ok(p) => ("ok", p),
                    Err(p) => ("err", p),
                };
                f.write_str(name)?;
                match payload {
                    Some(v) => write!(f, "({v})"),
                    None => Ok(()),
                }
            }
            Value::Closure(c) => {
                f.write_str("fn(")?;
                for (i, p) in c.code.params.iter().enumerate() {
                    if i > 0 {
                        f.write_str(", ")?;
                    }
                    f.write_str(&p.name)?;
                    if let Some(t) = &p.ty {
                        write!(f, ": {t}")?;
                    }
                }
                f.write_str(")")?;
                if let Some(r) = &c.code.ret {
                    write!(f, " -> {r}")?;
                }
                f.write_str(" { ... }")
            }
            Value::Type(t) => write!(f, "{t}"),
        }
    }
}

/// Text for showing a result at the prompt: like [`Display`], except a
/// top-level string prints without quotes, and a list of records prints
/// as a table.
pub fn show(value: &Value) -> String {
    let mut out = String::new();
    match value {
        Value::Str(s) => out.push_str(s),
        Value::Nothing => {}
        Value::List(rows) if !rows.is_empty() && rows.iter().all(|r| matches!(r, Value::Record(_))) => table(rows, &mut out),
        v => {
            let _ = write!(out, "{v}");
        }
    }
    out
}

/// `amount` in the largest unit it reaches, one decimal: `27.0 KB`. For
/// reading, not for source (the space keeps it from looking like a literal).
fn approximate(amount: f64, units: &[(&str, f64)]) -> String {
    let (name, scale) = units.iter().rev().find(|(_, s)| amount.abs() >= *s).unwrap_or(&units[0]);
    if *scale == units[0].1 { format!("{amount} {name}") } else { format!("{:.1} {name}", amount / scale) }
}

fn cell(v: &Value) -> String {
    let mut s = String::new();
    match v {
        Value::Str(text) => s.push_str(text),
        Value::Size(b) => s = approximate(*b as f64, &[("B", 1.0), ("KB", 1e3), ("MB", 1e6), ("GB", 1e9), ("TB", 1e12)]),
        Value::Duration(ns) => {
            s = approximate(*ns as f64, &[("ns", 1.0), ("us", 1e3), ("ms", 1e6), ("s", 1e9), ("min", 6e10), ("h", 3.6e12), ("d", 8.64e13)])
        }
        v => {
            let _ = write!(s, "{v}");
        }
    }
    s
}

fn table(rows: &[Value], out: &mut String) {
    // Columns in first-seen order.
    let mut columns: Vec<&str> = Vec::new();
    for row in rows {
        if let Value::Record(fields) = row {
            for (k, _) in fields {
                if !columns.contains(&k.as_str()) {
                    columns.push(k);
                }
            }
        }
    }
    let cells: Vec<Vec<String>> =
        rows.iter().map(|r| columns.iter().map(|c| r.field(c).map(cell).unwrap_or_default()).collect()).collect();
    let widths: Vec<usize> = columns
        .iter()
        .enumerate()
        .map(|(i, c)| cells.iter().map(|r| r[i].chars().count()).max().unwrap_or(0).max(c.chars().count()))
        .collect();
    let line = |out: &mut String, items: &mut dyn Iterator<Item = &str>| {
        for (i, item) in items.enumerate() {
            if i > 0 {
                out.push_str("  ");
            }
            out.push_str(item);
            for _ in item.chars().count()..widths[i] {
                out.push(' ');
            }
        }
        while out.ends_with(' ') {
            out.pop();
        }
        out.push('\n');
    };
    line(out, &mut columns.iter().copied());
    let rules: Vec<String> = widths.iter().map(|w| "─".repeat(*w)).collect();
    line(out, &mut rules.iter().map(String::as_str));
    for row in &cells {
        line(out, &mut row.iter().map(String::as_str));
    }
    out.pop();
}
