//! Kirin: the OS's shell, configuration and scripting language
//! (design §11).
//!
//! - [`lexer`] and [`parser`]: source to the syntax tree in [`ast`].
//! - [`eval`]: the [`Interpreter`]; everything outside the language
//!   (commands that touch the system, the current directory) goes through
//!   a [`Host`].
//! - [`value`]: runtime values and their text form.
//! - [`short`]: the fixed registry of short command names.
//! - [`service`]: protocol methods as typed commands (`rng:next-u64`).
//!
//! `no_std` with `alloc`, so the same code runs in the OS shell and in the
//! host REPL (`kirin-cli`).

#![no_std]

extern crate alloc;

pub mod ast;
pub mod eval;
pub mod lexer;
pub mod parser;
pub mod service;
pub mod short;
pub mod value;

pub use eval::{Host, Interpreter, Navigation};
pub use parser::parse;
pub use value::{Value, show};

use alloc::string::String;
use core::fmt;

/// Byte range in the source.
pub type Span = core::ops::Range<usize>;

/// Source text with a name (a file, or what was typed).
#[derive(Debug, PartialEq, Eq)]
pub struct Source {
    pub name: String,
    pub text: String,
}

/// A parse or run-time error, with where it happened.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Error {
    pub message: String,
    pub span: Span,
    /// The source `span` is in, when it isn't the one being run (an error
    /// inside a function imported from another file).
    pub source: Option<alloc::rc::Rc<Source>>,
}

impl Error {
    pub fn new(message: impl Into<String>, span: Span) -> Self {
        Error { message: message.into(), span, source: None }
    }

    /// Line and column (from 1, columns in characters) in `src`.
    pub fn line_column(&self, src: &str) -> (usize, usize) {
        let before = &src[..self.span.start.min(src.len())];
        let line = before.matches('\n').count() + 1;
        let start = before.rfind('\n').map_or(0, |i| i + 1);
        (line, before[start..].chars().count() + 1)
    }

    /// The error with the offending line and a caret under it; `src` is
    /// what was run (an error from another source shows that one).
    pub fn render(&self, src: &str) -> String {
        use core::fmt::Write;
        if let Some(s) = self.source.as_ref().filter(|s| s.text != src) {
            let inner = Error { source: None, ..self.clone() }.render(&s.text);
            return alloc::format!("{inner}\n  (in {})", s.name);
        }
        let (line, column) = self.line_column(src);
        let text = src.lines().nth(line - 1).unwrap_or("");
        let width = src[self.span.start.min(src.len())..self.span.end.min(src.len())].chars().take_while(|&c| c != '\n').count().max(1);
        let mut out = String::new();
        let _ = writeln!(out, "error: {}", self.message);
        let _ = writeln!(out, "  {line} | {text}");
        let pad = " ".repeat(line.to_string().len() + column + 4);
        let _ = write!(out, "{pad}{}", "^".repeat(width));
        out
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(&self.message)
    }
}

use alloc::string::ToString;
