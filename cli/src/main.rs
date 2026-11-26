//! A host REPL for Kirin: try the language on Linux, over the host's files.
//!
//! As in the OS, `/home` is your home directory. Commands:
//!
//! - `list [path]` (`lt`): the directory's entries as `{ name, kind, size,
//!   age }` rows;
//! - `read path`: a text file's contents;
//! - `here`: the current directory;
//! - `find:text "pattern" [dir]`, `find:file "pattern" [dir]`,
//!   `find:all "pattern" [dir]` (`fd:...`);
//! - `> path`, `<`, `<<<` to move around; Ctrl-D to leave;
//! - `import "./file.kirin"` (binds `$file`): another file's value;
//! - packages (`kirin-pkg`, the store in `$KIRIN_STORE` or
//!   `~/.local/share/kirin`): `pkg:plan $p`, `pkg:build $p` (or
//!   `$p | pkg:build`), `pkg:install p`, `pkg:uninstall "name"`,
//!   `pkg:installed`, `pkg:generations`, `pkg:rollback`, `pkg:store`,
//!   `pkg:gc`. Installing goes to the profile `default`, or the one given
//!   as the second argument: `pkg:install $p os`.
//!
//! Run a file instead of the prompt with `kirin script.kirin`.

use kirin::eval::Arg;
use kirin::{Host, Interpreter, Navigation, Value, show};
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

thread_local! {
    /// Imports already evaluated, by path and content.
    static IMPORTS: std::cell::RefCell<std::collections::HashMap<(PathBuf, String), Value>> = Default::default();
}

struct HostFs {
    cwd: PathBuf,
    home: PathBuf,
    /// Where packages' relative `path` sources are: the script's folder,
    /// or the folder the prompt started in.
    base: PathBuf,
}

const PKG_COMMANDS: &[&str] = &["pkg:plan", "pkg:build", "pkg:install", "pkg:uninstall", "pkg:installed", "pkg:generations", "pkg:rollback", "pkg:store", "pkg:gc"];

fn say(line: &str) {
    eprintln!("{line}");
}

fn store() -> Result<kirin_pkg::Store, String> {
    kirin_pkg::Store::open(kirin_pkg::Store::default_root())
}

fn installed_rows(list: &[kirin_pkg::store::Installed]) -> Value {
    Value::List(list.iter().map(|i| Value::Record(vec![("name".into(), Value::Str(i.name.clone())), ("store".into(), Value::Str(i.store_name.clone()))])).collect())
}

impl HostFs {
    /// A Kirin path to a host path.
    fn resolve(&self, p: &str) -> PathBuf {
        if p == "/home" || p.starts_with("/home/") {
            self.home.join(p.trim_start_matches("/home").trim_start_matches('/'))
        } else if p.starts_with('/') {
            PathBuf::from(p)
        } else {
            self.cwd.join(p)
        }
    }

    /// A host path as a Kirin path.
    fn show_path(&self, p: &Path) -> String {
        match p.strip_prefix(&self.home) {
            Ok(rest) if rest.as_os_str().is_empty() => "/home".into(),
            Ok(rest) => format!("/home/{}", rest.display()),
            Err(_) => p.display().to_string(),
        }
    }

    fn path_arg(&self, args: &[Value], i: usize) -> Result<PathBuf, String> {
        match args.get(i) {
            None => Ok(self.cwd.clone()),
            Some(Value::Path(p) | Value::Str(p)) => Ok(self.resolve(p)),
            Some(v) => Err(format!("expected a path, got a {}", v.kind())),
        }
    }

