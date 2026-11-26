//! The builder end to end, on a temporary store: packages written in
//! Kirin, sources from a local "server" (file:// URLs) and folders.

use kirin::{Host, Interpreter, Navigation, Value};
use kirin_pkg::{Package, Store};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

struct NoHost;

impl Host for NoHost {
    fn command(&mut self, _: &str, _: Value, _: Vec<Value>, _: &[String]) -> Option<Result<Value, String>> {
        None
    }
    fn navigate(&mut self, _: Navigation) -> Result<(), String> {
        Err("no".into())
    }
}

/// A fresh directory for one test.
fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("kirin-pkg-test-{}-{name}", std::process::id()));
    if dir.exists() {
        let _ = Command::new("chmod").args(["-R", "u+w"]).arg(&dir).status();
        fs::remove_dir_all(&dir).unwrap();
    }
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// A tarball of one folder, as releases are; its sha256.
fn tarball(dir: &Path, name: &str, files: &[(&str, &str)]) -> (PathBuf, String) {
    let top = dir.join("tar-src").join(name);
    fs::create_dir_all(&top).unwrap();
    for (f, text) in files {
        fs::write(top.join(f), text).unwrap();
    }
    let file = dir.join(format!("{name}.tar.gz"));
    assert!(Command::new("tar").arg("-czf").arg(&file).arg("-C").arg(dir.join("tar-src")).arg(name).status().unwrap().success());
    let sha = kirin_pkg::store::sha256_file(&file).unwrap();
    (file, sha)
}

/// Evaluate Kirin source; the value of `name`.
fn package(src: &str, base: &Path) -> Package {
    let mut k = Interpreter::new(NoHost);
    let v = k.run(src).unwrap_or_else(|e| panic!("{}", e.render(src)));
    Package::from_value(&v, base).unwrap_or_else(|e| panic!("{e}"))
}

fn quiet() -> impl FnMut(&str) {
    |_: &str| {}
}

#[test]
fn builds_once_and_links_inputs() {
    let dir = scratch("build");
    let (tar, sha) = tarball(&dir, "greet-1.0", &[("greet.txt", "hello")]);
    fs::create_dir_all(dir.join("patches")).unwrap();
    fs::write(dir.join("patches/suffix"), ", world").unwrap();
    let src = format!(
        r#"
        tool :: {{
            name: "greet", version: "1.0",
            sources: [{{ url: "file://{tar}", sha256: "{sha}" }}, {{ path: "patches", dest: "extra" }}],
            build: [
                "mkdir -p $out/bin",
                "printf '#!/bin/sh\necho %s%s\n' \"$(cat greet.txt)\" \"$(cat extra/suffix)\" > $out/bin/greet",
                "chmod +x $out/bin/greet",
            ],
        }}
        app :: {{
            name: "app",
            description: "uses the tool",
            inputs: {{ tool: $tool }},
            env: {{ WHO: "kirin" }},
            build: ["mkdir $out", "greet > $out/said", "echo $WHO >> $out/said", "test -x $tool/bin/greet"],
        }}
        $app
        "#,
        tar = tar.display()
    );
    let app = package(&src, &dir);
    let store = Store::open(dir.join("store")).unwrap();
    let built = store.realize(&app, &mut quiet()).unwrap();
    assert_eq!(built.built.len(), 2, "the tool, then the app");
    assert_eq!(fs::read_to_string(built.path.join("said")).unwrap(), "hello, world\nkirin\n");
    assert!(fs::metadata(built.path.join("said")).unwrap().permissions().readonly(), "outputs are read-only");
    assert!(built.path.file_name().unwrap().to_string_lossy().ends_with("-app"));

    // The same package again: nothing to do.
    let again = store.realize(&package(&src, &dir), &mut quiet()).unwrap();
    assert!(again.built.is_empty());
    assert_eq!(again.path, built.path);

    // A changed local source changes the tool, and so the app.
    fs::write(dir.join("patches/suffix"), ", there").unwrap();
    let changed = package(&src, &dir);
    assert_ne!(changed.store_name(), app.store_name());
    let rebuilt = store.realize(&changed, &mut quiet()).unwrap();
    assert_eq!(rebuilt.built.len(), 2);
    assert_eq!(fs::read_to_string(rebuilt.path.join("said")).unwrap(), "hello, there\nkirin\n");
    assert_eq!(store.list().unwrap().len(), 4, "both versions of both stay until collected");
}

#[test]
fn a_wrong_hash_or_a_failed_step_leaves_nothing() {
    let dir = scratch("fail");
    let (tar, sha) = tarball(&dir, "x-1", &[("a", "1")]);
    let store = Store::open(dir.join("store")).unwrap();
    let wrong = "0".repeat(64);
    let p = package(&format!(r#"{{ name: "x", sources: [{{ url: "file://{}", sha256: "{wrong}" }}], build: ["mkdir $out"] }}"#, tar.display()), &dir);
    let e = store.realize(&p, &mut quiet()).unwrap_err();
    assert!(e.contains("isn't what the package says") && e.contains(&sha), "{e}");
    assert!(store.list().unwrap().is_empty());
    assert_eq!(fs::read_dir(dir.join("store/sources")).unwrap().count(), 0, "a bad download isn't kept");

    let p = package(&format!(r#"{{ name: "x", sources: [{{ url: "file://{}", sha256: "{sha}" }}], build: ["mkdir $out", "echo about to fail", "false"] }}"#, tar.display()), &dir);
    let e = store.realize(&p, &mut quiet()).unwrap_err();
    assert!(e.contains("step 3 failed") && e.contains("about to fail"), "{e}");
    assert!(!store.has(&p) && !store.path_of(&p).exists(), "a failed build leaves no output");

    let p = package(r#"{ name: "y", build: ["echo forgot out"] }"#, &dir);
    let e = store.realize(&p, &mut quiet()).unwrap_err();
    assert!(e.contains("made nothing at $out"), "{e}");
}

#[test]
fn profiles_have_generations_and_garbage_is_collected() {
    let dir = scratch("profiles");
    let store = Store::open(dir.join("store")).unwrap();
    let v = |n: u32| package(&format!(r#"{{ name: "thing", version: "{n}", inputs: {{ dep: {{ name: "dep", build: ["mkdir $out"] }} }}, build: ["mkdir $out"] }}"#), &dir);
    assert_eq!(store.install("default", &v(1), &mut quiet()).unwrap(), 1);
    assert_eq!(store.install("default", &v(2), &mut quiet()).unwrap(), 2);
    let now = store.installed("default").unwrap();
    assert_eq!(now.len(), 1, "a newer version replaces the older");
    assert!(now[0].store_name.ends_with("-thing-2"));
    assert_eq!(store.rollback("default").unwrap(), 1);
    assert!(store.installed("default").unwrap()[0].store_name.ends_with("-thing-1"));

    // Built but never installed: garbage. Both versions are in some
    // generation, and so is their input: kept.
    let loose = package(r#"{ name: "loose", build: ["mkdir $out"] }"#, &dir);
    store.realize(&loose, &mut quiet()).unwrap();
    let removed = store.collect_garbage().unwrap();
    assert_eq!(removed.len(), 1, "{removed:?}");
    assert!(removed[0].ends_with("-loose"));
    assert_eq!(store.list().unwrap().len(), 3);
    assert!(store.uninstall("default", "nope").is_err());
}
