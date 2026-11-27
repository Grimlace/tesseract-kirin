//! The builder service (decisions D3, D4): served as
//! `os:builder/builder.builder`, the only program whose files connection
//! may change `/store` (the files service's `builder` role, which init
//! gives it alone).
//!
//! A client hands over a package as a folder, the way a flake is one: it
//! puts the folder's files in this connection's staging area
//! (`/system/kirin/staging/<n>`), then asks to `run` a Kirin script from
//! it. The script runs here, with imports from the staging area (and the
//! `kirin:` modules) and the `pkg:` commands on the system's store, and
//! nothing else: no files outside the staging area, no programs (build
//! steps run programs, as the builder). What it gives and what it said go
//! back. Requests are served one at a time.
//!
//! Startup handle 0: the service. The namespace: `/` (files, as the
//! builder), and what builds need (`fetch`, …), which build steps' programs
//! get too.

use kirin::{Host, Interpreter, Navigation, Value};
use rt::protocol::interfaces::builder::{self, Outcome};
use rt::protocol::{Event, Key, Server};
use std::collections::BTreeMap;
use std::fs;
use std::io::{Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};

const STAGING: &str = "/system/kirin/staging";

/// `rel` inside `root`: no `..`, not absolute.
fn inside(root: &Path, rel: &str) -> Result<PathBuf, String> {
    let mut out = root.to_path_buf();
    for c in Path::new(rel).components() {
        match c {
            Component::Normal(n) => out.push(n),
            Component::CurDir => {}
            _ => return Err(format!("`{rel}` leaves the staging area")),
        }
    }
    Ok(out)
}

/// Kirin for a script run: imports from the staging area, `pkg:` commands.
struct Run<'a> {
    staging: &'a Path,
    /// The folder of the file being run (imports and path sources are
    /// relative to it).
    base: PathBuf,
    said: &'a mut Vec<String>,
}

impl Host for Run<'_> {
    fn command(&mut self, name: &str, input: Value, args: Vec<Value>, _flags: &[String]) -> Option<Result<Value, String>> {
        if !kirin_pkg::commands::COMMANDS.contains(&name) {
            return Some(Err(format!("`{name}` isn't available in the builder: only the pkg: commands are")));
        }
        let store = match kirin_pkg::Store::system("/") {
            Ok(s) => s,
            Err(e) => return Some(Err(e)),
        };
        let said = &mut *self.said;
        Some(kirin_pkg::commands::run(name, input, &args, &self.base, &store, &mut |line: &str| said.push(line.to_string())))
    }

    fn navigate(&mut self, _to: Navigation) -> Result<(), String> {
        Err("there's no moving around in the builder".into())
    }

    fn import(&mut self, spec: &str) -> Result<Value, String> {
        let (path, src) = match spec.strip_prefix("kirin:") {
            Some(module) => (PathBuf::from(spec), kirin_pkg::std_module(module).ok_or_else(|| format!("there's no standard module `{module}`"))?.to_string()),
            None => {
                let path = self.base.join(spec);
                // Lexically inside, and nothing in the staging area is a
                // link out (links are kept as staged; they're followed in
                // the files service's view of the builder's tree).
                let normal = fs::canonicalize(&path).map_err(|e| format!("{spec}: {e}"))?;
                if !normal.starts_with(self.staging) {
                    return Err(format!("`{spec}` is outside the package's folder"));
                }
                let src = fs::read_to_string(&normal).map_err(|e| format!("{spec}: {e}"))?;
                (normal, src)
            }
        };
        let base = path.parent().filter(|_| !spec.starts_with("kirin:")).map(Path::to_path_buf).unwrap_or_else(|| self.base.clone());
        let mut k = Interpreter::new(Run { staging: self.staging, base, said: self.said });
        k.run_named(&path.display().to_string(), &src).map_err(|e| format!("in {spec}:\n{}", e.render(&src)))
    }

    fn is_command(&self, name: &str) -> bool {
        kirin_pkg::commands::COMMANDS.contains(&name)
    }
}

/// One connection's staging area.
struct Front<'a> {
    staging: &'a Path,
}

impl builder::Builder for Front<'_> {
    fn begin(&mut self) -> Result<(), String> {
        if self.staging.exists() {
            fs::remove_dir_all(self.staging).map_err(|e| format!("clearing the staging area: {e}"))?;
        }
        fs::create_dir_all(self.staging).map_err(|e| format!("making the staging area: {e}"))
    }

    fn put(&mut self, path: String, offset: u64, data: Vec<u8>) -> Result<(), String> {
        let at = inside(self.staging, &path)?;
        if let Some(parent) = at.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("{path}: {e}"))?;
        }
        let mut f = fs::OpenOptions::new().write(true).create(true).truncate(offset == 0).open(&at).map_err(|e| format!("{path}: {e}"))?;
        f.seek(SeekFrom::Start(offset)).map_err(|e| format!("{path}: {e}"))?;
        f.write_all(&data).map_err(|e| format!("{path}: {e}"))
    }

    fn link(&mut self, path: String, target: String) -> Result<(), String> {
        let at = inside(self.staging, &path)?;
        if let Some(parent) = at.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("{path}: {e}"))?;
        }
        #[allow(deprecated)]
        fs::soft_link(&target, &at).map_err(|e| format!("{path}: {e}"))
    }

    fn run(&mut self, file: String) -> Result<Outcome, String> {
        let at = inside(self.staging, &file)?;
        let src = fs::read_to_string(&at).map_err(|e| format!("{file}: {e}"))?;
        let mut said = Vec::new();
        let base = at.parent().map(Path::to_path_buf).unwrap_or_else(|| self.staging.to_path_buf());
        let value = {
            let mut k = Interpreter::new(Run { staging: self.staging, base, said: &mut said });
            k.run_named(&file, &src).map_err(|e| e.render(&src))
        };
        match value {
            Ok(v) => Ok(Outcome { value: kirin::show(&v), said }),
            Err(e) => Err(if said.is_empty() { e } else { format!("{}\n{e}", said.join("\n")) }),
        }
    }
}

fn main() {
    let Some(service) = rt::startup_handle(0) else {
        eprintln!("builder: needs a service");
        std::process::exit(1);
    };
    let Ok(mut server) = Server::serve(rt::ipc::Service(service)) else {
        eprintln!("builder: can't serve");
        std::process::exit(1);
    };
    // The system's store and staging areas, made if missing.
    if let Err(e) = kirin_pkg::Store::system("/").and_then(|_| fs::create_dir_all(STAGING).map_err(|e| e.to_string())) {
        eprintln!("builder: {e}");
        std::process::exit(1);
    }
    let mut areas: BTreeMap<Key, PathBuf> = BTreeMap::new();
    let mut next = 0u64;
    loop {
        match server.next() {
            Ok(Some(Event::Connected { key, label })) => {
                next += 1;
                areas.insert(key, Path::new(STAGING).join(next.to_string()));
                println!("builder: {label} connected");
            }
            Ok(Some(Event::Disconnected { key })) => {
                if let Some(dir) = areas.remove(&key) {
                    let _ = fs::remove_dir_all(dir);
                }
            }
            Ok(Some(Event::Request(request))) => {
                let Some(staging) = areas.get(&request.key) else { continue };
                let reply = builder::serve_builder(&mut Front { staging }, &request.message);
                let _ = server.reply(request.key, reply);
            }
            Ok(Some(_)) => {}
            Ok(None) => return,
            Err(e) => {
                eprintln!("builder: {e:?}");
                std::process::exit(1);
            }
        }
    }
}