    fn list(&self, dir: &Path) -> Result<Value, String> {
        let mut rows = Vec::new();
        let entries = std::fs::read_dir(dir).map_err(|e| format!("{}: {e}", self.show_path(dir)))?;
        let mut entries: Vec<_> = entries.flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let Ok(meta) = entry.metadata() else { continue };
            let kind = if meta.is_dir() {
                "dir"
            } else if meta.file_type().is_symlink() {
                "link"
            } else {
                "file"
            };
            let age = meta
                .modified()
                .ok()
                .and_then(|m| SystemTime::now().duration_since(m).ok())
                .map_or(0, |d| (d.as_secs() as i64) * 1_000_000_000);
            rows.push(Value::Record(vec![
                ("name".into(), Value::Str(entry.file_name().to_string_lossy().into_owned())),
                ("kind".into(), Value::Case(kind.into())),
                ("size".into(), Value::Size(if meta.is_dir() { 0 } else { meta.len() })),
                ("age".into(), Value::Duration(age)),
            ]));
        }
        Ok(Value::List(rows))
    }

    /// Files under `dir`, skipping hidden entries and build output.
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else { return };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.starts_with('.') || name == "target" || name == "node_modules" {
                continue;
            }
            let path = entry.path();
            match entry.file_type() {
                Ok(t) if t.is_dir() => Self::walk(&path, out),
                Ok(t) if t.is_file() => out.push(path),
                _ => {}
            }
        }
    }

    fn find_text(&self, pattern: &str, dir: &Path) -> Value {
        let mut files = Vec::new();
        Self::walk(dir, &mut files);
        let mut rows = Vec::new();
        for file in files {
            if std::fs::metadata(&file).map_or(true, |m| m.len() > 2_000_000) {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&file) else { continue }; // not text
            for (i, line) in text.lines().enumerate() {
                if let Some(at) = line.find(pattern) {
                    rows.push(Value::Record(vec![
                        ("file".into(), Value::Path(self.show_path(&file))),
                        ("line".into(), Value::Int(i as i128 + 1)),
                        ("column".into(), Value::Int(line[..at].chars().count() as i128 + 1)),
                        ("text".into(), Value::Str(line.trim().chars().take(120).collect())),
                    ]));
                }
            }
        }
        Value::List(rows)
    }

    fn find_file(&self, pattern: &str, dir: &Path) -> Value {
        let mut files = Vec::new();
        Self::walk(dir, &mut files);
        Value::List(
            files
                .into_iter()
                .filter(|f| f.file_name().is_some_and(|n| n.to_string_lossy().contains(pattern)))
                .map(|f| {
                    let size = std::fs::metadata(&f).map_or(0, |m| m.len());
                    Value::Record(vec![("file".into(), Value::Path(self.show_path(&f))), ("size".into(), Value::Size(size))])
                })
                .collect(),
        )
    }
}

impl HostFs {
    /// `import "./file.kirin"`: the value of another file (its last line),
    /// evaluated on its own, with paths in it relative to it. Cached by the
    /// file's content, so importing the same file twice evaluates it once.
    fn import_file(&mut self, spec: &str) -> Result<Value, String> {
        let (path, src) = match spec.strip_prefix("kirin:") {
            Some(module) => {
                let src = kirin_pkg::std_module(module).ok_or_else(|| format!("there's no standard module `{module}` (there is: build)"))?;
                (PathBuf::from(format!("kirin:{module}")), src.to_string())
            }
            None => {
                let path = if Path::new(spec).is_absolute() { PathBuf::from(spec) } else { self.base.join(spec) };
                let src = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
                (path, src)
            }
        };
        let key = (path.clone(), src.clone());
        if let Some(v) = IMPORTS.with(|c| c.borrow().get(&key).cloned()) {
            return Ok(v);
        }
        let base = path.parent().filter(|p| !p.as_os_str().is_empty()).map(Path::to_path_buf).unwrap_or_else(|| self.base.clone());
        let mut k = Interpreter::new(HostFs { cwd: self.cwd.clone(), home: self.home.clone(), base });
        let v = k.run_named(&path.display().to_string(), &src).map_err(|e| format!("in {}:\n{}", path.display(), e.render(&src)))?;
        IMPORTS.with(|c| c.borrow_mut().insert(key, v.clone()));
        Ok(v)
    }

