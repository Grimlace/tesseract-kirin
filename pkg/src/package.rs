//! Packages as Kirin values, and their derivations.
//!
//! A package is a record:
//!
//! | field         | type                          |                                       |
//! |---------------|-------------------------------|---------------------------------------|
//! | `name`        | string                        | required                              |
//! | `version`     | string                        | optional                              |
//! | `sources`     | list of sources               | unpacked into the build directory     |
//! | `inputs`      | record of packages            | each one's store path as `$<field>`   |
//! | `build`       | list of strings or files      | shell steps, run in order; a path is a script file |
//! | `env`         | record of strings             | more environment for the steps        |
//! | `description` | string                        | for people; not part of the hash      |
//!
//! A source is `{ url, sha256 }` (fetched once, checked, then cached), or
//! `{ path }` (a local file or directory, hashed by content). Both take an
//! optional `dest`, the folder to unpack into (default: the build
//! directory itself); `unpack: false` keeps an archive as a file.

use kirin::Value;
use std::fmt::Write;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq)]
pub enum Origin {
    /// Fetched; known by its content hash (hex), which is what counts.
    Url { url: String, sha256: String },
    /// A file or directory here, with the hash of its content.
    Path { path: PathBuf, hash: String },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Source {
    pub origin: Origin,
    pub dest: String,
    pub unpack: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Package {
    pub name: String,
    pub version: String,
    pub description: String,
    pub sources: Vec<Source>,
    pub inputs: Vec<(String, Package)>,
    pub build: Vec<String>,
    pub env: Vec<(String, String)>,
}

fn field<'a>(fields: &'a [(String, Value)], name: &str) -> Option<&'a Value> {
    fields.iter().find(|(n, _)| n == name).map(|(_, v)| v)
}

fn string(v: Option<&Value>, what: &str) -> Result<Option<String>, String> {
    match v {
        None | Some(Value::Nothing) => Ok(None),
        Some(Value::Str(s) | Value::Path(s)) => Ok(Some(s.clone())),
        Some(other) => Err(format!("{what} must be a string, not a {}", other.kind())),
    }
}

/// A build step: shell text, or a script file (`./build.sh`) whose
/// contents are the step, so the hash covers the script.
fn step(v: &Value, base: &Path) -> Result<String, String> {
    match v {
        Value::Str(s) => Ok(s.clone()),
        Value::Path(p) => std::fs::read_to_string(base.join(p)).map_err(|e| format!("the step {p}: {e}")),
        other => Err(format!("a build step is text or a script file, not a {}", other.kind())),
    }
}

/// Names that can be environment variables and path parts.
fn check_name(name: &str, what: &str) -> Result<(), String> {
    let ok = !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')) && !name.starts_with('.');
    if ok { Ok(()) } else { Err(format!("{what} `{name}` may only have letters, digits, `-`, `_` and `.`")) }
}

impl Package {
    /// A package from its Kirin value. Local paths are resolved against
    /// `base` and hashed now, so the package says exactly what it builds.
    pub fn from_value(value: &Value, base: &Path) -> Result<Package, String> {
        let Value::Record(fields) = value else { return Err(format!("a package is a record, not a {}", value.kind())) };
        let known = ["name", "version", "description", "sources", "inputs", "build", "env"];
        if let Some((n, _)) = fields.iter().find(|(n, _)| !known.contains(&n.as_str())) {
            return Err(format!("packages have no field `{n}` (they have {})", known.join(", ")));
        }
        let name = string(field(fields, "name"), "`name`")?.ok_or("a package needs a `name`")?;
        check_name(&name, "the name")?;
        let version = string(field(fields, "version"), "`version`")?.unwrap_or_default();
        if !version.is_empty() {
            check_name(&version, "the version")?;
        }
        let description = string(field(fields, "description"), "`description`")?.unwrap_or_default();
        let ctx = |e: String| format!("{name}: {e}");

        let mut sources = Vec::new();
        match field(fields, "sources") {
            None | Some(Value::Nothing) => {}
            Some(Value::List(items)) => {
                for item in items {
                    sources.push(Source::from_value(item, base).map_err(ctx)?);
                }
            }
            Some(other) => return Err(ctx(format!("`sources` is a list, not a {}", other.kind()))),
        }
        let mut inputs = Vec::new();
        match field(fields, "inputs") {
            None | Some(Value::Nothing) => {}
            Some(Value::Record(items)) => {
                for (n, v) in items {
                    check_name(n, "the input").map_err(ctx)?;
                    inputs.push((n.clone(), Package::from_value(v, base).map_err(|e| ctx(format!("input `{n}`: {e}")))?));
                }
            }
            Some(other) => return Err(ctx(format!("`inputs` is a record of packages, not a {}", other.kind()))),
        }
        let build = match field(fields, "build") {
            None | Some(Value::Nothing) => Vec::new(),
            Some(Value::List(steps)) => steps.iter().map(|s| step(s, base)).collect::<Result<_, _>>().map_err(ctx)?,
            Some(Value::Str(s)) => vec![s.clone()],
            Some(other) => return Err(ctx(format!("`build` is a list of steps, not a {}", other.kind()))),
        };
        let env = match field(fields, "env") {
            None | Some(Value::Nothing) => Vec::new(),
            Some(Value::Record(items)) => items
                .iter()
                .map(|(n, v)| {
                    check_name(n, "the variable")?;
                    Ok((n.clone(), string(Some(v), "an `env` value")?.unwrap_or_default()))
                })
                .collect::<Result<_, String>>()
                .map_err(ctx)?,
            Some(other) => return Err(ctx(format!("`env` is a record of strings, not a {}", other.kind()))),
        };
        Ok(Package { name, version, description, sources, inputs, build, env })
    }

