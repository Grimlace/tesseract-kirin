//! Kirin build steps (decisions D2): a block, run by the builder in the
//! unpacked sources, the same on the development machine and on the OS.
//!
//! The block sees `$out` (where the output goes), `$src` (the sources),
//! each input by name (its store path) and the package's `env`. Commands:
//!
//! | command               |                                                    |
//! |-----------------------|----------------------------------------------------|
//! | `mkdir path…`         | make directories, with their parents               |
//! | `copy from… to`       | copy files or trees (links stay links); into `to` if it's a directory |
//! | `write path text`     | a file with that text                              |
//! | `read path`           | a file's text                                      |
//! | `exists path`         | whether it's there                                 |
//! | `glob pattern…`       | paths matching (`*` in a name, `**` for any depth), sorted; a `!pattern` takes its matches out |
//! | `list [dir]`          | a directory's names, sorted                        |
//! | `run program args…`   | run a program (also: any other command name)       |
//! | `parallel commands`   | run each (a list: program and arguments), `$JOBS` at a time |
//! | `> dir`               | move into a directory (`<` back up)                |
//!
//! A program runs in the current directory with the build's environment
//! only; lists among its arguments spread out (`clang ...$flags` is
//! `clang $flags`); what it prints goes to the build's log, and its
//! standard output, trimmed, is the command's value. A program that
//! fails fails the step.

use kirin::eval::{Arg, ArgKind};
use kirin::{Host, Interpreter, Navigation, Value};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::rc::Rc;

struct Builder<'a> {
    dir: PathBuf,
    env: &'a [(String, String)],
    log: &'a fs::File,
}

fn text(v: &Value) -> Result<String, String> {
    match v {
        Value::Str(s) | Value::Path(s) => Ok(s.clone()),
        Value::Int(i) => Ok(i.to_string()),
        Value::Bool(b) => Ok(b.to_string()),
        Value::Float(f) => Ok(f.to_string()),
        other => Err(format!("expected text or a path, got a {}", other.kind())),
    }
}

/// Arguments as words: lists spread out.
fn words(args: &[Value]) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    for a in args {
        match a {
            Value::List(items) => out.extend(words(items)?),
            Value::Nothing => {}
            v => out.push(text(v)?),
        }
    }
    Ok(out)
}

/// Whether `name` matches `pattern` (`*` is any run of characters).
fn matches(pattern: &str, name: &str) -> bool {
    match pattern.split_once('*') {
        None => pattern == name,
        Some((head, rest)) => {
            let Some(after) = name.strip_prefix(head) else { return false };
            (0..=after.len()).filter(|&i| after.is_char_boundary(i)).any(|i| matches(rest, &after[i..]))
        }
    }
}

fn glob_in(dir: &Path, shown: &str, parts: &[&str], out: &mut Vec<String>) -> std::io::Result<()> {
    let Some((first, rest)) = parts.split_first() else {
        out.push(shown.to_string());
        return Ok(());
    };
    let join = |name: &str| if shown.is_empty() { name.to_string() } else { format!("{shown}/{name}") };
    if *first == "**" {
        // Zero directories, or one more and still `**`.
        glob_in(dir, shown, rest, out)?;
        for e in fs::read_dir(dir)?.flatten() {
            if e.file_type().is_ok_and(|t| t.is_dir()) {
                let name = e.file_name().to_string_lossy().into_owned();
                glob_in(&e.path(), &join(&name), parts, out)?;
            }
        }
        return Ok(());
    }
    if !first.contains('*') {
        let p = dir.join(first);
        if fs::symlink_metadata(&p).is_ok() {
            glob_in(&p, &join(first), rest, out)?;
        }
        return Ok(());
    }
    for e in fs::read_dir(dir)?.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if matches(first, &name) && (rest.is_empty() || e.file_type().is_ok_and(|t| t.is_dir())) {
            glob_in(&e.path(), &join(&name), rest, out)?;
        }
    }
    Ok(())
}

fn copy(from: &Path, to: &Path) -> std::io::Result<()> {
    let meta = fs::symlink_metadata(from)?;
    if meta.file_type().is_symlink() {
        return crate::platform::symlink(&fs::read_link(from)?, to);
    }
    if meta.is_dir() {
        fs::create_dir_all(to)?;
        for e in fs::read_dir(from)? {
            let e = e?;
            copy(&e.path(), &to.join(e.file_name()))?;
        }
        return Ok(());
    }
    fs::copy(from, to).map(drop)
}