    /// A `pkg:` command.
    fn package(&self, name: &str, input: Value, args: &[Value]) -> Result<Value, String> {
        // The package: piped in, or the first argument.
        let (value, rest) = match input {
            Value::Nothing => (args.first().cloned(), args.get(1..).unwrap_or(&[])),
            v => (Some(v), args),
        };
        let pkg = || -> Result<kirin_pkg::Package, String> {
            kirin_pkg::Package::from_value(value.as_ref().ok_or(format!("`{name}` needs a package: {name} $p, or $p | {name}"))?, &self.base)
        };
        let profile = match rest.first() {
            Some(Value::Str(p)) => p.clone(),
            _ => "default".into(),
        };
        let store = store()?;
        match name {
            "pkg:plan" => {
                let p = pkg()?;
                let missing: Vec<Value> = p.closure().into_iter().filter(|q| !store.has(q)).map(|q| Value::Str(q.store_name())).collect();
                Ok(Value::Record(vec![
                    ("name".into(), Value::Str(p.full_name())),
                    ("path".into(), Value::Path(store.path_of(&p).display().to_string())),
                    ("built".into(), Value::Bool(missing.is_empty())),
                    ("to-build".into(), Value::List(missing)),
                    ("derivation".into(), Value::Str(p.derivation())),
                ]))
            }
            "pkg:build" => store.realize(&pkg()?, &mut say).map(|b| Value::Path(b.path.display().to_string())),
            "pkg:install" => {
                let p = pkg()?;
                let n = store.install(&profile, &p, &mut say)?;
                Ok(Value::Str(format!("{} installed in {profile} (generation {n})", p.full_name())))
            }
            "pkg:uninstall" => match args.first() {
                Some(Value::Str(n)) => {
                    let profile = match args.get(1) {
                        Some(Value::Str(p)) => p.clone(),
                        _ => "default".into(),
                    };
                    store.uninstall(&profile, n).map(|g| Value::Str(format!("removed {n} from {profile} (generation {g})")))
                }
                _ => Err("`pkg:uninstall` needs the package's name: pkg:uninstall doom".into()),
            },
            "pkg:installed" => {
                let profile = match args.first() {
                    Some(Value::Str(p)) => p.clone(),
                    _ => "default".into(),
                };
                store.installed(&profile).map(|l| installed_rows(&l))
            }
            "pkg:generations" => {
                let profile = match args.first() {
                    Some(Value::Str(p)) => p.clone(),
                    _ => "default".into(),
                };
                Ok(Value::List(
                    store
                        .generations(&profile)?
                        .into_iter()
                        .map(|g| {
                            Value::Record(vec![
                                ("number".into(), Value::Int(g.number as i128)),
                                ("current".into(), Value::Bool(g.current)),
                                ("packages".into(), Value::List(g.packages.into_iter().map(|i| Value::Str(i.name)).collect())),
                            ])
                        })
                        .collect(),
                ))
            }
            "pkg:rollback" => {
                let profile = match args.first() {
                    Some(Value::Str(p)) => p.clone(),
                    _ => "default".into(),
                };
                store.rollback(&profile).map(|g| Value::Str(format!("{profile} is at generation {g}")))
            }
            "pkg:store" => Ok(Value::List(
                store.list()?.into_iter().map(|(n, size)| Value::Record(vec![("name".into(), Value::Str(n)), ("size".into(), Value::Size(size))])).collect(),
            )),
            "pkg:gc" => store.collect_garbage().map(|r| Value::List(r.into_iter().map(Value::Str).collect())),
            _ => unreachable!(),
        }
    }
}

impl Host for HostFs {
    fn command(&mut self, name: &str, input: Value, args: Vec<Value>, _flags: &[String]) -> Option<Result<Value, String>> {
        if PKG_COMMANDS.contains(&name) {
            return Some(self.package(name, input, &args));
        }
        let pattern = |i: usize| match args.get(i) {
            Some(Value::Str(s)) => Ok(s.clone()),
            _ => Err(format!("`{name}` needs a pattern string: {name} \"TODO\"")),
        };
        Some(match name {
            "list" => self.path_arg(&args, 0).and_then(|d| self.list(&d)),
            "here" => Ok(Value::Path(self.show_path(&self.cwd))),
            "read" => self.path_arg(&args, 0).and_then(|p| std::fs::read_to_string(&p).map(Value::Str).map_err(|e| format!("{e}"))),
            "find:text" => pattern(0).and_then(|p| Ok(self.find_text(&p, &self.path_arg(&args, 1)?))),
            "find:file" => pattern(0).and_then(|p| Ok(self.find_file(&p, &self.path_arg(&args, 1)?))),
            "find:all" => pattern(0).and_then(|p| {
                let dir = self.path_arg(&args, 1)?;
                Ok(Value::Record(vec![("files".into(), self.find_file(&p, &dir)), ("text".into(), self.find_text(&p, &dir))]))
            }),
            _ => return None,
        })
    }