    /// `name-version`, or `name`.
    pub fn full_name(&self) -> String {
        if self.version.is_empty() { self.name.clone() } else { format!("{}-{}", self.name, self.version) }
    }

    /// The canonical text of everything the build depends on. Inputs
    /// appear as their store names, so this hashes the whole tree.
    pub fn derivation(&self) -> String {
        let mut d = String::from("kirin-derivation 1\n");
        let _ = writeln!(d, "name {}", self.name);
        let _ = writeln!(d, "version {}", self.version);
        // The builder runs on the development machine for now.
        let _ = writeln!(d, "system {}-{}", std::env::consts::ARCH, std::env::consts::OS);
        for s in &self.sources {
            match &s.origin {
                Origin::Url { sha256, .. } => {
                    let _ = writeln!(d, "source sha256:{sha256} {} {}", s.unpack, quote(&s.dest));
                }
                Origin::Path { hash, path } => {
                    let file = path.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default();
                    let _ = writeln!(d, "source blake3:{hash} {} {} {}", s.unpack, quote(&s.dest), quote(&file));
                }
            }
        }
        for (n, p) in &self.inputs {
            let _ = writeln!(d, "input {n} {}", p.store_name());
        }
        for (n, v) in &self.env {
            let _ = writeln!(d, "env {n} {}", quote(v));
        }
        for step in &self.build {
            let _ = writeln!(d, "step {}", quote(step));
        }
        d
    }

    /// The hash part of the store name: 160 bits of the derivation's
    /// BLAKE3, in base 32.
    pub fn hash(&self) -> String {
        let h = blake3::hash(self.derivation().as_bytes());
        crate::base32::encode(&h.as_bytes()[..20])
    }

    /// `<hash>-<name>-<version>`: the output's name in the store.
    pub fn store_name(&self) -> String {
        format!("{}-{}", self.hash(), self.full_name())
    }

    /// This package and everything under it, inputs first, each once.
    pub fn closure(&self) -> Vec<&Package> {
        let mut out: Vec<&Package> = Vec::new();
        fn walk<'a>(p: &'a Package, out: &mut Vec<&'a Package>) {
            for (_, i) in &p.inputs {
                walk(i, out);
            }
            if !out.iter().any(|q| q.store_name() == p.store_name()) {
                out.push(p);
            }
        }
        walk(self, &mut out);
        out
    }
}

/// A string with its length, so no text can fake a field boundary.
fn quote(s: &str) -> String {
    format!("{}:{s}", s.len())
}

impl Source {
    fn from_value(value: &Value, base: &Path) -> Result<Source, String> {
        let Value::Record(fields) = value else { return Err(format!("a source is a record ({{ url, sha256 }} or {{ path }}), not a {}", value.kind())) };
        if let Some((n, _)) = fields.iter().find(|(n, _)| !["url", "sha256", "path", "dest", "unpack"].contains(&n.as_str())) {
            return Err(format!("sources have no field `{n}`"));
        }
        let dest = string(field(fields, "dest"), "`dest`")?.unwrap_or_default();
        if dest.split('/').any(|p| p == "..") || dest.starts_with('/') {
            return Err(format!("`dest` must stay in the build directory: {dest}"));
        }
        let unpack = match field(fields, "unpack") {
            None => true,
            Some(Value::Bool(b)) => *b,
            Some(other) => return Err(format!("`unpack` is true or false, not a {}", other.kind())),
        };
        let url = string(field(fields, "url"), "`url`")?;
        let path = string(field(fields, "path"), "`path`")?;
        let origin = match (url, path) {
            (Some(url), None) => {
                let sha256 = string(field(fields, "sha256"), "`sha256`")?.ok_or_else(|| format!("{url}: a fetched source needs its `sha256`, so what's built is known"))?;
                if sha256.len() != 64 || !sha256.chars().all(|c| c.is_ascii_hexdigit()) {
                    return Err(format!("{url}: `sha256` is 64 hex digits"));
                }
                Origin::Url { url, sha256: sha256.to_ascii_lowercase() }
            }
            (None, Some(p)) => {
                let path = base.join(&p);
                let hash = hash_path(&path).map_err(|e| format!("{p}: {e}"))?;
                Origin::Path { path, hash }
            }
            _ => return Err("a source has a `url` (and `sha256`) or a `path`, one of the two".into()),
        };
        Ok(Source { origin, dest, unpack })
    }
}