impl Builder<'_> {
    fn path(&self, v: &Value) -> Result<PathBuf, String> {
        Ok(self.dir.join(text(v)?))
    }

    fn run(&mut self, program: &str, args: &[String]) -> Result<Value, String> {
        run_program(&self.dir, self.env, self.log, program, args)
    }

    /// `patterns`' matches, less those of the `!` ones, sorted.
    fn glob(&self, patterns: &[String]) -> Result<Vec<String>, String> {
        let one = |pattern: &str| -> Result<Vec<String>, String> {
            let parts: Vec<&str> = pattern.split('/').filter(|p| !p.is_empty() && *p != ".").collect();
            let (root, shown) = if pattern.starts_with('/') { (PathBuf::from("/"), "/".to_string()) } else { (self.dir.clone(), String::new()) };
            let mut found = Vec::new();
            glob_in(&root, shown.trim_end_matches('/'), &parts, &mut found).map_err(|e| format!("glob {pattern}: {e}"))?;
            // An absolute pattern finds absolute paths.
            if pattern.starts_with('/') {
                for f in &mut found {
                    f.insert(0, '/');
                }
            }
            Ok(found)
        };
        let mut found = std::collections::BTreeSet::new();
        let mut out = std::collections::BTreeSet::new();
        for p in patterns {
            match p.strip_prefix('!') {
                Some(not) => out.extend(one(not)?),
                None => found.extend(one(p)?),
            }
        }
        Ok(found.into_iter().filter(|f| !out.contains(f)).collect())
    }

    /// Run `commands` (each a program and its arguments), `$JOBS` at a
    /// time; each one's output goes to the log whole, when it's done.
    fn parallel(&self, commands: Vec<Vec<String>>) -> Result<(), String> {
        let jobs = self.env.iter().find(|(n, _)| n == "JOBS").and_then(|(_, v)| v.parse().ok()).unwrap_or(1usize).max(1);
        let next = std::sync::Mutex::new(commands.into_iter());
        let failed = std::sync::Mutex::new(None::<String>);
        std::thread::scope(|scope| {
            for _ in 0..jobs {
                scope.spawn(|| {
                    loop {
                        if failed.lock().unwrap().is_some() {
                            return;
                        }
                        let Some(words) = next.lock().unwrap().next() else { return };
                        let Some((program, args)) = words.split_first() else { continue };
                        let mut log = Vec::new();
                        let result = run_program(&self.dir, self.env, &mut log, program, args);
                        let _ = (&*self.log).write_all(&log);
                        if let Err(e) = result {
                            failed.lock().unwrap().get_or_insert(e);
                        }
                    }
                });
            }
        });
        failed.into_inner().unwrap().map_or(Ok(()), Err)
    }
}

/// Run `program` in `dir` with only `env`; what it says goes to `log`; its
/// standard output, trimmed, is the value.
fn run_program(dir: &Path, env: &[(String, String)], mut log: impl Write, program: &str, args: &[String]) -> Result<Value, String> {
    let _ = writeln!(log, "$ {program} {}", args.join(" "));
    let mut cmd = Command::new(program);
    cmd.args(args).current_dir(dir).env_clear().stdin(Stdio::null());
    for (n, v) in env {
        cmd.env(n, v);
    }
    let out = cmd.output().map_err(|e| format!("`{program}`: {e}"))?;
    let _ = log.write_all(&out.stdout);
    let _ = log.write_all(&out.stderr);
    if !out.status.success() {
        let said = String::from_utf8_lossy(&out.stderr);
        let last: Vec<&str> = said.lines().rev().take(5).collect();
        let last: Vec<&str> = last.into_iter().rev().collect();
        return Err(format!("`{program} {}` failed ({}){}{}", args.join(" "), out.status, if last.is_empty() { "" } else { ":\n" }, last.join("\n")));
    }
    Ok(Value::Str(String::from_utf8_lossy(&out.stdout).trim().to_string()))
}

