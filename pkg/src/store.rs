//! The store and the builder.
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
//! An output exists exactly when its build finished: while building, a
//! marker sits next to it, and a failed or interrupted build is removed.
//! Steps run with `sh -eu`, in the unpacked sources, with an environment
//! made from scratch: `$out`, one variable per input (its store path), the
//! package's `env`, and a `PATH` of the inputs' `bin` folders before the
//! machine's own (not sandboxed yet: host tools are reachable).

use crate::package::{Origin, Package, Source};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub struct Store {
    pub root: PathBuf,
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
    pub fn open(root: impl Into<PathBuf>) -> Result<Store, String> {
        let root = root.into();
        for d in ["store", "sources", "build", "logs", "profiles"] {
            fs::create_dir_all(root.join(d)).map_err(io_err(root.join(d).display()))?;
        }
        Ok(Store { root })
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
        self.root.join("store").join(p.store_name())
    }

    fn marker(&self, store_name: &str) -> PathBuf {
        self.root.join("build").join(format!("{store_name}.building"))
    }

    /// Whether `p` is built.
    pub fn has(&self, p: &Package) -> bool {
        let name = p.store_name();
        self.root.join("store").join(&name).exists() && !self.marker(&name).exists()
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
        let cached = self.root.join("sources").join(format!("{sha256}-{file}"));
        if cached.exists() {
            return Ok(cached);
        }
        say(&format!("fetching {url}"));
        let partial = cached.with_extension("part");
        let status = Command::new("curl")
            .args(["--fail", "--location", "--silent", "--show-error", "--retry", "2", "--output"])
            .arg(&partial)
            .arg(url)
            .status()
            .map_err(io_err("curl"))?;
        if !status.success() {
            let _ = fs::remove_file(&partial);
            return Err(format!("couldn't fetch {url}"));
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
        let mut cmd = if name.ends_with(".zip") {
            let mut c = Command::new("unzip");
            c.arg("-q").arg(file).arg("-d").arg(&tmp);
            c
        } else {
            let mut c = Command::new("tar");
            c.arg("-xf").arg(file).arg("-C").arg(&tmp);
            c
        };
        let out = cmd.output().map_err(io_err("unpack"))?;
        if !out.status.success() {
            return Err(format!("couldn't unpack {name}: {}", String::from_utf8_lossy(&out.stderr).trim()));
        }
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
        let build = self.root.join("build").join(p.hash());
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
        let log_path = self.root.join("logs").join(format!("{}.log", p.store_name()));
        let mut log = fs::File::create(&log_path).map_err(io_err(log_path.display()))?;
        let mut path_var: Vec<String> = p.inputs.iter().map(|(_, i)| self.path_of(i).join("bin").display().to_string()).collect();
        path_var.push(std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".into()));
        let jobs = std::thread::available_parallelism().map_or(1, |n| n.get());
        for (i, step) in p.build.iter().enumerate() {
            say(&format!("  [{}/{}] {}", i + 1, p.build.len(), step.lines().next().unwrap_or("")));
            let _ = writeln!(log, "$ {step}");
            let log_out = log.try_clone().map_err(io_err("log"))?;
            let log_err = log.try_clone().map_err(io_err("log"))?;
            let mut cmd = Command::new("sh");
            cmd.args(["-euc", step])
                .current_dir(&src)
                .env_clear()
                .env("PATH", path_var.join(":"))
                .env("out", out)
                .env("HOME", build.join("home"))
                .env("TMPDIR", build.join("tmp"))
                .env("JOBS", jobs.to_string())
                .env("SOURCE_DATE_EPOCH", "1")
                .env("LANG", "C")
                .stdin(Stdio::null())
                .stdout(log_out)
                .stderr(log_err);
            for (n, input) in &p.inputs {
                cmd.env(n, self.path_of(input));
            }
            for (n, v) in &p.env {
                cmd.env(n, v);
            }
            let status = cmd.status().map_err(io_err("sh"))?;
            if !status.success() {
                let text = fs::read_to_string(&log_path).unwrap_or_default();
                let tail: Vec<&str> = text.lines().rev().take(25).collect();
                let tail: Vec<&str> = tail.into_iter().rev().collect();
                return Err(format!("{}: step {} failed ({status}):\n  {step}\n\n{}\n\n(the whole log: {})", p.store_name(), i + 1, tail.join("\n"), log_path.display()));
            }
        }
        if !out.exists() {
            return Err(format!("{}: the build made nothing at $out", p.store_name()));
        }
        fs::write(self.root.join("store").join(format!("{}.drv", p.store_name())), p.derivation()).map_err(io_err("derivation"))?;
        set_read_only(out).map_err(io_err(out.display()))
    }

    /// Everything in the store: `(store name, bytes)`.
    pub fn list(&self) -> Result<Vec<(String, u64)>, String> {
        let dir = self.root.join("store");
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
        let drv = fs::read_to_string(self.root.join("store").join(format!("{store_name}.drv"))).unwrap_or_default();
        drv.lines().filter_map(|l| l.strip_prefix("input ")).filter_map(|l| l.split(' ').nth(1)).map(str::to_string).collect()
    }

    fn profile_link(&self, profile: &str) -> PathBuf {
        self.root.join("profiles").join(profile)
    }

    /// A profile's generations, oldest first.
    pub fn generations(&self, profile: &str) -> Result<Vec<Generation>, String> {
        let current = fs::read_link(self.profile_link(profile)).ok().map(|t| t.to_string_lossy().into_owned());
        let prefix = format!("{profile}-");
        let mut out = Vec::new();
        let dir = self.root.join("profiles");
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
        let dir = self.root.join("profiles").join(format!("{profile}-{number}"));
        fs::create_dir_all(&dir).map_err(io_err(dir.display()))?;
        for p in packages {
            std::os::unix::fs::symlink(Path::new("../../store").join(&p.store_name), dir.join(&p.name)).map_err(io_err(&p.name))?;
        }
        self.point(profile, number)?;
        Ok(number)
    }

    fn point(&self, profile: &str, number: u32) -> Result<(), String> {
        let link = self.profile_link(profile);
        let tmp = link.with_extension("new");
        let _ = fs::remove_file(&tmp);
        std::os::unix::fs::symlink(format!("{profile}-{number}"), &tmp).map_err(io_err(tmp.display()))?;
        fs::rename(&tmp, &link).map_err(io_err(link.display()))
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
        let dir = self.root.join("profiles");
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
                let path = self.root.join("store").join(&name);
                remove_tree(&path).map_err(io_err(path.display()))?;
                let _ = fs::remove_file(self.root.join("store").join(format!("{name}.drv")));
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
            std::os::unix::fs::symlink(fs::read_link(e.path())?, &target)?;
        } else {
            fs::copy(e.path(), &target)?;
            // Sources come out writable, whatever their origin was.
            let mode = fs::metadata(&target)?.permissions().mode() | 0o200;
            fs::set_permissions(&target, fs::Permissions::from_mode(mode))?;
        }
    }
    Ok(())
}

fn walk_modes(path: &Path, f: &dyn Fn(u32) -> u32) -> io::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    if meta.file_type().is_symlink() {
        return Ok(());
    }
    if meta.is_dir() {
        // Writable first so the walk can go in; the dir itself last.
        fs::set_permissions(path, fs::Permissions::from_mode(meta.permissions().mode() | 0o700))?;
        for e in fs::read_dir(path)? {
            walk_modes(&e?.path(), f)?;
        }
    }
    fs::set_permissions(path, fs::Permissions::from_mode(f(meta.permissions().mode() | if meta.is_dir() { 0o700 } else { 0 })))
}

fn set_read_only(path: &Path) -> io::Result<()> {
    walk_modes(path, &|m| m & !0o222)
}

fn remove_tree(path: &Path) -> io::Result<()> {
    if fs::symlink_metadata(path).is_err() {
        return Ok(());
    }
    walk_modes(path, &|m| m | 0o200)?;
    if path.is_dir() { fs::remove_dir_all(path) } else { fs::remove_file(path) }
}

fn tree_size(path: &Path) -> u64 {
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_dir() => fs::read_dir(path).map(|r| r.flatten().map(|e| tree_size(&e.path())).sum()).unwrap_or(0),
        Ok(m) => m.len(),
        Err(_) => 0,
    }
}