/// The content hash of a file or directory tree: names, the executable
/// bit and contents, in a fixed order (not times or owners).
pub fn hash_path(path: &Path) -> std::io::Result<String> {
    let mut h = blake3::Hasher::new();
    fn walk(h: &mut blake3::Hasher, path: &Path, name: &str) -> std::io::Result<()> {
        let meta = std::fs::symlink_metadata(path)?;
        if meta.is_dir() {
            h.update(format!("dir {}\n", quote(name)).as_bytes());
            let mut entries: Vec<_> = std::fs::read_dir(path)?.collect::<Result<_, _>>()?;
            entries.sort_by_key(|e| e.file_name());
            for e in entries {
                walk(h, &e.path(), &e.file_name().to_string_lossy())?;
            }
            h.update(b"end\n");
        } else if meta.file_type().is_symlink() {
            let target = std::fs::read_link(path)?;
            h.update(format!("link {} {}\n", quote(name), quote(&target.to_string_lossy())).as_bytes());
        } else {
            use std::os::unix::fs::PermissionsExt;
            let exec = meta.permissions().mode() & 0o111 != 0;
            h.update(format!("file {} {exec} {}\n", quote(name), meta.len()).as_bytes());
            h.update(&std::fs::read(path)?);
        }
        Ok(())
    }
    walk(&mut h, path, "")?;
    Ok(h.finalize().to_hex().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &str) -> Value {
        Value::Str(v.into())
    }

    fn rec(fields: &[(&str, Value)]) -> Value {
        Value::Record(fields.iter().map(|(n, v)| (n.to_string(), v.clone())).collect())
    }

    fn tool() -> Value {
        rec(&[("name", s("tool")), ("version", s("1")), ("build", Value::List(vec![s("echo hi > $out/hi")]))])
    }

    #[test]
    fn the_hash_covers_inputs_but_not_descriptions() {
        let base = Path::new("/");
        let app = |tool: Value, desc: &str| rec(&[("name", s("app")), ("description", s(desc)), ("inputs", rec(&[("t", tool)])), ("build", Value::List(vec![s("true")]))]);
        let a = Package::from_value(&app(tool(), "one"), base).unwrap();
        let b = Package::from_value(&app(tool(), "two"), base).unwrap();
        assert_eq!(a.store_name(), b.store_name(), "a description isn't part of the build");
        let changed_tool = rec(&[("name", s("tool")), ("version", s("1")), ("build", Value::List(vec![s("echo bye > $out/hi")]))]);
        let c = Package::from_value(&app(changed_tool, "one"), base).unwrap();
        assert_ne!(a.store_name(), c.store_name(), "a change in an input changes the output");
        assert!(a.store_name().ends_with("-app") && a.store_name().len() == 32 + 4);
        assert_eq!(a.closure().iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["tool", "app"]);
    }

    #[test]
    fn mistakes_are_named() {
        let base = Path::new("/");
        let e = Package::from_value(&rec(&[("name", s("x")), ("bulid", Value::List(vec![]))]), base).unwrap_err();
        assert!(e.contains("no field `bulid`"), "{e}");
        let e = Package::from_value(&rec(&[("name", s("x")), ("sources", Value::List(vec![rec(&[("url", s("https://a/b.tgz"))])]))]), base).unwrap_err();
        assert!(e.contains("needs its `sha256`"), "{e}");
        let e = Package::from_value(&rec(&[("name", s("a b"))]), base).unwrap_err();
        assert!(e.contains("may only have"), "{e}");
        let e = Package::from_value(&rec(&[("name", s("x")), ("sources", Value::List(vec![rec(&[("path", s("/")), ("dest", s("../up"))])]))]), base).unwrap_err();
        assert!(e.contains("must stay in the build directory"), "{e}");
    }
}