impl Host for Builder<'_> {
    fn command(&mut self, name: &str, _input: Value, args: Vec<Value>, _flags: &[String]) -> Option<Result<Value, String>> {
        let one = |args: &[Value]| -> Result<Value, String> { args.first().cloned().ok_or_else(|| format!("`{name}` needs an argument")) };
        Some((|| match name {
            "mkdir" => {
                for a in &args {
                    fs::create_dir_all(self.path(a)?).map_err(|e| format!("mkdir {}: {e}", text(a).unwrap_or_default()))?;
                }
                Ok(Value::Nothing)
            }
            "copy" | "cp" => {
                let Some((to, from)) = args.split_last().filter(|(_, f)| !f.is_empty()) else { return Err("`copy` needs what to copy and where: copy from… to".into()) };
                let to = self.path(to)?;
                // Lists spread out: `copy $files $out/share`.
                for f in words(from)? {
                    let from = self.dir.join(&f);
                    let dest = if to.is_dir() { to.join(from.file_name().unwrap_or_default()) } else { to.clone() };
                    copy(&from, &dest).map_err(|e| format!("copy {}: {e}", from.display()))?;
                }
                Ok(Value::Nothing)
            }
            "write" => {
                let [path, content] = &args[..] else { return Err("`write` takes a path and the text: write path text".into()) };
                let path = self.path(path)?;
                if let Some(parent) = path.parent() {
                    fs::create_dir_all(parent).map_err(|e| e.to_string())?;
                }
                fs::write(&path, text(content)?).map_err(|e| format!("write {}: {e}", path.display()))?;
                Ok(Value::Nothing)
            }
            "read" => fs::read_to_string(self.path(&one(&args)?)?).map(Value::Str).map_err(|e| format!("read: {e}")),
            "exists" => Ok(Value::Bool(fs::symlink_metadata(self.path(&one(&args)?)?).is_ok())),
            "glob" => {
                let patterns = words(&args)?;
                if patterns.is_empty() {
                    return Err("`glob` needs a pattern: glob \"src/*.c\"".into());
                }
                Ok(Value::List(self.glob(&patterns)?.into_iter().map(Value::Path).collect()))
            }
            "parallel" => {
                let Some(Value::List(items)) = args.first() else { return Err("`parallel` takes a list of commands: parallel [[program, args…], …]".into()) };
                let commands = items.iter().map(|c| words(std::slice::from_ref(c))).collect::<Result<Vec<_>, _>>()?;
                self.parallel(commands).map(|()| Value::Nothing)
            }
            "list" => {
                let dir = match args.first() {
                    Some(a) => self.path(a)?,
                    None => self.dir.clone(),
                };
                let mut names: Vec<String> = fs::read_dir(&dir).map_err(|e| format!("list {}: {e}", dir.display()))?.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
                names.sort();
                Ok(Value::List(names.into_iter().map(Value::Str).collect()))
            }
            "run" => {
                let words = words(&args)?;
                let Some((program, rest)) = words.split_first() else { return Err("`run` needs a program".into()) };
                self.run(program, rest)
            }
            program => self.run(program, &words(&args)?),
        })())
    }

    fn navigate(&mut self, to: Navigation) -> Result<(), String> {
        match to {
            Navigation::Into(dir) => {
                let next = self.dir.join(dir);
                if !next.is_dir() {
                    return Err(format!("{} isn't a directory", next.display()));
                }
                self.dir = next;
            }
            Navigation::Up(n) => {
                for _ in 0..n {
                    self.dir.pop();
                }
            }
        }
        Ok(())
    }

    fn signature(&self, name: &str) -> Option<Vec<Arg>> {
        let path = |n| Arg { name: n, kind: ArgKind::Path, optional: false };
        Some(match name {
            "read" | "exists" => vec![path("path")],
            "write" => vec![path("path"), Arg { name: "text", kind: ArgKind::Any, optional: false }],
            _ => return None,
        })
    }

    fn is_command(&self, _name: &str) -> bool {
        // Any name is a program.
        true
    }
}

/// Run a Kirin step: `code` (a block, from [`crate::Step::Kirin`]) in
/// `dir`, with the build's variables (`env`: `out`, `src`, the inputs, the
/// package's `env`) bound in it.
pub fn run(code: &Value, dir: &Path, env: &[(String, String)], log: &fs::File) -> Result<(), String> {
    let Value::Closure(closure) = code else { return Err("a Kirin step is a block".into()) };
    // The builder's names win over the file's.
    let mut step = (**closure).clone();
    for (n, v) in env {
        let value = if ["out", "src", "PATH", "HOME", "TMPDIR"].contains(&n.as_str()) || v.starts_with('/') { Value::Path(v.clone()) } else { Value::Str(v.clone()) };
        step.captured.push((n.clone(), value));
    }
    let mut interpreter = Interpreter::new(Builder { dir: dir.to_path_buf(), env, log });
    interpreter.call_closure(&Rc::new(step), Vec::new(), &(0..0)).map(drop).map_err(|e| match &closure.source {
        Some(source) => e.render(&source.text),
        None => e.message,
    })
}
