//! What building needs from the machine it runs on: fetching, unpacking,
//! running a step, links and permissions.
//!
//! - On the development machine (Unix): `curl`, `tar`/`unzip`, `sh -eu`,
//!   and Unix modes (outputs are made read-only).
//! - On Tesseract: the `fetch` service (through `rt`), tar and gzip in
//!   Rust, and shell steps with `bash -eu` (brush), or without it a small
//!   runner:
//!   commands joined by `&&` or new lines, words with `'…'` and `"…"`,
//!   `$name` and `${name}` from the build's variables, and the built-ins
//!   `cd`, `mkdir [-p]`, `cp [-r]` and `echo`; any other word is a program,
//!   run with `Command`. The store itself is read-only to everyone but the
//!   builder (the files service), so there are no modes to set.

use std::path::Path;

/// A build step's environment and where it runs.
pub struct Step<'a> {
    pub text: &'a str,
    pub dir: &'a Path,
    pub env: &'a [(String, String)],
}

#[cfg(unix)]
mod imp {
    use super::Step;
    use std::fs;
    use std::io;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;
    use std::process::{Command, Stdio};

    pub fn fetch(url: &str, to: &Path) -> Result<(), String> {
        let status = Command::new("curl")
            .args(["--fail", "--location", "--silent", "--show-error", "--retry", "2", "--output"])
            .arg(to)
            .arg(url)
            .status()
            .map_err(|e| format!("curl: {e}"))?;
        if status.success() { Ok(()) } else { Err(format!("couldn't fetch {url}")) }
    }

    pub fn unpack(file: &Path, name: &str, to: &Path) -> Result<(), String> {
        let mut cmd = if name.ends_with(".zip") {
            let mut c = Command::new("unzip");
            c.arg("-q").arg(file).arg("-d").arg(to);
            c
        } else {
            let mut c = Command::new("tar");
            c.arg("-xf").arg(file).arg("-C").arg(to);
            c
        };
        let out = cmd.output().map_err(|e| format!("unpack: {e}"))?;
        if out.status.success() { Ok(()) } else { Err(format!("couldn't unpack {name}: {}", String::from_utf8_lossy(&out.stderr).trim())) }
    }

    /// Run a step with `sh -eu`; its output goes to `log`.
    pub fn run(step: &Step, log: &fs::File) -> Result<(), String> {
        let mut cmd = Command::new("sh");
        cmd.args(["-euc", step.text])
            .current_dir(step.dir)
            .env_clear()
            .stdin(Stdio::null())
            .stdout(log.try_clone().map_err(|e| format!("log: {e}"))?)
            .stderr(log.try_clone().map_err(|e| format!("log: {e}"))?);
        for (n, v) in step.env {
            cmd.env(n, v);
        }
        let status = cmd.status().map_err(|e| format!("sh: {e}"))?;
        if status.success() { Ok(()) } else { Err(format!("{status}")) }
    }

    pub fn symlink(target: &Path, link: &Path) -> io::Result<()> {
        std::os::unix::fs::symlink(target, link)
    }

    pub fn is_executable(meta: &fs::Metadata) -> bool {
        meta.permissions().mode() & 0o111 != 0
    }

    pub fn make_writable(path: &Path) -> io::Result<()> {
        let mode = fs::metadata(path)?.permissions().mode() | 0o200;
        fs::set_permissions(path, fs::Permissions::from_mode(mode))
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

    pub fn set_read_only(path: &Path) -> io::Result<()> {
        walk_modes(path, &|m| m & !0o222)
    }

    pub fn remove_tree(path: &Path) -> io::Result<()> {
        if fs::symlink_metadata(path).is_err() {
            return Ok(());
        }
        walk_modes(path, &|m| m | 0o200)?;
        if path.is_dir() { fs::remove_dir_all(path) } else { fs::remove_file(path) }
    }
}

#[cfg(target_os = "tesseract")]
mod imp {
    use super::Step;
    use rt::abi::signals::{PEER_CLOSED, READABLE};
    use rt::ipc::Port;
    use rt::protocol::interfaces::fetch::ClientClient;
    use rt::protocol::{ChannelTransport, channel};
    use std::fs;
    use std::io::{self, Read, Write};
    use std::path::{Component, Path, PathBuf};
    use std::process::{Command, Stdio};

