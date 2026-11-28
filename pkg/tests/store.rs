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

#[test]
fn kirin_steps_build_without_a_shell() {
    let dir = scratch("kirin-steps");
    let store = Store::open(dir.join("root")).unwrap();
    fs::create_dir_all(dir.join("src/sub")).unwrap();
    fs::write(dir.join("src/a.txt"), "a").unwrap();
    fs::write(dir.join("src/sub/b.txt"), "b").unwrap();
    fs::write(dir.join("src/skip.md"), "no").unwrap();
    let src = |greeting: &str| {
        format!(
            r#"word :: "{greeting}"
{{
    name: "kirin-built",
    version: "1",
    sources: [{{ path: "./src" }}],
    build: {{
        mkdir $out/share
        files :: glob "**/*.txt"
        copy $files $out/share
        said :: echo $word from a program
        write $out/said "{{$said}}, built in {{$src}}"
        > sub
        copy b.txt $out/from-sub.txt
    }},
}}"#
        )
    };
    let p = package(&src("hello"), &dir);
    // The block's text and what it uses from outside are in the derivation.
    assert!(p.derivation().contains("\nstep-kirin "), "{}", p.derivation());
    assert!(p.derivation().contains("\n  uses word 5:hello\n"), "{}", p.derivation());
    let out = store.realize(&p, &mut quiet()).unwrap_or_else(|e| panic!("{e}")).path;
    let mut shared: Vec<String> = fs::read_dir(out.join("share")).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
    shared.sort();
    assert_eq!(shared, ["a.txt", "b.txt"]);
    let said = fs::read_to_string(out.join("said")).unwrap();
    assert!(said.starts_with("hello from a program, built in ") && said.ends_with("/src"), "{said}");
    assert_eq!(fs::read_to_string(out.join("from-sub.txt")).unwrap(), "b");
    // What the block uses changes the output's name.
    assert_ne!(package(&src("bye"), &dir).store_name(), p.store_name());

    // A failing program fails the build, and says so.
    let bad = package(r#"{ name: "fails", sources: [], build: { mkdir $out; run false } }"#, &dir);
    let e = store.realize(&bad, &mut quiet()).unwrap_err();
    assert!(e.contains("`false ` failed"), "{e}");
}

#[test]
fn globs_exclude_and_commands_run_in_parallel() {
    let dir = scratch("kirin-parallel");
    let store = Store::open(dir.join("root")).unwrap();
    fs::create_dir_all(dir.join("src/lib")).unwrap();
    for f in ["a.c", "b.c", "lib/c.c", "lib/skip_me.c", "notes.txt"] {
        fs::write(dir.join("src").join(f), f).unwrap();
    }
    // A function making the package, as `kirin:build` does: its step is
    // made inside the call and still knows its text.
    let p = package(
        r#"make :: fn(compile: list<string>, exclude: list<string>) {
    {
        name: "parallel",
        sources: [{ path: "./src" }],
        build: [{
            files :: glob $compile ($exclude | each { |p| "!{$p}" })
            parallel ($files | each { |f| ["cp", $f, "{$f}.o"] })
            mkdir $out
            write $out/objects "{glob "**/*.o" | join " "}"
            write $out/absolute "{glob "{$src}/lib/*.o" | join " "}"
        }],
    }
}
$make(compile: ["*.c", "lib/*.c"], exclude: ["lib/skip_*"])"#,
        &dir,
    );
    assert!(p.derivation().contains("glob $compile"), "{}", p.derivation());
    let out = store.realize(&p, &mut quiet()).unwrap_or_else(|e| panic!("{e}")).path;
    assert_eq!(fs::read_to_string(out.join("objects")).unwrap(), "a.c.o b.c.o lib/c.c.o");
    let absolute = fs::read_to_string(out.join("absolute")).unwrap();
    assert!(absolute.starts_with('/') && absolute.ends_with("/src/lib/c.c.o"), "{absolute}");

    // One failing command fails the step.
    let bad = package(r#"{ name: "fails-in-parallel", sources: [], build: { parallel [["true"], ["false"], ["true"]] } }"#, &dir);
    assert!(store.realize(&bad, &mut quiet()).unwrap_err().contains("`false ` failed"));
}

#[test]
fn the_system_store_installs_into_generations() {
    let dir = scratch("system");
    let root = dir.join("root");
    // A profile from before generations: a directory of files.
    fs::create_dir_all(root.join("store/0123456789abcdfghijklmnpqrsvwxyz-old-1")).unwrap();
    fs::create_dir_all(root.join("system/profile")).unwrap();
    fs::write(root.join("system/profile/old"), "/store/0123456789abcdfghijklmnpqrsvwxyz-old-1").unwrap();
    let store = Store::system(&root).unwrap();
    // It became generation 1, and `/system/profile` is a link to it.
    assert_eq!(fs::read_link(root.join("system/profile")).unwrap(), Path::new("profiles/os-1"));
    assert!(root.join("system/profile/old").is_dir(), "the old package is reached through the links");

    let p = package(r#"{ name: "tool", version: "1", sources: [], build: { mkdir $out; write $out/said "made on the system store" } }"#, &dir);
    store.install("os", &p, &mut quiet()).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(fs::read_to_string(root.join("store").join(p.store_name()).join("said")).unwrap(), "made on the system store");
    assert_eq!(fs::read_to_string(root.join("system/profile/tool/said")).unwrap(), "made on the system store");
    assert!(root.join("system/kirin/drv").join(format!("{}.drv", p.store_name())).exists(), "derivations go apart from the outputs");
    assert!(!root.join("store").join(format!("{}.drv", p.store_name())).exists());
    let gens = store.generations("os").unwrap();
    assert_eq!(gens.len(), 2);
    assert!(gens[1].current && gens[1].packages.len() == 2);
    // Back to before: the tool isn't installed, but stays in the store.
    assert_eq!(store.rollback("os").unwrap(), 1);
    assert!(!root.join("system/profile/tool").exists());
    assert!(root.join("store").join(p.store_name()).exists());
}
