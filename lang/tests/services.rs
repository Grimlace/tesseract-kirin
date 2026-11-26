//! Protocol methods as commands: Kirin values through the wire encoding to
//! generated servers and back (design §11.2).

use interfaces::log::{self, Entry, Level, Logged, Logger};
use interfaces::rng::{self, Generator, RngError};
use interfaces::types::time::Instant;
use kirin::service::Services;
use kirin::{Host, Interpreter, Navigation, Value};
use std::cell::RefCell;
use std::convert::Infallible;
use std::rc::Rc;
use types::protocol::{Message, Transport};

/// Hands each request straight to a server.
struct Loopback(Box<dyn FnMut(&Message) -> Option<Message>>);

impl Transport for Loopback {
    type Error = Infallible;
    fn call(&mut self, request: Message) -> Result<Message, Infallible> {
        Ok((self.0)(&request).expect("a reply"))
    }
    fn send(&mut self, message: Message) -> Result<(), Infallible> {
        (self.0)(&message);
        Ok(())
    }
}

struct Counter(u64);

impl Generator for Counter {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(1);
        self.0
    }
    fn fill(&mut self, len: u32) -> Result<Vec<u8>, RngError> {
        if len > 4096 { Err(RngError::TooLong) } else { Ok((0..len).map(|i| i as u8).collect()) }
    }
}

#[derive(Default)]
struct LogService {
    entries: Vec<Logged>,
}

impl Logger for LogService {
    fn write(&mut self, entry: Entry) {
        let at = Instant { nanos: 1_500_000_000 * (self.entries.len() as u64 + 1) };
        self.entries.push(Logged { at, source: "shell".into(), entry });
    }
    fn recent(&mut self, max: u32) -> Vec<Logged> {
        let skip = self.entries.len().saturating_sub(max as usize);
        self.entries[skip..].to_vec()
    }
}

struct Shell {
    services: Services<Loopback>,
}

impl Host for Shell {
    fn command(&mut self, name: &str, input: Value, args: Vec<Value>, flags: &[String]) -> Option<Result<Value, String>> {
        self.services.command(name, input, args, flags)
    }
    fn is_command(&self, name: &str) -> bool {
        self.services.is_command(name)
    }
    fn navigate(&mut self, _: Navigation) -> Result<(), String> {
        Ok(())
    }
}

fn shell(first: u64) -> (Interpreter<Shell>, Rc<RefCell<LogService>>) {
    let mut services = Services::default();
    let mut rng = Counter(first);
    services.add("rng", rng::generator_schema(), Loopback(Box::new(move |m| rng::serve_generator(&mut rng, m))));
    let log_service = Rc::new(RefCell::new(LogService::default()));
    let l = log_service.clone();
    services.add("log", log::logger_schema(), Loopback(Box::new(move |m| log::serve_logger(&mut *l.borrow_mut(), m))));
    (Interpreter::new(Shell { services }), log_service)
}

fn text(shell: &mut Interpreter<Shell>, src: &str) -> String {
    shell.run(src).unwrap_or_else(|e| panic!("{}", e.render(src))).to_string()
}

fn fails(shell: &mut Interpreter<Shell>, src: &str, needle: &str) {
    match shell.run(src) {
        Ok(v) => panic!("`{src}` should fail, gave {v}"),
        Err(e) => assert!(e.message.contains(needle), "`{src}`: expected an error about `{needle}`, got: {}", e.message),
    }
}

#[test]
fn methods_are_commands() {
    let (mut sh, _) = shell(41);
    assert_eq!(text(&mut sh, "rng:next-u64"), "42");
    assert_eq!(text(&mut sh, "n := rng:next-u64\n$n + 1"), "44");
    // `ok` gives its value.
    assert_eq!(text(&mut sh, "rng:fill 3"), "[0, 1, 2]");
    assert_eq!(text(&mut sh, "rng:fill 3 | length"), "3");
}

#[test]
fn every_u64_survives() {
    let (mut sh, _) = shell(u64::MAX - 1);
    assert_eq!(text(&mut sh, "rng:next-u64"), u64::MAX.to_string());
}

#[test]
fn the_method_s_own_error_fails_the_command() {
    let (mut sh, _) = shell(0);
    fails(&mut sh, "rng:fill 5000", "rng:fill failed: .too-long");
}

#[test]
fn arguments_are_checked_against_the_schema() {
    let (mut sh, log) = shell(0);
    fails(&mut sh, "rng:fill 5000000000", "5000000000 doesn't fit in u32");
    fails(&mut sh, "rng:fill", "takes 1 argument, got 0; usage: rng:fill len: u32 -> result<list<u8>, rng-error>");
    fails(&mut sh, "rng:fill \"x\"", "len: expected u32, got \"x\" (string)");
    fails(&mut sh, "rng:fill 1 --fast", "takes no flags");
    fails(&mut sh, "rng:frob", "`rng` has no method `frob`; it has next-u64, fill");
    fails(&mut sh, "log:write { level: .loud, message: \"x\", fields: [] }", "`level` has no case `.loud`; it has .trace, .debug, .info, .warn, .error");
    fails(&mut sh, "log:write { level: .info, fields: [] }", "missing field `message: string`");
    fails(&mut sh, "log:write { level: .info, message: \"x\", fields: [], extra: 1 }", "`entry` has no field `extra`");
    fails(&mut sh, "log:write { level: .info, message: \"x\", fields: [[\"a\"]] }", "entry.fields[0]: expected tuple<string, string>");
    assert!(log.borrow().entries.is_empty(), "nothing was sent");
}

#[test]
fn records_enums_and_times_round_trip() {
    let (mut sh, log) = shell(0);
    text(&mut sh, "log:write { level: .warn, message: \"disk almost full\", fields: [[\"volume\", \"usb0\"]] }");
    // The input is the first argument.
    text(&mut sh, "{ message: \"hi\", level: .info, fields: [] } | log:write");
    assert_eq!(log.borrow().entries[0].entry.level, Level::Warn);
    assert_eq!(log.borrow().entries[1].entry.message, "hi");

    // Instants come back as durations since boot.
    assert_eq!(text(&mut sh, "(log:recent 10 | first).at"), "1500ms");
    assert_eq!(text(&mut sh, "log:recent 10 | where $it.entry.level == .warn | length"), "1");
    assert_eq!(text(&mut sh, "(log:recent 1 | first).entry.message"), "\"hi\"");
    assert_eq!(text(&mut sh, "(log:recent 2 | first).entry.fields"), r#"[["volume", "usb0"]]"#);
}

#[test]
fn describe_lists_methods_with_signatures() {
    let (mut sh, _) = shell(0);
    let shown = kirin::show(&sh.run("rng:describe").unwrap());
    let lines: Vec<&str> = shown.lines().collect();
    assert!(lines[0].starts_with("command"), "{shown}");
    assert!(lines[2].starts_with("rng:next-u64") && lines[2].contains("u64") && lines[2].contains("A random 64-bit number."), "{shown}");
    assert!(lines[3].contains("len: u32") && lines[3].contains("result<list<u8>, rng-error>"), "{shown}");
    // Commands are known to the interpreter's hints.
    fails(&mut sh, "[rng:next-u64]", "`rng:next-u64` is a command");
}
