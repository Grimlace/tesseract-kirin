//! The store and the builder.
//!
//! Its own layout, under a folder (`$KIRIN_STORE`, or on the development
//! machine `~/.local/share/kirin`):
//!
//! ```text
//! <root>/store/<hash>-<name>-<version>        an output, read-only
//! <root>/store/<hash>-<name>-<version>.drv    the derivation it came from
//! <root>/sources/<sha256>-<file>               fetched sources, checked
//! <root>/build/<hash>/                         a build in progress
//! <root>/logs/<hash>-<name>-<version>.log      what the steps printed
//! <root>/profiles/<profile> -> <profile>-<n>   what's installed, by generation
//! ```
//!
//! and the **system's** (decisions D3), on the OS (`/`): outputs in
//! `/store`, what building needs in `/system/kirin` (`sources`, `build`,
//! `logs`, and the derivations in `drv`: next to the outputs they'd share
//! their hash, which the store's reference scan goes by), generations in
//! `/system/profiles/<profile>-<n>`, and the profile `os` is
//! `/system/profile`, which the files service reads (an app's `/app`).
//!
//! An output exists exactly when its build finished: while building, a
//! marker sits next to it, and a failed or interrupted build is removed.
//! Steps run in the unpacked sources (`sh -eu` on the development machine,
//! the step runner on the OS: `platform`), with an environment made from
//! scratch: `$out`, one variable per input (its store path), the
//! package's `env`, and a `PATH` of the inputs' `bin` folders before the
//! machine's own, with its rustup and cargo homes (not sandboxed yet: host
//! tools are reachable).

use crate::package::{Origin, Package, Source, Step};
use crate::platform::{self, remove_tree, set_read_only};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

pub struct Store {
    pub root: PathBuf,
    store: PathBuf,
    sources: PathBuf,
    build: PathBuf,
    logs: PathBuf,
    drvs: PathBuf,
    profiles: PathBuf,
    /// The system's layout: profile `os` is `<root>/system/profile`.
    system: bool,
}

/// The result of realizing a package.
#[derive(Debug)]
pub struct Built {
    pub path: PathBuf,
    /// The store names built now (the rest were there already).
    pub built: Vec<String>,
}

/// One installed package in a profile generation.
#[derive(Clone, Debug, PartialEq)]
pub struct Installed {
    pub name: String,
    pub store_name: String,
}

#[derive(Debug)]
pub struct Generation {
    pub number: u32,
    pub current: bool,
    pub packages: Vec<Installed>,
}

fn io_err(what: impl std::fmt::Display) -> impl FnOnce(io::Error) -> String {
    move |e| format!("{what}: {e}")
}

impl Store {
    /// The store in its own layout under `root`.
    pub fn open(root: impl Into<PathBuf>) -> Result<Store, String> {
        let root = root.into();
        let store = Store {
            store: root.join("store"),
            sources: root.join("sources"),
            build: root.join("build"),
            logs: root.join("logs"),
            drvs: root.join("store"),
            profiles: root.join("profiles"),
            root,
            system: false,
        };
        store.make_dirs()?;
        Ok(store)
    }

    /// The system's store, the OS's own layout under `root` (`/` on it).
    pub fn system(root: impl Into<PathBuf>) -> Result<Store, String> {
        let root = root.into();
        let kirin = root.join("system/kirin");
        let store = Store {
            store: root.join("store"),
            sources: kirin.join("sources"),
            build: kirin.join("build"),
            logs: kirin.join("logs"),
            drvs: kirin.join("drv"),
            profiles: root.join("system/profiles"),
            root,
            system: true,
        };
        store.make_dirs()?;
        store.migrate()?;
        Ok(store)
    }

    /// `$KIRIN_STORE` in its own layout; else on the OS the system's
    /// store, and on the development machine `~/.local/share/kirin`.
    pub fn default_store() -> Result<Store, String> {
        if std::env::var_os("KIRIN_STORE").is_none() && cfg!(target_os = "tesseract") {
            return Store::system("/");
        }
        Store::open(Store::default_root())
    }

    fn make_dirs(&self) -> Result<(), String> {
        for d in [&self.store, &self.sources, &self.build, &self.logs, &self.drvs, &self.profiles] {
            fs::create_dir_all(d).map_err(io_err(d.display()))?;
        }
        Ok(())
    }

