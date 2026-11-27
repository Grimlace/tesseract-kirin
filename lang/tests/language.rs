//! The language as designed in §11 and decisions D12: declarations,
//! `$variables`, bare words, paths, cases, units, interpolation, pipelines,
//! row scopes, short forms, navigation, imports, and errors that point at
//! the problem.

use kirin::eval::Arg;
use kirin::{Error, Host, Interpreter, Navigation, Value, parse, show};

/// A fake system: `list` returns three files; `echo` returns its
/// arguments; navigation is recorded.
#[derive(Default)]
struct Fake {
    moves: Vec<String>,
}

fn file(name: &str, kind: &str, size: u64) -> Value {
    Value::Record(vec![
        ("name".into(), Value::Str(name.into())),
        ("kind".into(), Value::Case(kind.into())),
        ("size".into(), Value::Size(size)),
    ])
}

impl Host for Fake {
    fn command(&mut self, name: &str, input: Value, args: Vec<Value>, flags: &[String]) -> Option<Result<Value, String>> {
        Some(match name {
            "list" => Ok(Value::List(vec![file("notes.md", "file", 2_000), file("photos", "dir", 0), file("video.mp4", "file", 3_000_000)])),
            "echo" => Ok(Value::List(args)),
            "flags" => Ok(Value::List(flags.iter().map(|f| Value::Str(f.clone())).collect())),
            "input" => Ok(input),
            // Declares one path and an optional count.
            "open" => Ok(Value::List(args)),
            _ => return None,
        })
    }

    fn is_command(&self, name: &str) -> bool {
        matches!(name, "list" | "echo" | "flags" | "input" | "open")
    }

    fn signature(&self, name: &str) -> Option<Vec<Arg>> {
        (name == "open").then(|| vec![Arg::path("file"), Arg::any("count").optional()])
    }

    fn navigate(&mut self, to: Navigation) -> Result<(), String> {
        self.moves.push(match to {
            Navigation::Into(p) => format!("> {p}"),
            Navigation::Up(n) => format!("up {n}"),
        });
        Ok(())
    }
}

fn run(src: &str) -> Result<Value, Error> {
    Interpreter::new(Fake::default()).run(src)
}

fn ok(src: &str) -> Value {
    run(src).unwrap_or_else(|e| panic!("{}", e.render(src)))
}

fn text(src: &str) -> String {
    ok(src).to_string()
}

fn fails(src: &str, needle: &str) {
    match run(src) {
        Ok(v) => panic!("`{src}` should fail, gave {v}"),
        Err(e) => assert!(e.message.contains(needle), "`{src}`: expected an error about `{needle}`, got: {}", e.message),
    }
}

#[test]
fn declarations() {
    assert_eq!(text("x := 1\nx = $x + 1\n$x"), "2");
    assert_eq!(text("limit :: 10\n$limit"), "10");
    assert_eq!(text("n: u32 = 5\nn = 6\n$n"), "6");
    assert_eq!(text("pi: f64 : 3\n$pi"), "3.0"); // an int where a float is expected
    fails("limit :: 10\nlimit = 11", "constant");
    fails("n: u8 = 300", "doesn't fit in u8");
    fails("n: u32 = 1\nn = -1", "doesn't fit");
    fails("x := 1\nx := 2", "already declared");
    fails("y = 3", "isn't declared");
    fails("n: u32", "every declaration has a value");
}

#[test]
fn the_colon_needs_a_space_in_declarations() {
    fails("x:u32 = 1", "put a space after the colon: `x: u32");
    fails("r :: {a:b}", "put a space after the colon: `a: b`");
}

#[test]
fn functions_are_constants() {
    let src = "
        double :: fn(n: s64) -> s64 { $n * 2 }
        double 21";
    assert_eq!(text(src), "42");
    // Recursion through the global name.
    let src = "
        fact :: fn(n: u32) -> u64 { if $n == 0 { 1 } else { $n * (fact ($n - 1)) } }
        fact 10";
    assert_eq!(text(src), "3628800");
    // Closures capture what they see.
    assert_eq!(text("make :: fn(k) { { |x| $x + $k } }\nadd3 :: make 3\nadd3 4"), "7");
    fails("f :: fn(n: u8) { $n }\nf 1000", "doesn't fit in u8");
}

