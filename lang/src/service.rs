//! Protocol methods as commands (design §11.2).
//!
//! Every method of a service's protocol is a command named
//! `service:method` (`rng:next-u64`, `log:recent 10`), typed by the
//! protocol's schema. Kirin values convert to wire values on the way in,
//! and back on the way out:
//!
//! | WIT | Kirin |
//! |---|---|
//! | integers | `int` (checked against the WIT type's range) |
//! | `f32`, `f64` | `float` (an `int` is accepted) |
//! | `string`, `char` | string (a path is accepted for a string) |
//! | `list`, `tuple` | list |
//! | `option<T>` | `some(x)`/`none`; a plain `x` is taken as `some(x)` |
//! | `result` | `ok(x)`/`err(e)` as an argument; as a command's result, `ok` gives `x` and `err` fails the command |
//! | record | record, fields in any order, `option` fields may be left out |
//! | `os:types/time` `instant`, `duration` | duration (an instant is the time since boot) |
//! | enum, variant case without payload | case: `.warn` |
//! | variant case with payload | `{ case: payload }` |
//! | flags | list of cases |
//!
//! The pipeline's input, if any, is the first argument, so
//! `{ level: .info, message: "hi", fields: [] } | log:write` works.
//! `service:describe` lists a service's methods with their signatures.

use crate::value::Value;
use alloc::boxed::Box;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use types::Value as Wire;
use types::protocol::{CallError, DynamicCallError, Method, RequestIds, Schema, Transport, call_dynamic};
use types::schema::{Type, flag_words};

const INSTANT: &str = "os:types/time.instant";
const DURATION: &str = "os:types/time.duration";

/// A type as a user reads it: records and enums by their short name.
pub fn type_name(ty: &Type) -> String {
    let short = |name: &str| name.rsplit(['.', '/']).next().unwrap_or(name).to_string();
    match ty {
        Type::List(t) => format!("list<{}>", type_name(t)),
        Type::Option(t) => format!("option<{}>", type_name(t)),
        Type::Result { ok, err } => match (ok, err) {
            (None, None) => "result".into(),
            (Some(ok), None) => format!("result<{}>", type_name(ok)),
            (None, Some(err)) => format!("result<_, {}>", type_name(err)),
            (Some(ok), Some(err)) => format!("result<{}, {}>", type_name(ok), type_name(err)),
        },
        Type::Tuple(items) => format!("tuple<{}>", items.iter().map(type_name).collect::<Vec<_>>().join(", ")),
        Type::Record(r) => short(&r.name),
        Type::Variant(v) => short(&v.name),
        Type::Enum(e) => short(&e.name),
        Type::Flags(f) => short(&f.name),
        Type::Handle(r) => format!("own<{}>", short(&r.name)),
        t => t.to_string(),
    }
}

/// `fill: func(len: u32) -> result<list<u8>, rng-error>` as
/// `fill len: u32 -> result<list<u8>, rng-error>`.
pub fn signature(service: &str, method: &Method) -> String {
    let mut s = format!("{service}:{}", method.name);
    for (name, ty) in &method.params {
        s.push_str(&format!(" {name}: {}", type_name(ty)));
    }
    if let Some(r) = &method.result {
        s.push_str(&format!(" -> {}", type_name(r)));
    }
    s
}

// ---------------------------------------------------------------------------
// Kirin values to wire values

fn int(ty: &Type, v: &Value, at: &str) -> Result<Wire, String> {
    let Value::Int(i) = v else { return Err(expected(ty, v, at)) };
    let i = *i;
    let fits = |min: i128, max: i128| (min..=max).contains(&i);
    let out = match ty {
        Type::U8 if fits(0, u8::MAX as i128) => Wire::U8(i as u8),
        Type::U16 if fits(0, u16::MAX as i128) => Wire::U16(i as u16),
        Type::U32 if fits(0, u32::MAX as i128) => Wire::U32(i as u32),
        Type::U64 if fits(0, u64::MAX as i128) => Wire::U64(i as u64),
        Type::S8 if fits(i8::MIN as i128, i8::MAX as i128) => Wire::S8(i as i8),
        Type::S16 if fits(i16::MIN as i128, i16::MAX as i128) => Wire::S16(i as i16),
        Type::S32 if fits(i32::MIN as i128, i32::MAX as i128) => Wire::S32(i as i32),
        Type::S64 if fits(i64::MIN as i128, i64::MAX as i128) => Wire::S64(i as i64),
        _ => return Err(format!("{}{i} doesn't fit in {}", location(at), type_name(ty))),
    };
    Ok(out)
}

fn location(at: &str) -> String {
    if at.is_empty() { String::new() } else { format!("{at}: ") }
}