    /// A system profile from before generations (`/system/profile` a
    /// directory of files naming store paths) becomes generation 1.
    fn migrate(&self) -> Result<(), String> {
        let old = self.profile_link("os");
        let Ok(meta) = fs::symlink_metadata(&old) else { return Ok(()) };
        if !meta.is_dir() {
            return Ok(());
        }
        let mut packages = Vec::new();
        for e in fs::read_dir(&old).map_err(io_err(old.display()))?.flatten() {
            let text = fs::read_to_string(e.path()).unwrap_or_default();
            if let Some(store_name) = text.trim().strip_prefix("/store/") {
                packages.push(Installed { name: e.file_name().to_string_lossy().into_owned(), store_name: store_name.into() });
            }
        }
        fs::remove_dir_all(&old).map_err(io_err(old.display()))?;
        self.switch("os", &packages).map(drop)
    }

    /// `$KIRIN_STORE`, or `~/.local/share/kirin`.
    pub fn default_root() -> PathBuf {
        if let Some(r) = std::env::var_os("KIRIN_STORE") {
            return r.into();
        }
        let data = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).or_else(|| std::env::var_os("HOME").map(|h| Path::new(&h).join(".local/share")));
        data.unwrap_or_else(|| "/tmp".into()).join("kirin")
    }

    pub fn path_of(&self, p: &Package) -> PathBuf {
        self.store.join(p.store_name())
    }

    fn marker(&self, store_name: &str) -> PathBuf {
        self.build.join(format!("{store_name}.building"))
    }

    /// Whether `p` is built.
    pub fn has(&self, p: &Package) -> bool {
        let name = p.store_name();
        self.store.join(&name).exists() && !self.marker(&name).exists()
    }

    /// Build `p` and whatever under it isn't built yet. `say` hears what's
    /// happening, a line at a time.
    pub fn realize(&self, p: &Package, say: &mut dyn FnMut(&str)) -> Result<Built, String> {
        let mut built = Vec::new();
        for q in p.closure() {
            if self.has(q) {
                continue;
            }
            say(&format!("building {}", q.store_name()));
            self.build_one(q, say)?;
            built.push(q.store_name());
        }
        Ok(Built { path: self.path_of(p), built })
    }

    /// A fetched source, from the cache or the network, checked.
    fn fetch(&self, url: &str, sha256: &str, say: &mut dyn FnMut(&str)) -> Result<PathBuf, String> {
        let file = url.rsplit('/').next().filter(|f| !f.is_empty()).unwrap_or("source");
        let file: String = file.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') { c } else { '_' }).collect();
        let cached = self.sources.join(format!("{sha256}-{file}"));
        if cached.exists() {
            return Ok(cached);
        }
        say(&format!("fetching {url}"));
        let partial = cached.with_extension("part");
        if let Err(e) = platform::fetch(url, &partial) {
            let _ = fs::remove_file(&partial);
            return Err(e);
        }
        let got = sha256_file(&partial).map_err(io_err(partial.display()))?;
        if got != sha256 {
            let _ = fs::remove_file(&partial);
            return Err(format!("{url} isn't what the package says:\n  expected sha256 {sha256}\n  got      sha256 {got}"));
        }
        fs::rename(&partial, &cached).map_err(io_err(cached.display()))?;
        Ok(cached)
    }

    /// Put a source in the build directory.
    fn place(&self, source: &Source, file: &Path, build: &Path, n: usize) -> Result<(), String> {
        let dest = build.join("src").join(&source.dest);
        fs::create_dir_all(&dest).map_err(io_err(dest.display()))?;
        if file.is_dir() {
            return copy_tree(file, &dest).map_err(io_err(file.display()));
        }
        let name = file.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default();
        // Fetched files are cached as `<sha256>-<name>`.
        let name = match &source.origin {
            Origin::Url { sha256, .. } => name.strip_prefix(&format!("{sha256}-")).unwrap_or(&name).to_string(),
            Origin::Path { .. } => name,
        };
        let archive = [".tar.gz", ".tgz", ".tar.xz", ".txz", ".tar.bz2", ".tar.zst", ".tar", ".zip"].iter().any(|e| name.ends_with(e));
        if !(source.unpack && archive) {
            fs::copy(file, dest.join(&name)).map_err(io_err(file.display()))?;
            return Ok(());
        }
        let tmp = build.join(format!("unpack-{n}"));
        fs::create_dir_all(&tmp).map_err(io_err(tmp.display()))?;
        platform::unpack(file, &name, &tmp)?;
        // An archive of one folder (`hello-1.0/…`): its contents.
        let entries: Vec<_> = fs::read_dir(&tmp).map_err(io_err(tmp.display()))?.flatten().collect();
        let top = if entries.len() == 1 && entries[0].path().is_dir() { entries[0].path() } else { tmp.clone() };
        copy_tree(&top, &dest).map_err(io_err(top.display()))?;
        fs::remove_dir_all(&tmp).map_err(io_err(tmp.display()))
    }

    fn build_one(&self, p: &Package, say: &mut dyn FnMut(&str)) -> Result<(), String> {
        let store_name = p.store_name();
        let out = self.path_of(p);
        let marker = self.marker(&store_name);
        let build = self.build.join(p.hash());
        // Whatever a broken build left.
        if out.exists() {
            remove_tree(&out).map_err(io_err(out.display()))?;
        }
        if build.exists() {
            remove_tree(&build).map_err(io_err(build.display()))?;
        }
        fs::write(&marker, b"").map_err(io_err(marker.display()))?;
        let result = self.run_build(p, &build, &out, say);
        if result.is_err() {
            let _ = remove_tree(&out);
        } else {
            let _ = remove_tree(&build);
            let _ = fs::remove_file(&marker);
        }
        result
    }

    fn run_build(&self, p: &Package, build: &Path, out: &Path, say: &mut dyn FnMut(&str)) -> Result<(), String> {
        let src = build.join("src");
        for d in [&src, &build.join("home"), &build.join("tmp")] {
            fs::create_dir_all(d).map_err(io_err(d.display()))?;
        }
        for (n, source) in p.sources.iter().enumerate() {
            let file = match &source.origin {
                Origin::Url { url, sha256 } => self.fetch(url, sha256, say)?,
                Origin::Path { path, hash } => {
                    // It may have changed since the package was read.
                    let now = crate::package::hash_path(path).map_err(io_err(path.display()))?;
                    if &now != hash {
                        return Err(format!("{} changed while building; read the package again", path.display()));
                    }
                    path.clone()
                }
            };
            self.place(source, &file, build, n)?;
        }
        let log_path = self.logs.join(format!("{}.log", p.store_name()));
        let mut log = fs::File::create(&log_path).map_err(io_err(log_path.display()))?;
        let mut path_var: Vec<String> = p.inputs.iter().map(|(_, i)| self.path_of(i).join("bin").display().to_string()).collect();
        path_var.push(std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".into()));
        let jobs = std::thread::available_parallelism().map_or(1, |n| n.get());
        let mut env: Vec<(String, String)> = vec![
            ("PATH".into(), path_var.join(":")),
            ("out".into(), out.display().to_string()),
            ("HOME".into(), build.join("home").display().to_string()),
            ("TMPDIR".into(), build.join("tmp").display().to_string()),
            ("JOBS".into(), jobs.to_string()),
            ("SOURCE_DATE_EPOCH".into(), "1".into()),
            ("LANG".into(), "C".into()),
        ];
        // The machine's toolchains, found where they are, as `PATH` finds
        // its tools: rustup and cargo look under `HOME` (the build's own)
        // otherwise. Not part of the hash, as the host's tools aren't.
        if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
            for (var, dir) in [("RUSTUP_HOME", ".rustup"), ("CARGO_HOME", ".cargo")] {
                let at = std::env::var_os(var).map(PathBuf::from).unwrap_or_else(|| home.join(dir));
                if at.is_dir() {
                    env.push((var.into(), at.display().to_string()));
                }
            }
        }
        for (n, input) in &p.inputs {
            env.push((n.clone(), self.path_of(input).display().to_string()));
        }
        env.extend(p.env.iter().cloned());
        env.push(("src".into(), src.display().to_string()));
        for (i, step) in p.build.iter().enumerate() {
            say(&format!("  [{}/{}] {}", i + 1, p.build.len(), step.summary()));
            let result = match step {
                Step::Shell(text) => {
                    let _ = writeln!(log, "$ {text}");
                    platform::run(&platform::Step { text, dir: &src, env: &env }, &log)
                }
                Step::Kirin { text, code, .. } => {
                    let _ = writeln!(log, "kirin {text}");
                    crate::steps::run(code, &src, &env, &log)
                }
            };
            if let Err(status) = result {
                let text = fs::read_to_string(&log_path).unwrap_or_default();
                let tail: Vec<&str> = text.lines().rev().take(25).collect();
                let tail: Vec<&str> = tail.into_iter().rev().collect();
                return Err(format!("{}: step {} failed: {status}\n  {}\n\n{}\n\n(the whole log: {})", p.store_name(), i + 1, step.summary(), tail.join("\n"), log_path.display()));
            }
        }
        if !out.exists() {
            return Err(format!("{}: the build made nothing at $out", p.store_name()));
        }
        if let Some(app) = &p.app {
            if !out.join(&app.run).is_file() {
                return Err(format!("{}: it's an app that runs {}, but the build made no $out/{}", p.store_name(), app.run, app.run));
            }
            fs::write(out.join(".app"), app.file()).map_err(io_err(".app"))?;
        }
        fs::write(self.drvs.join(format!("{}.drv", p.store_name())), p.derivation()).map_err(io_err("derivation"))?;
        set_read_only(out).map_err(io_err(out.display()))
    }

    /// Everything in the store: `(store name, bytes)`.
    pub fn list(&self) -> Result<Vec<(String, u64)>, String> {
        let dir = &self.store;
        let mut out = Vec::new();
        for e in fs::read_dir(&dir).map_err(io_err(dir.display()))?.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if name.ends_with(".drv") || self.marker(&name).exists() {
                continue;
            }
            out.push((name, tree_size(&e.path())));
        }
        out.sort();
        Ok(out)
    }

    /// Store names `store_name` was built from (its inputs), from its
    /// derivation.
    fn inputs_of(&self, store_name: &str) -> Vec<String> {
        let drv = fs::read_to_string(self.drvs.join(format!("{store_name}.drv"))).unwrap_or_default();
        drv.lines().filter_map(|l| l.strip_prefix("input ")).filter_map(|l| l.split(' ').nth(1)).map(str::to_string).collect()
    }

    fn profile_link(&self, profile: &str) -> PathBuf {
        if self.system && profile == "os" { self.root.join("system/profile") } else { self.profiles.join(profile) }
    }

    /// A profile's generations, oldest first.
    pub fn generations(&self, profile: &str) -> Result<Vec<Generation>, String> {
        let current = fs::read_link(self.profile_link(profile)).ok().and_then(|t| t.file_name().map(|f| f.to_string_lossy().into_owned()));
        let prefix = format!("{profile}-");
        let mut out = Vec::new();
        let dir = &self.profiles;
        for e in fs::read_dir(&dir).map_err(io_err(dir.display()))?.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            let Some(number) = name.strip_prefix(&prefix).and_then(|n| n.parse::<u32>().ok()) else { continue };
            let mut packages = Vec::new();
            for p in fs::read_dir(e.path()).map_err(io_err(e.path().display()))?.flatten() {
                let target = fs::read_link(p.path()).map_err(io_err(p.path().display()))?;
                let store_name = target.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default();
                packages.push(Installed { name: p.file_name().to_string_lossy().into_owned(), store_name });
            }
            packages.sort_by(|a, b| a.name.cmp(&b.name));
            out.push(Generation { number, current: current.as_deref() == Some(name.as_str()), packages });
        }
        out.sort_by_key(|g| g.number);
        Ok(out)
    }

    /// Make a new generation from `packages` and switch to it.
    fn switch(&self, profile: &str, packages: &[Installed]) -> Result<u32, String> {
        let number = self.generations(profile)?.last().map_or(1, |g| g.number + 1);
        let dir = self.profiles.join(format!("{profile}-{number}"));
        fs::create_dir_all(&dir).map_err(io_err(dir.display()))?;
        // Relative, so the tree means the same wherever it's mounted.
        let to_store = if self.system { "../../../store" } else { "../../store" };
        for p in packages {
            platform::symlink(&Path::new(to_store).join(&p.store_name), &dir.join(&p.name)).map_err(io_err(&p.name))?;
        }
        self.point(profile, number)?;
        Ok(number)
    }

    fn point(&self, profile: &str, number: u32) -> Result<(), String> {
        let link = self.profile_link(profile);
        let target = if self.system && profile == "os" { format!("profiles/{profile}-{number}") } else { format!("{profile}-{number}") };
        let tmp = link.with_extension("new");
        let _ = fs::remove_file(&tmp);
        platform::symlink(Path::new(&target), &tmp).map_err(io_err(tmp.display()))?;
        // Over the old link at once where renaming may replace; else (the
        // OS's files) the old one goes first.
        if fs::rename(&tmp, &link).is_err() {
            let _ = fs::remove_file(&link);
            fs::rename(&tmp, &link).map_err(io_err(link.display()))?;
        }
        Ok(())
    }

    /// What `profile` has now.
    pub fn installed(&self, profile: &str) -> Result<Vec<Installed>, String> {
        Ok(self.generations(profile)?.into_iter().find(|g| g.current).map(|g| g.packages).unwrap_or_default())
    }

    /// Build `p` and add it to `profile` (replacing one of the same name),
    /// as a new generation. Returns the generation's number.
    pub fn install(&self, profile: &str, p: &Package, say: &mut dyn FnMut(&str)) -> Result<u32, String> {
        self.realize(p, say)?;
        let mut packages = self.installed(profile)?;
        packages.retain(|i| i.name != p.name);
        packages.push(Installed { name: p.name.clone(), store_name: p.store_name() });
        self.switch(profile, &packages)
    }

    pub fn uninstall(&self, profile: &str, name: &str) -> Result<u32, String> {
        let mut packages = self.installed(profile)?;
        let before = packages.len();
        packages.retain(|i| i.name != name);
        if packages.len() == before {
            return Err(format!("`{name}` isn't installed"));
        }
        self.switch(profile, &packages)
    }

    /// Switch `profile` back to the generation before the current one.
    pub fn rollback(&self, profile: &str) -> Result<u32, String> {
        let gens = self.generations(profile)?;
        let current = gens.iter().position(|g| g.current).ok_or("nothing installed yet")?;
        let previous = current.checked_sub(1).map(|i| gens[i].number).ok_or("this is the first generation")?;
        self.point(profile, previous)?;
        Ok(previous)
    }

    /// Delete store items no generation of any profile needs (with what
    /// they were built from). Returns what was removed.
    pub fn collect_garbage(&self) -> Result<Vec<String>, String> {
        let mut live: Vec<String> = Vec::new();
        let dir = &self.profiles;
        let mut todo: Vec<String> = Vec::new();
        for e in fs::read_dir(&dir).map_err(io_err(dir.display()))?.flatten() {
            if !e.path().is_dir() || e.path().is_symlink() {
                continue;
            }
            for p in fs::read_dir(e.path()).map_err(io_err(e.path().display()))?.flatten() {
                if let Ok(t) = fs::read_link(p.path()) {
                    todo.extend(t.file_name().map(|f| f.to_string_lossy().into_owned()));
                }
            }
        }
        while let Some(n) = todo.pop() {
            if !live.contains(&n) {
                todo.extend(self.inputs_of(&n));
                live.push(n);
            }
        }
        let mut removed = Vec::new();
        for (name, _) in self.list()? {
            if !live.contains(&name) {
                let path = self.store.join(&name);
                remove_tree(&path).map_err(io_err(path.display()))?;
                let _ = fs::remove_file(self.drvs.join(format!("{name}.drv")));
                removed.push(name);
            }
        }
        Ok(removed)
    }
}

pub fn sha256_file(path: &Path) -> io::Result<String> {
    let mut h = Sha256::new();
    let mut f = fs::File::open(path)?;
    io::copy(&mut f, &mut h)?;
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

fn copy_tree(from: &Path, to: &Path) -> io::Result<()> {
    for e in fs::read_dir(from)? {
        let e = e?;
        let target = to.join(e.file_name());
        let t = e.file_type()?;
        if t.is_dir() {
            fs::create_dir_all(&target)?;
            copy_tree(&e.path(), &target)?;
        } else if t.is_symlink() {
            platform::symlink(&fs::read_link(e.path())?, &target)?;
        } else {
            fs::copy(e.path(), &target)?;
            // Sources come out writable, whatever their origin was.
            platform::make_writable(&target)?;
        }
    }
    Ok(())
}

fn tree_size(path: &Path) -> u64 {
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_dir() => fs::read_dir(path).map(|r| r.flatten().map(|e| tree_size(&e.path())).sum()).unwrap_or(0),
        Ok(m) => m.len(),
        Err(_) => 0,
    }
}