    fn import(&mut self, spec: &str) -> Result<Value, String> {
        self.import_file(spec)
    }

    fn signature(&self, name: &str) -> Option<Vec<Arg>> {
        Some(match name {
            "list" => vec![Arg::path("dir").optional()],
            "read" => vec![Arg::path("file")],
            "here" => vec![],
            "find:text" | "find:file" | "find:all" => vec![Arg::text("pattern"), Arg::path("dir").optional()],
            _ => return None,
        })
    }

    fn is_command(&self, name: &str) -> bool {
        matches!(name, "list" | "here" | "read" | "find:text" | "find:file" | "find:all") || PKG_COMMANDS.contains(&name)
    }

    fn navigate(&mut self, to: Navigation) -> Result<(), String> {
        let target = match to {
            Navigation::Into(p) => self.resolve(p),
            Navigation::Up(n) => {
                let mut p = self.cwd.clone();
                for _ in 0..n {
                    p.pop();
                }
                p
            }
        };
        if !target.is_dir() {
            return Err(format!("{} isn't a directory", self.show_path(&target)));
        }
        self.cwd = target.canonicalize().map_err(|e| e.to_string())?;
        Ok(())
    }
}

/// A record of tables (like `find:all`) prints as sections.
fn print_value(v: &Value) {
    match v {
        Value::Record(fields) if !fields.is_empty() && fields.iter().all(|(_, v)| matches!(v, Value::List(_))) => {
            for (name, rows) in fields {
                let count = if let Value::List(r) = rows { r.len() } else { 0 };
                println!("{name} ── {count} {}", if count == 1 { "match" } else { "matches" });
                let shown = show(rows);
                if !shown.is_empty() {
                    println!("{shown}");
                }
                println!();
            }
        }
        v => {
            let shown = show(v);
            if !shown.is_empty() {
                println!("{shown}");
            }
        }
    }
}

fn main() {
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"));
    let cwd = std::env::current_dir().unwrap_or_else(|_| home.clone());
    let script = std::env::args().nth(1);
    let base = script.as_ref().and_then(|f| Path::new(f).canonicalize().ok()).and_then(|f| f.parent().map(Path::to_path_buf)).unwrap_or_else(|| cwd.clone());
    let mut shell = Interpreter::new(HostFs { cwd, home, base });

    if let Some(file) = script {
        let src = std::fs::read_to_string(&file).unwrap_or_else(|e| {
            eprintln!("{file}: {e}");
            std::process::exit(1)
        });
        match shell.run(&src) {
            Ok(v) => print_value(&v),
            Err(e) => {
                eprintln!("{}", e.render(&src));
                std::process::exit(1);
            }
        }
        return;
    }

    let stdin = std::io::stdin();
    let mut lines = stdin.lock().lines();
    let mut pending = String::new();
    loop {
        let prompt = if pending.is_empty() { format!("{} » ", shell.host.show_path(&shell.host.cwd)) } else { "… ".into() };
        print!("{prompt}");
        let _ = std::io::stdout().flush();
        let Some(Ok(line)) = lines.next() else {
            println!();
            break;
        };
        pending.push_str(&line);
        pending.push('\n');
        // An unfinished block or string: keep reading.
        if let Err(e) = kirin::parse(&pending) {
            if e.message.contains("end of input") || e.message.contains("unterminated") {
                continue;
            }
        }
        let src = std::mem::take(&mut pending);
        match shell.run(&src) {
            Ok(v) => print_value(&v),
            Err(e) => eprintln!("{}", e.render(&src)),
        }
    }
}