    /// GET `url` through the `fetch` service into `to`.
    pub fn fetch(url: &str, to: &Path) -> Result<(), String> {
        let ch = rt::namespace::open("fetch").map_err(|e| format!("no fetch service: {e:?}"))?;
        let transport = ChannelTransport::new(ch).map_err(|e| format!("fetch: {e:?}"))?.with_timeout(120_000);
        let mut client = ClientClient::new(transport);
        let (response, body) = client.get(&url.into()).map_err(|e| format!("fetch: {e:?}"))?.map_err(|e| format!("couldn't fetch {url}: {e:?}"))?;
        if !(200..300).contains(&response.status) {
            return Err(format!("couldn't fetch {url}: {} {}", response.status, response.reason));
        }
        let body = channel(body);
        let mut file = fs::File::create(to).map_err(|e| format!("{}: {e}", to.display()))?;
        let port = Port::create().map_err(|e| format!("fetch: {e:?}"))?;
        let mut buf = vec![0u8; 64 * 1024];
        let mut got = 0u64;
        loop {
            match body.recv(&mut buf, &mut []) {
                Ok(r) => {
                    file.write_all(&buf[..r.bytes]).map_err(|e| format!("{}: {e}", to.display()))?;
                    got += r.bytes as u64;
                }
                Err((rt::Status::PeerClosed, _)) => break,
                Err((rt::Status::ShouldWait, _)) => {
                    let _ = port.bind(&body.0, READABLE | PEER_CLOSED, 0);
                    port.wait(60_000).map_err(|_| format!("{url}: the server stopped sending"))?;
                }
                Err((s, _)) => return Err(format!("{url}: {s:?}")),
            }
        }
        if response.size.is_some_and(|size| size != got) {
            return Err(format!("{url}: the connection broke ({got} of {} bytes)", response.size.unwrap_or(0)));
        }
        Ok(())
    }

    /// Where an archive's entry goes: inside `to`, never above it.
    fn inside(to: &Path, entry: &Path) -> Result<PathBuf, String> {
        let mut out = to.to_path_buf();
        for c in entry.components() {
            match c {
                Component::Normal(n) => out.push(n),
                Component::CurDir => {}
                _ => return Err(format!("an archive entry leaves its folder: {}", entry.display())),
            }
        }
        Ok(out)
    }

    /// A tar entry's header field: text up to its first NUL.
    fn text(field: &[u8]) -> String {
        let end = field.iter().position(|&b| b == 0).unwrap_or(field.len());
        String::from_utf8_lossy(&field[..end]).into_owned()
    }

    /// A tar number: octal text (or base-256, with the top bit set).
    fn number(field: &[u8]) -> Result<u64, String> {
        if field.first().is_some_and(|b| b & 0x80 != 0) {
            return Ok(field[1..].iter().fold(0u64, |n, &b| n << 8 | b as u64));
        }
        let t = text(field);
        let t = t.trim_matches(|c: char| c == ' ' || c == '\0');
        if t.is_empty() {
            return Ok(0);
        }
        u64::from_str_radix(t, 8).map_err(|_| format!("a bad number in a tar header: {t:?}"))
    }