#[test]
fn literals_and_their_text_form() {
    assert_eq!(text("[1, 2.5, \"café 🦀\", true]"), r#"[1, 2.5, "café 🦀", true]"#);
    assert_eq!(text("{ level: .warn, message: \"disk\" }"), r#"{ level: .warn, message: "disk" }"#);
    assert_eq!(text("[1MB, 4KiB, 1536B, 500ms, 3d, 90min]"), "[1MB, 4KiB, 1536B, 500ms, 3d, 90min]");
    assert_eq!(text("[some(1), none, ok, err(\"x\")]"), r#"[some(1), none, ok, err("x")]"#);
    assert_eq!(text("/home/documents/notes.md"), "/home/documents/notes.md");
    assert_eq!(text("./drafts"), "./drafts");
    assert_eq!(text("\"bidi \\u{202e} escaped\""), r#""bidi \u{202e} escaped""#);
}

#[test]
fn arithmetic_and_units() {
    assert_eq!(text("1 + 2 * 3"), "7");
    assert_eq!(text("(1 + 2) * 3"), "9");
    assert_eq!(text("1MB + 500KB"), "1500KB");
    assert_eq!(text("2h - 30min"), "90min");
    assert_eq!(text("1MB > 999KB"), "true");
    assert_eq!(text("\"a\" + \"b\""), r#""ab""#);
    assert_eq!(text("not (1 > 2) and 3 >= 3"), "true");
    fails("1 + \"a\"", "can't apply `+`");
    fails("1 / 0", "division by zero");
    fails("1 < 2 < 3", "comparisons don't chain");
    fails("1MB + 1s", "can't apply `+` to a size and a duration");
}

#[test]
fn hyphens_and_slashes_follow_spacing() {
    // `a - b` subtracts; `a-b` is one name; `f -1` passes a negative.
    assert_eq!(text("a := 5\nb := 2\n$a - $b"), "3");
    assert_eq!(text("next-u64 :: 7\n$next-u64"), "7");
    assert_eq!(text("echo 1 -1"), "[1, -1]");
    // `a / b` divides; `docs/notes` and `/home` are paths.
    assert_eq!(text("a := 6\n$a / 2"), "3");
    assert_eq!(text("echo docs/notes /home"), "[docs/notes, /home]");
    // `a-b` is one word.
    assert_eq!(text("echo a-b"), r#"["a-b"]"#);
}

#[test]
fn dots_are_fields_or_cases() {
    assert_eq!(text("e := { level: .warn }\n$e.level"), ".warn");
    assert_eq!(text("e := { a: { b: 1 } }\n$e.a.b"), "1");
    assert_eq!(text("echo .info"), "[.info]");
    fails("e := { a: 1 }\n$e.b", "no field `b`");
}

#[test]
fn pipelines_and_row_scopes() {
    assert_eq!(text("list | where $size > 1KB | length"), "2");
    assert_eq!(text("list | where $kind == .dir | first"), r#"{ name: "photos", kind: .dir, size: 0B }"#);
    assert_eq!(text("(list | sort-by size --reverse | first).name"), r#""video.mp4""#);
    assert_eq!(text("(list).name"), r#"["notes.md", "photos", "video.mp4"]"#);
    assert_eq!(text("list | each { |f| $f.size } | last"), "3MB");
    assert_eq!(text("list | first 2 | length"), "2");
    // `it` is the whole row.
    assert_eq!(text("[1, 5, 10] | where $it > 3"), "[5, 10]");
    // A name declared outside still resolves inside a row scope.
    assert_eq!(text("big :: 1MB\nlist | where $size > $big | length"), "1");
    fails("list | where $size", "must be a bool");
    fails("list | sort-by size --upward", "no flag `--upward`");
}

#[test]
fn short_forms_expand_to_the_registry() {
    assert_eq!(text("lt | we $kind == .file | lh"), "2");
    assert_eq!(kirin::short::expand("fd:text").as_deref(), Some("find:text"));
    assert_eq!(kirin::short::expand("lat").as_deref(), Some("last"));
    assert_eq!(kirin::short::expand("nope"), None);
    // The registry is unambiguous both ways.
    let reg = kirin::short::REGISTRY;
    for (i, (s, f)) in reg.iter().enumerate() {
        assert!(reg[i + 1..].iter().all(|(s2, f2)| s2 != s && f2 != f), "duplicate entry for {s}/{f}");
    }
}

#[test]
fn navigation() {
    let mut shell = Interpreter::new(Fake::default());
    for src in ["> /home/documents", ">documents/files", "> photos", "<", "<<<"] {
        shell.run(src).unwrap_or_else(|e| panic!("{}", e.render(src)));
    }
    assert_eq!(shell.host.moves, vec!["> /home/documents", "> documents/files", "> photos", "up 1", "up 3"]);
    // Inside expressions, `<` and `>` compare.
    assert_eq!(text("x := 2\n$x > 1"), "true");
}

#[test]
fn commands_flags_and_input() {
    assert_eq!(text("flags --overwrite --all"), r#"["overwrite", "all"]"#);
    assert_eq!(text("[1, 2] | input"), "[1, 2]");
    fails("frobnicate 1", "unknown command `frobnicate`");
    fails("x := 1\nx 2", "is a int, not a command");
    fails("import \"./x.kirin\"", "can't import");
}

#[test]
fn variables_have_a_dollar_and_words_are_text() {
    fails("echo $hello", "`$hello` isn't declared");
    fails("name :: 1\necho $nmae", "did you mean `$name`?");
    // Bare words are text: names of files, with dots, need no quotes.
    assert_eq!(text("echo hello notas.txt v1.2"), r#"["hello", "notas.txt", "v1.2"]"#);
    assert_eq!(text("echo \"file 1.txt\""), r#"["file 1.txt"]"#);
    assert_eq!(text("list := 1\necho $list list"), r#"[1, "list"]"#);
    // A declaration takes a whole pipeline.
    assert_eq!(text("files := list | where $size > 1KB\n$files | length"), "2");
    // Rows: fields are variables too, and a bare word names a field.
    assert_eq!(text("(list | sort-by size | first).name"), r#""photos""#);
    fails("$", "`$` starts a variable");
}

#[test]
fn strings_interpolate_and_raw_strings_dont() {
    assert_eq!(text("cc :: /store/abc-clang\n\"{$cc}/bin/clang\""), r#""/store/abc-clang/bin/clang""#);
    assert_eq!(text("\"{1 + 2} and {[1, 2] | length}\""), r#""3 and 2""#);
    assert_eq!(text("x :: { a: \"in\" }\n\"<{$x.a}>\""), r#""<in>""#);
    assert_eq!(text("\"{{literal}}\""), r#""{literal}""#);
    assert_eq!(text("\"{\"}}\"}\""), r#""}""#, "a string inside the expression, with a brace");
    assert_eq!(text("r\"for f in *.c; do ${CC} $f; done\""), r#""for f in *.c; do ${CC} $f; done""#);
    fails("\"a } b\"", "a lone `}`");
    fails("\"{}\"", "an empty `{}`");
    let src = "x :: 1\n\"{$x + \"a\"}\"";
    let e = run(src).unwrap_err();
    assert_eq!(e.line_column(src), (2, 3), "errors inside point into the string");
}

#[test]
fn named_parameters_and_defaults() {
    let src = "
        greet :: fn(name: string, greeting: string = \"hola\", mark: string = \"!\") { \"{$greeting}, {$name}{$mark}\" }
        [(greet mundo), (greet mundo greeting: hello), $greet(\"ana\", mark: \"?\"), $greet(name: \"x\")]";
    assert_eq!(text(src), r#"["hola, mundo!", "hello, mundo!", "hola, ana?", "hola, x!"]"#);
    // A default can use the parameters before it.
    assert_eq!(text("f :: fn(a: s64, b: s64 = $a * 2) { $a + $b }\nf 5"), "15");
    // Functions in records are called the same way.
    assert_eq!(text("m :: { twice: fn(x) { $x * 2 } }\n$m.twice(21)"), "42");
    fails("f :: fn(a) { $a }\nf", "missing argument `a`");
    fails("f :: fn(a) { $a }\nf b: 1", "no parameter `b` (there are: a)");
    fails("f :: fn(a) { $a }\n$f(1, a: 2)", "`a` given twice");
    fails("echo x: 1", "takes no named arguments");
}

#[test]
fn declared_arguments_are_checked_and_paths_decoded() {
    // Words and strings become paths where a path is declared.
    assert_eq!(text("open notas.txt"), "[notas.txt]");
    assert_eq!(text("open \"file 1.txt\" 3"), "[file 1.txt, 3]");
    assert_eq!(text("open docs/a.md"), "[docs/a.md]");
    fails("open", "`open` takes 1 to 2 arguments: open file [count]");
    fails("open a b c", "takes 1 to 2 arguments");
    fails("open 5", "`open`: `file` must be a path, not a int");
}

#[test]
fn errors_inside_functions_from_elsewhere_show_where_they_are() {
    let mut k = Interpreter::new(Fake::default());
    k.run_named("lib.kirin", "pad :: fn(x) {\n    $x + \"!\"\n}").unwrap();
    let src = "pad 5";
    let e = k.run(src).unwrap_err();
    let shown = e.render(src);
    assert!(shown.contains("2 |     $x + \"!\""), "the line in lib.kirin: {shown}");
    assert!(shown.contains("(in lib.kirin)"), "{shown}");
    // Errors in what was typed still point at what was typed.
    let e = k.run("pad").unwrap_err();
    assert!(e.render("pad").contains("1 | pad"), "{}", e.render("pad"));
}

#[test]
fn functions_with_all_defaults_are_called_when_piped_into_commands() {
    assert_eq!(text("pkg :: fn(opt: s64 = 2) { { opt: $opt } }\n$pkg | input"), "{ opt: 2 }");
    assert_eq!(text("pkg :: fn(opt: s64 = 2) { { opt: $opt } }\n$pkg(opt: 3) | input"), "{ opt: 3 }");
    // Not into builtins, and not functions that need arguments.
    assert_eq!(text("f :: fn(x) { $x }\n[$f] | length"), "1");
}

#[test]
fn lists_join_and_replace() {
    assert_eq!(text("[1, 2] + [3]"), "[1, 2, 3]");
    assert_eq!(text("[(\".profile\" | starts-with \".\"), (\"notes.md\" | ends-with \".txt\")]"), "[true, false]");
    assert_eq!(text("[\"-O2\", \"-g\"] | join \" \""), r#""-O2 -g""#);
    let src = "
        ssl :: { name: \"openssl\", version: \"3.0\" }
        mine :: { name: \"openssl\", version: \"3.4\" }
        app :: { name: \"curl\", inputs: { tls: $ssl, other: [$ssl] } }
        ($app | replace $ssl $mine).inputs.other";
    assert_eq!(text(src), r#"[{ name: "openssl", version: "3.4" }]"#);
    fails("[1] | replace 2 3", "nothing to replace");
}

#[test]
fn with_makes_a_changed_copy() {
    assert_eq!(text("p :: { name: \"doom\", opt: \"-O2\" }\n$p with { opt: \"-O3\", extra: true }"), r#"{ name: "doom", opt: "-O3", extra: true }"#);
    assert_eq!(text("p :: { a: 1 }\nq :: $p with { a: 2 }\n$p.a"), "1");
    fails("1 with { a: 2 }", "can't apply `with`");
}

#[test]
fn types_as_values() {
    let src = "
        Entry :: record { level: any, message: string }
        e: Entry = { message: \"hi\", level: .info }
        $e";
    // Fields come back in declared order.
    assert_eq!(text(src), r#"{ level: .info, message: "hi" }"#);
    fails("Entry :: record { message: string }\ne: Entry = { msg: \"hi\" }", "missing field `message`");
    fails("xs: list<u8> = [1, 2, 300]", "doesn't fit in u8");
    assert_eq!(text("o: option<string> = none\n$o"), "none");
}

#[test]
fn control_flow() {
    assert_eq!(text("n := 5\nif $n > 3 { \"many\" } else { \"few\" }"), r#""many""#);
    assert_eq!(text("n := 1\nif $n > 3 { 1 }\nelse if $n > 0 { 2 }\nelse { 3 }"), "2");
    fails("if 1 { 2 }", "`if` needs a bool");
    fails("fail \"stopped here\"", "stopped here");
}

#[test]
fn errors_point_at_the_problem() {
    let src = "x := 1\ny := $x + \"a\"";
    let e = run(src).unwrap_err();
    assert_eq!(e.line_column(src), (2, 6));
    let rendered = e.render(src);
    assert!(rendered.contains("2 | y := $x + \"a\""), "{rendered}");
    assert!(parse("[1, 2").is_err());
    assert!(parse("{ |x| $x").is_err());
}

#[test]
fn tables_show_lists_of_records() {
    let v = ok("list | sort-by size");
    let shown = show(&v);
    let lines: Vec<&str> = shown.lines().collect();
    assert_eq!(lines[0], "name       kind   size");
    assert_eq!(lines[2], "photos     .dir   0 B");
    assert_eq!(lines[3], "notes.md   .file  2.0 KB");
    assert_eq!(lines[4], "video.mp4  .file  3.0 MB");
}

#[test]
fn a_path_under_a_variable() {
    // `/` without spaces is part of a path, never division.
    assert_eq!(ok(r#"out :: "/store/x"
$out/bin/tool"#), Value::Path("/store/x/bin/tool".into()));
    assert_eq!(ok(r#"out :: "/store/x/"
[$out/share, $out]"#), Value::List(vec![Value::Path("/store/x/share".into()), Value::Str("/store/x/".into())]));
    assert_eq!(ok("a :: 6\nb :: 3\n$a / $b"), Value::Int(2));
    assert!(run("n :: 3\n$n/x").is_err_and(|e| e.message.contains("not a path")));
}