fn expected(ty: &Type, v: &Value, at: &str) -> String {
    format!("{}expected {}, got {v} ({})", location(at), type_name(ty), v.kind())
}

fn case_index(names: &[String], name: &str, ty: &Type, at: &str) -> Result<u32, String> {
    names.iter().position(|n| n == name).map(|i| i as u32).ok_or_else(|| {
        let all: Vec<String> = names.iter().map(|n| format!(".{n}")).collect();
        format!("{}`{}` has no case `.{name}`; it has {}", location(at), type_name(ty), all.join(", "))
    })
}

/// Convert `v` to a wire value of type `ty`. `at` names where in the
/// argument we are, for errors (`entry.level`).
pub fn to_wire(ty: &Type, v: &Value, at: &str) -> Result<Wire, String> {
    let nested = |seg: &str| if at.is_empty() { seg.trim_start_matches('.').to_string() } else { format!("{at}{seg}") };
    Ok(match (ty, v) {
        (Type::Bool, Value::Bool(b)) => Wire::Bool(*b),
        (Type::U8 | Type::U16 | Type::U32 | Type::U64 | Type::S8 | Type::S16 | Type::S32 | Type::S64, _) => int(ty, v, at)?,
        (Type::F32, Value::Float(x)) => Wire::F32(*x as f32),
        (Type::F32, Value::Int(i)) => Wire::F32(*i as f32),
        (Type::F64, Value::Float(x)) => Wire::F64(*x),
        (Type::F64, Value::Int(i)) => Wire::F64(*i as f64),
        (Type::Char, Value::Str(s)) if s.chars().count() == 1 => Wire::Char(s.chars().next().expect("one char")),
        (Type::String, Value::Str(s) | Value::Path(s)) => Wire::String(s.clone()),
        (Type::List(t), Value::List(items)) => Wire::List(
            items.iter().enumerate().map(|(i, x)| to_wire(t, x, &nested(&format!("[{i}]")))).collect::<Result<_, _>>()?,
        ),
        (Type::Option(_), Value::Option(None) | Value::Nothing) => Wire::none(),
        (Type::Option(t), Value::Option(Some(x))) => Wire::some(to_wire(t, x, at)?),
        (Type::Option(t), x) => Wire::some(to_wire(t, x, at)?),
        (Type::Result { ok, err }, Value::Result(r)) => {
            let (side, payload, is_ok) = match r {
                Ok(p) => (ok, p, true),
                Err(p) => (err, p, false),
            };
            let payload = match (side, payload) {
                (None, None) => None,
                (Some(t), Some(p)) => Some(to_wire(t, p, at)?),
                _ => return Err(expected(ty, v, at)),
            };
            if is_ok { Wire::ok(payload) } else { Wire::err(payload) }
        }
        (Type::Tuple(types), Value::List(items)) if types.len() == items.len() => Wire::Tuple(
            types
                .iter()
                .zip(items)
                .enumerate()
                .map(|(i, (t, x))| to_wire(t, x, &nested(&format!("[{i}]"))))
                .collect::<Result<_, _>>()?,
        ),
        (Type::Record(r), Value::Duration(ns)) if r.name == INSTANT || r.name == DURATION => {
            let ns = u64::try_from(*ns).map_err(|_| format!("{}a negative duration can't be a {}", location(at), type_name(ty)))?;
            Wire::Record(Vec::from([Wire::U64(ns)]))
        }
        (Type::Record(r), Value::Record(fields)) => {
            if let Some((extra, _)) = fields.iter().find(|(k, _)| !r.fields.iter().any(|f| &f.name == k)) {
                let all: Vec<&str> = r.fields.iter().map(|f| f.name.as_str()).collect();
                return Err(format!("{}`{}` has no field `{extra}`; its fields are {}", location(at), type_name(ty), all.join(", ")));
            }
            let mut out = Vec::new();
            for f in &r.fields {
                match (v.field(&f.name), &f.ty) {
                    (Some(x), t) => out.push(to_wire(t, x, &nested(&format!(".{}", f.name)))?),
                    (None, Type::Option(_)) => out.push(Wire::none()),
                    (None, t) => {
                        return Err(format!("{}missing field `{}: {}`", location(at), f.name, type_name(t)));
                    }
                }
            }
            Wire::Record(out)
        }
        (Type::Variant(var), Value::Case(name)) => {
            let names: Vec<String> = var.cases.iter().map(|c| c.name.clone()).collect();
            let case = case_index(&names, name, ty, at)?;
            if let Some(t) = &var.cases[case as usize].ty {
                return Err(format!("{}case `.{name}` carries a {}: write {{ {name}: ... }}", location(at), type_name(t)));
            }
            Wire::case(case, None)
        }
        (Type::Variant(var), Value::Record(fields)) if fields.len() == 1 => {
            let (name, payload) = &fields[0];
            let names: Vec<String> = var.cases.iter().map(|c| c.name.clone()).collect();
            let case = case_index(&names, name, ty, at)?;
            match &var.cases[case as usize].ty {
                Some(t) => Wire::case(case, Some(to_wire(t, payload, &nested(&format!(".{name}")))?)),
                None => return Err(format!("{}case `.{name}` carries nothing: write .{name}", location(at))),
            }
        }
        (Type::Enum(e), Value::Case(name)) => Wire::Enum(case_index(&e.cases, name, ty, at)?),
        (Type::Flags(f), Value::List(items)) => {
            let mut words = Vec::from_iter(core::iter::repeat_n(0u32, flag_words(f.flags.len())));
            for item in items {
                let Value::Case(name) = item else { return Err(expected(ty, v, at)) };
                let i = case_index(&f.flags, name, ty, at)?;
                words[i as usize / 32] |= 1 << (i % 32);
            }
            Wire::Flags(words)
        }
        (Type::Handle(_), _) => return Err(format!("{}the shell can't pass handles yet", location(at))),
        _ => return Err(expected(ty, v, at)),
    })
}