    /// `.tar`, `.tar.gz`, `.tgz`: ustar, with GNU long names and pax paths.
    pub fn unpack(file: &Path, name: &str, to: &Path) -> Result<(), String> {
        let f = fs::File::open(file).map_err(|e| format!("{}: {e}", file.display()))?;
        let mut r: Box<dyn Read> = if name.ends_with(".tar.gz") || name.ends_with(".tgz") {
            Box::new(flate2::read::GzDecoder::new(io::BufReader::new(f)))
        } else if name.ends_with(".tar") {
            Box::new(io::BufReader::new(f))
        } else {
            return Err(format!("{name}: only .tar, .tar.gz and .tgz unpack on the OS so far"));
        };
        let bad = |e: io::Error| format!("{name}: {e}");
        // A long name or link target for the next entry (GNU `L`/`K`, pax).
        let (mut long_name, mut long_link): (Option<String>, Option<String>) = (None, None);
        let mut header = [0u8; 512];
        loop {
            r.read_exact(&mut header).map_err(bad)?;
            if header.iter().all(|&b| b == 0) {
                return Ok(()); // the end (two zero blocks; one is enough)
            }
            let size = number(&header[124..136])?;
            let kind = header[156];
            let mut data = Vec::new();
            let read_data = |r: &mut Box<dyn Read>, data: &mut Vec<u8>, keep: bool| -> io::Result<()> {
                let padded = size.div_ceil(512) * 512;
                if keep {
                    data.resize(size as usize, 0);
                    r.read_exact(data)?;
                    io::copy(&mut r.take(padded - size), &mut io::sink())?;
                } else {
                    io::copy(&mut r.take(padded), &mut io::sink())?;
                }
                Ok(())
            };
            let mut path = text(&header[0..100]);
            if &header[257..262] == b"ustar" {
                let prefix = text(&header[345..500]);
                if !prefix.is_empty() {
                    path = format!("{prefix}/{path}");
                }
            }
            let mut link = text(&header[157..257]);
            match kind {
                b'L' | b'K' => {
                    read_data(&mut r, &mut data, true).map_err(bad)?;
                    let t = text(&data);
                    if kind == b'L' { long_name = Some(t) } else { long_link = Some(t) }
                    continue;
                }
                b'x' => {
                    // pax: `<len> <key>=<value>\n` records.
                    read_data(&mut r, &mut data, true).map_err(bad)?;
                    for rec in String::from_utf8_lossy(&data).split('\n') {
                        if let Some((_, kv)) = rec.split_once(' ')
                            && let Some((k, v)) = kv.split_once('=')
                        {
                            match k {
                                "path" => long_name = Some(v.into()),
                                "linkpath" => long_link = Some(v.into()),
                                _ => {}
                            }
                        }
                    }
                    continue;
                }
                b'g' => {
                    read_data(&mut r, &mut data, false).map_err(bad)?;
                    continue;
                }
                _ => {}
            }
            if let Some(n) = long_name.take() {
                path = n;
            }
            if let Some(l) = long_link.take() {
                link = l;
            }
            let at = inside(to, Path::new(&path))?;
            let parent = |p: &Path| p.parent().map_or(Ok(()), fs::create_dir_all);
            match kind {
                b'5' => fs::create_dir_all(&at).map_err(bad)?,
                b'0' | 0 | b'7' => {
                    parent(&at).map_err(bad)?;
                    let mut out = fs::File::create(&at).map_err(bad)?;
                    io::copy(&mut (&mut r).take(size), &mut out).map_err(bad)?;
                    let pad = size.div_ceil(512) * 512 - size;
                    io::copy(&mut (&mut r).take(pad), &mut io::sink()).map_err(bad)?;
                    continue;
                }
                b'2' => {
                    parent(&at).map_err(bad)?;
                    #[allow(deprecated)]
                    fs::soft_link(&link, &at).map_err(bad)?;
                }
                // Hard links, devices, FIFOs: left out.
                _ => {}
            }
            read_data(&mut r, &mut data, false).map_err(bad)?;
        }
    }

    /// Words of one command: quotes, `$name`, `${name}`.
    fn words(text: &str, env: &[(String, String)]) -> Result<Vec<String>, String> {
        let var = |name: &str| env.iter().find(|(n, _)| n == name).map(|(_, v)| v.clone()).ok_or_else(|| format!("`${name}` isn't set"));
        let mut out = Vec::new();
        let mut word: Option<String> = None;
        let mut chars = text.chars().peekable();
        let mut quote: Option<char> = None;
        while let Some(c) = chars.next() {
            match (quote, c) {
                (None, ' ' | '\t') => {
                    if let Some(w) = word.take() {
                        out.push(w);
                    }
                }
                (None, '\'' | '"') => {
                    quote = Some(c);
                    word.get_or_insert_with(String::new);
                }
                (Some(q), _) if c == q => quote = None,
                (None | Some('"'), '\\') => {
                    if let Some(n) = chars.next() {
                        word.get_or_insert_with(String::new).push(n);
                    }
                }
                (None | Some('"'), '$') => {
                    let name: String = if chars.peek() == Some(&'{') {
                        chars.next();
                        let n: String = chars.by_ref().take_while(|&c| c != '}').collect();
                        n
                    } else {
                        let mut n = String::new();
                        while let Some(&c) = chars.peek().filter(|c| c.is_ascii_alphanumeric() || **c == '_' || **c == '-') {
                            n.push(c);
                            chars.next();
                        }
                        n
                    };
                    word.get_or_insert_with(String::new).push_str(&var(&name)?);
                }
                _ => word.get_or_insert_with(String::new).push(c),
            }
        }
        if quote.is_some() {
            return Err(format!("an unclosed quote in: {text}"));
        }
        out.extend(word);
        Ok(out)
    }

