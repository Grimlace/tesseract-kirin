//! Handing a script to the builder service (on the OS): the script's
//! folder goes to the builder's staging area, the way a flake is copied,
//! and the builder runs it with the `pkg:` commands on the system's store.

use rt::protocol::ChannelTransport;
use rt::protocol::interfaces::builder::BuilderClient;
use std::fs;
use std::path::Path;

/// Bytes per `put`.
const PIECE: usize = 48 * 1024;
/// The most a package's folder may hold.
const MAX_FOLDER: u64 = 256 << 20;

type Client = BuilderClient<ChannelTransport>;

fn call<T>(what: &str, r: Result<Result<T, String>, impl std::fmt::Debug>) -> Result<T, String> {
    r.map_err(|e| format!("the builder: {what}: {e:?}"))?
}

/// Put `dir` (relative `rel` in the staging area) and what's under it.
fn upload(client: &mut Client, dir: &Path, rel: &str, total: &mut u64) -> Result<(), String> {
    for e in fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))? {
        let e = e.map_err(|e| e.to_string())?;
        let name = e.file_name().to_string_lossy().into_owned();
        let path = e.path();
        let at = if rel.is_empty() { name.clone() } else { format!("{rel}/{name}") };
        let kind = e.file_type().map_err(|e| e.to_string())?;
        if kind.is_symlink() {
            let target = fs::read_link(&path).map_err(|e| e.to_string())?;
            call("link", client.link(&at, &target.to_string_lossy().into_owned()))?;
        } else if kind.is_dir() {
            upload(client, &path, &at, total)?;
        } else {
            let bytes = fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
            *total += bytes.len() as u64;
            if *total > MAX_FOLDER {
                return Err(format!("the package's folder is over {} MiB: too much to hand to the builder", MAX_FOLDER >> 20));
            }
            if bytes.is_empty() {
                call("put", client.put(&at, 0, &Vec::new()))?;
            }
            for (i, piece) in bytes.chunks(PIECE).enumerate() {
                call("put", client.put(&at, (i * PIECE) as u64, &piece.to_vec()))?;
            }
        }
    }
    Ok(())
}

/// Whether this program may change `/store` itself (the builder may;
/// everyone else is refused by the files service).
fn can_change_store() -> bool {
    let probe = format!("/store/.kirin-probe-{}", std::process::id());
    let ok = fs::write(&probe, b"").is_ok();
    if ok {
        let _ = fs::remove_file(&probe);
    }
    ok
}

/// If `script` needs the system's store and this program can't change it
/// but there's a builder: run it there. Its exit code, else `None`.
pub fn delegate(script: &Path, src: &str) -> Option<i32> {
    if !src.contains("pkg:") || std::env::var_os("KIRIN_STORE").is_some() || can_change_store() {
        return None;
    }
    let channel = rt::namespace::open("builder").ok()?;
    let mut client = BuilderClient::new(ChannelTransport::new(channel).ok()?.with_timeout(30 * 60 * 1000));
    let folder = script.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let name = script.file_name()?.to_string_lossy().into_owned();
    let result = (|| {
        call("begin", client.begin())?;
        upload(&mut client, folder, "", &mut 0)?;
        call("run", client.run(&name))
    })();
    Some(match result {
        Ok(outcome) => {
            for line in &outcome.said {
                eprintln!("{line}");
            }
            println!("{}", outcome.value);
            0
        }
        Err(e) => {
            eprintln!("{e}");
            1
        }
    })
}