// ---------------------------------------------------------------------------
// Wire values to Kirin values

/// Convert a wire value of type `ty` to a Kirin value. The value came
/// from decoding with `ty`, so the two agree; anything else is a bug and
/// shows as `nothing`.
pub fn from_wire(ty: &Type, w: Wire) -> Value {
    let boxed = |t: &Type, w: Box<Wire>| Box::new(from_wire(t, *w));
    match (ty, w) {
        (_, Wire::Bool(b)) => Value::Bool(b),
        (_, Wire::U8(i)) => Value::Int(i.into()),
        (_, Wire::U16(i)) => Value::Int(i.into()),
        (_, Wire::U32(i)) => Value::Int(i.into()),
        (_, Wire::U64(i)) => Value::Int(i.into()),
        (_, Wire::S8(i)) => Value::Int(i.into()),
        (_, Wire::S16(i)) => Value::Int(i.into()),
        (_, Wire::S32(i)) => Value::Int(i.into()),
        (_, Wire::S64(i)) => Value::Int(i.into()),
        (_, Wire::F32(x)) => Value::Float(x.into()),
        (_, Wire::F64(x)) => Value::Float(x),
        (_, Wire::Char(c)) => Value::Str(c.to_string()),
        (_, Wire::String(s)) => Value::Str(s),
        (Type::List(t), Wire::List(items)) => Value::List(items.into_iter().map(|x| from_wire(t, x)).collect()),
        (Type::Option(t), Wire::Option(x)) => Value::Option(x.map(|x| boxed(t, x))),
        (Type::Result { ok, err }, Wire::Result(r)) => Value::Result(match r {
            Ok(p) => Ok(p.zip(ok.as_deref()).map(|(p, t)| boxed(t, p))),
            Err(p) => Err(p.zip(err.as_deref()).map(|(p, t)| boxed(t, p))),
        }),
        (Type::Tuple(types), Wire::Tuple(items)) => Value::List(types.iter().zip(items).map(|(t, x)| from_wire(t, x)).collect()),
        (Type::Record(r), Wire::Record(mut items)) if (r.name == INSTANT || r.name == DURATION) && items.len() == 1 => {
            match items.pop() {
                Some(Wire::U64(ns)) => Value::Duration(i64::try_from(ns).unwrap_or(i64::MAX)),
                _ => Value::Nothing,
            }
        }
        (Type::Record(r), Wire::Record(items)) => {
            Value::Record(r.fields.iter().zip(items).map(|(f, x)| (f.name.clone(), from_wire(&f.ty, x))).collect())
        }
        (Type::Variant(v), Wire::Variant { case, payload }) => match (v.cases.get(case as usize), payload) {
            (Some(c), None) => Value::Case(c.name.clone()),
            (Some(c), Some(p)) => match &c.ty {
                Some(t) => Value::Record(Vec::from([(c.name.clone(), from_wire(t, *p))])),
                None => Value::Nothing,
            },
            (None, _) => Value::Nothing,
        },
        (Type::Enum(e), Wire::Enum(case)) => e.cases.get(case as usize).map_or(Value::Nothing, |c| Value::Case(c.clone())),
        (Type::Flags(f), Wire::Flags(words)) => Value::List(
            f.flags
                .iter()
                .enumerate()
                .filter(|(i, _)| words.get(i / 32).is_some_and(|w| w & (1 << (i % 32)) != 0))
                .map(|(_, n)| Value::Case(n.clone()))
                .collect(),
        ),
        _ => Value::Nothing,
    }
}