    fn copy(from: &Path, to: &Path, recursive: bool) -> io::Result<()> {
        let meta = fs::symlink_metadata(from)?;
        // Inside a recursive copy a link stays a link, as `cp -R` does.
        if recursive && meta.file_type().is_symlink() {
            #[allow(deprecated)]
            return fs::soft_link(fs::read_link(from)?, to);
        }
        if fs::metadata(from)?.is_dir() {
            if !recursive {
                return Err(io::Error::new(io::ErrorKind::IsADirectory, format!("{} is a directory (cp -r)", from.display())));
            }
            fs::create_dir_all(to)?;
            for e in fs::read_dir(from)? {
                let e = e?;
                copy(&e.path(), &to.join(e.file_name()), true)?;
            }
            return Ok(());
        }
        fs::copy(from, to).map(drop)
    }

    /// Run a shell step: with `bash -eu` (brush, on the OS) when there's
    /// one, else in the small runner below.
    pub fn run(step: &Step, log: &fs::File) -> Result<(), String> {
        let mut cmd = Command::new("bash");
        cmd.args(["-euc", step.text]).current_dir(step.dir).env_clear().stdin(Stdio::null());
        for (n, v) in step.env {
            cmd.env(n, v);
        }
        match cmd.output() {
            Ok(out) => {
                let mut log = log;
                let _ = log.write_all(&out.stdout);
                let _ = log.write_all(&out.stderr);
                if out.status.success() { Ok(()) } else { Err(format!("{}", out.status)) }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => run_simply(step, log),
            Err(e) => Err(format!("bash: {e}")),
        }
    }

    /// Run a step's commands in turn, without a shell; the first failure
    /// ends it.
    fn run_simply(step: &Step, log: &fs::File) -> Result<(), String> {
        let mut log = log;
        let mut dir = step.dir.to_path_buf();
        let commands = step.text.lines().flat_map(|l| l.split("&&")).map(str::trim).filter(|c| !c.is_empty() && !c.starts_with('#'));
        for command in commands {
            let words = words(command, step.env)?;
            let Some((program, args)) = words.split_first() else { continue };
            let path = |p: &str| dir.join(p);
            let result: Result<(), String> = match program.as_str() {
                "cd" => {
                    dir = path(args.first().map_or("/", String::as_str));
                    Ok(())
                }
                "echo" => writeln!(log, "{}", args.join(" ")).map_err(|e| e.to_string()),
                "true" => Ok(()),
                "mkdir" => args.iter().filter(|a| *a != "-p").try_for_each(|a| fs::create_dir_all(path(a)).map_err(|e| format!("mkdir {a}: {e}"))),
                "cp" => {
                    let recursive = args.iter().any(|a| a == "-r" || a == "-R");
                    let names: Vec<&String> = args.iter().filter(|a| !a.starts_with('-')).collect();
                    let Some((dest, sources)) = names.split_last() else { return Err(format!("cp needs a source and a destination: {command}")) };
                    let dest = path(dest);
                    sources.iter().try_for_each(|s| {
                        let from = path(s);
                        let to = if dest.is_dir() { dest.join(from.file_name().unwrap_or_default()) } else { dest.clone() };
                        copy(&from, &to, recursive).map_err(|e| format!("cp {s}: {e}"))
                    })
                }
                _ => {
                    // A program by name (its last path part, as the OS
                    // knows programs).
                    let mut cmd = Command::new(program);
                    cmd.args(args).current_dir(&dir).env_clear().stdin(Stdio::null());
                    for (n, v) in step.env {
                        cmd.env(n, v);
                    }
                    match cmd.output() {
                        Ok(out) => {
                            let _ = log.write_all(&out.stdout);
                            let _ = log.write_all(&out.stderr);
                            if out.status.success() { Ok(()) } else { Err(format!("`{command}`: {}", out.status)) }
                        }
                        Err(e) => Err(format!("`{program}`: {e}")),
                    }
                }
            };
            if let Err(e) = result {
                let _ = writeln!(log, "{e}");
                return Err(e);
            }
        }
        Ok(())
    }

    pub fn symlink(target: &Path, link: &Path) -> io::Result<()> {
        #[allow(deprecated)]
        fs::soft_link(target, link)
    }

    pub fn is_executable(_meta: &fs::Metadata) -> bool {
        false
    }

    pub fn make_writable(_path: &Path) -> io::Result<()> {
        Ok(())
    }

    pub fn set_read_only(_path: &Path) -> io::Result<()> {
        Ok(())
    }

    pub fn remove_tree(path: &Path) -> io::Result<()> {
        match fs::symlink_metadata(path) {
            Err(_) => Ok(()),
            Ok(m) if m.is_dir() => fs::remove_dir_all(path),
            Ok(_) => fs::remove_file(path),
        }
    }
}

pub use imp::{fetch, is_executable, make_writable, remove_tree, run, set_read_only, symlink, unpack};
