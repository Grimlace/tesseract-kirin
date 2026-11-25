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
//! - `> path`, `<`, `<<<` to move around; Ctrl-D to leave.
//!
//! Run a file instead of the prompt with `kirin script.kirin`.

use kirin::{Host, Interpreter, Navigation, Value, show};
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

struct HostFs {
    cwd: PathBuf,
    home: PathBuf,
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

impl Host for HostFs {
    fn command(&mut self, name: &str, _input: Value, args: Vec<Value>, _flags: &[String]) -> Option<Result<Value, String>> {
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

    fn is_command(&self, name: &str) -> bool {
        matches!(name, "list" | "here" | "read" | "find:text" | "find:file" | "find:all")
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
    let mut shell = Interpreter::new(HostFs { cwd, home });

    if let Some(file) = std::env::args().nth(1) {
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