// ---------------------------------------------------------------------------
// Services

/// A connection to one service and its protocol.
pub struct Service<T> {
    pub name: String,
    pub schema: Schema,
    pub transport: T,
    ids: RequestIds,
}

/// The services the shell can call, by name. A [`Host`](crate::Host)
/// forwards commands here.
pub struct Services<T> {
    list: Vec<Service<T>>,
}

impl<T> Default for Services<T> {
    fn default() -> Self {
        Services { list: Vec::new() }
    }
}

impl<T: Transport> Services<T> {
    /// Make `schema`'s methods available as `name:method`.
    pub fn add(&mut self, name: &str, schema: Schema, transport: T) {
        self.list.retain(|s| s.name != name);
        self.list.push(Service { name: name.into(), schema, transport, ids: RequestIds::default() });
    }

    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.list.iter().map(|s| s.name.as_str())
    }

    /// The schema of the service called `name`.
    pub fn schema(&self, name: &str) -> Option<&Schema> {
        self.list.iter().find(|s| s.name == name).map(|s| &s.schema)
    }

    fn split<'n>(&self, name: &'n str) -> Option<(usize, &'n str)> {
        let (service, method) = name.split_once(':')?;
        let index = self.list.iter().position(|s| s.name == service)?;
        Some((index, method))
    }

    pub fn is_command(&self, name: &str) -> bool {
        self.split(name).is_some_and(|(i, m)| m == "describe" || self.list[i].schema.method(m).is_some())
    }

    /// Run `service:method`; `None` if `name` isn't one.
    pub fn command(&mut self, name: &str, input: Value, mut args: Vec<Value>, flags: &[String]) -> Option<Result<Value, String>> {
        let (index, method_name) = self.split(name)?;
        let service = &mut self.list[index];
        if !matches!(input, Value::Nothing) {
            args.insert(0, input);
        }
        let Some((number, method)) = service.schema.method(method_name) else {
            if method_name == "describe" {
                return Some(Ok(describe(service)));
            }
            let all: Vec<&str> = service.schema.methods.iter().map(|m| m.name.as_str()).collect();
            return Some(Err(format!("`{}` has no method `{method_name}`; it has {}", service.name, all.join(", "))));
        };
        let usage = || format!("usage: {}", signature(&service.name, method));
        if let Some(flag) = flags.first() {
            return Some(Err(format!("`{name}` takes no flags (got --{flag}); {}", usage())));
        }
        if args.len() != method.params.len() {
            let n = method.params.len();
            return Some(Err(format!(
                "`{name}` takes {n} argument{}, got {}; {}",
                if n == 1 { "" } else { "s" },
                args.len(),
                usage()
            )));
        }
        let mut wire = Vec::new();
        for ((pname, ty), arg) in method.params.iter().zip(&args) {
            match to_wire(ty, arg, pname) {
                Ok(w) => wire.push(w),
                Err(e) => return Some(Err(format!("{e}; {}", usage()))),
            }
        }
        let method = method.clone();
        Some(match call_dynamic(&mut service.transport, &mut service.ids, number, &method, &wire) {
            Ok(None) => Ok(Value::Nothing),
            Ok(Some(result)) => {
                let ty = method.result.as_ref().expect("a result has a type");
                match from_wire(ty, result) {
                    // The method's own error fails the command.
                    Value::Result(Err(e)) => Err(match e {
                        Some(e) => format!("{name} failed: {e}"),
                        None => format!("{name} failed"),
                    }),
                    Value::Result(Ok(v)) => Ok(v.map_or(Value::Nothing, |v| *v)),
                    v => Ok(v),
                }
            }
            Err(DynamicCallError::Call(CallError::Transport(e))) => Err(format!("{name}: the service didn't answer ({e:?})")),
            Err(DynamicCallError::Call(CallError::Protocol(e))) => Err(format!("{name}: {e:?}")),
            // Checked above.
            Err(e) => Err(format!("{name}: {e:?}")),
        })
    }
}

/// A service's methods as a table.
fn describe<T>(service: &Service<T>) -> Value {
    Value::List(
        service
            .schema
            .methods
            .iter()
            .map(|m| {
                Value::Record(Vec::from([
                    ("command".into(), Value::Str(format!("{}:{}", service.name, m.name))),
                    (
                        "params".into(),
                        Value::Str(m.params.iter().map(|(n, t)| format!("{n}: {}", type_name(t))).collect::<Vec<_>>().join(", ")),
                    ),
                    ("result".into(), Value::Str(m.result.as_ref().map_or(String::new(), type_name))),
                    ("about".into(), Value::Str(m.docs.lines().next().unwrap_or("").into())),
                ]))
            })
            .collect(),
    )
}
