//! Source text to tokens (design §11.3).
//!
//! The whitespace rules live here:
//! - `name:variant` with no spaces is one command name (`find:text`);
//! - `-` inside a word is part of it (`next-u64`); `/` right after a word
//!   continues a relative path (`docs/notes`), and `/` followed by a
//!   non-space starts a rooted path (`/home`); division and subtraction
//!   take spaces around them;
//! - a dot after a value with no space is field access, otherwise `.name` is
//!   an enum case.

use crate::{Error, Span};
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

#[derive(Clone, Debug, PartialEq)]
pub enum Tok {
    /// An identifier, keyword or command name, including variants
    /// (`find:text`).
    Name(String),
    Int(i64),
    Float(f64),
    /// Bytes.
    Size(u64),
    /// Nanoseconds.
    Duration(i64),
    Str(String),
    /// A string with `{expression}` parts.
    Interp(Vec<Piece>),
    /// `$name`
    Var(String),
    /// `$out/bin/tool`: a path under a variable's (no spaces around `/`).
    VarPath(String, String),
    Path(String),
    /// `.warn`
    Case(String),
    /// `--name`
    Flag(String),
    Colon,
    ColonEq,
    ColonColon,
    Eq,
    Arrow,
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    EqEq,
    NotEq,
    Lt,
    Le,
    Gt,
    Ge,
    Pipe,
    Comma,
    Dot,
    LParen,
    RParen,
    LBracket,
    RBracket,
    LBrace,
    RBrace,
    /// A line break or `;`: ends a statement.
    Newline,
    Eof,
}

/// Part of an interpolated string.
#[derive(Clone, Debug, PartialEq)]
pub enum Piece {
    Text(String),
    /// Source of an expression, and where it starts in the whole input.
    Code(String, usize),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Token {
    pub tok: Tok,
    pub span: Span,
    /// Whitespace (or the start of input) right before this token.
    pub space_before: bool,
}

impl Tok {
    /// Tokens that end a value: a `.` right after one is field access.
    fn ends_value(&self) -> bool {
        matches!(
            self,
            Tok::Name(_)
                | Tok::Int(_)
                | Tok::Float(_)
                | Tok::Size(_)
                | Tok::Duration(_)
                | Tok::Str(_)
                | Tok::Interp(_)
                | Tok::Var(_)
                | Tok::VarPath(..)
                | Tok::Path(_)
                | Tok::Case(_)
                | Tok::RParen
                | Tok::RBracket
                | Tok::RBrace
        )
    }
}

fn is_name_start(c: char) -> bool {
    c.is_alphabetic() || c == '_'
}

fn is_name_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Characters that end a path literal.
fn ends_path(c: char) -> bool {
    c.is_whitespace() || matches!(c, '|' | '(' | ')' | '[' | ']' | '{' | '}' | ',' | ';' | '"' | '#')
}

const SIZE_UNITS: &[(&str, u64)] = &[
    ("B", 1),
    ("KB", 1_000),
    ("MB", 1_000_000),
    ("GB", 1_000_000_000),
    ("TB", 1_000_000_000_000),
    ("KiB", 1 << 10),
    ("MiB", 1 << 20),
    ("GiB", 1 << 30),
    ("TiB", 1 << 40),
];

const DURATION_UNITS: &[(&str, i64)] = &[
    ("ns", 1),
    ("us", 1_000),
    ("ms", 1_000_000),
    ("s", 1_000_000_000),
    ("min", 60_000_000_000),
    ("h", 3_600_000_000_000),
    ("d", 86_400_000_000_000),
    ("w", 604_800_000_000_000),
];

pub(crate) fn size_units() -> &'static [(&'static str, u64)] {
    SIZE_UNITS
}

pub(crate) fn duration_units() -> &'static [(&'static str, i64)] {
    DURATION_UNITS
}

struct Lexer<'a> {
    src: &'a str,
    pos: usize,
    out: Vec<Token>,
}

impl<'a> Lexer<'a> {
    fn peek(&self) -> Option<char> {
        self.src[self.pos..].chars().next()
    }

    fn peek2(&self) -> Option<char> {
        let mut it = self.src[self.pos..].chars();
        it.next();
        it.next()
    }

    fn bump(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.pos += c.len_utf8();
        Some(c)
    }

    fn take_while(&mut self, f: impl Fn(char) -> bool) -> &'a str {
        let start = self.pos;
        while self.peek().is_some_and(&f) {
            self.bump();
        }
        &self.src[start..self.pos]
    }

    fn error(&self, at: usize, message: impl Into<String>) -> Error {
        Error::new(message, at..self.pos.max(at + 1))
    }

    fn prev_ends_value(&self, space_before: bool) -> bool {
        !space_before && self.out.last().is_some_and(|t| t.tok.ends_value())
    }

    fn push(&mut self, tok: Tok, start: usize, space_before: bool) {
        self.out.push(Token { tok, span: start..self.pos, space_before });
    }

    fn run(mut self) -> Result<Vec<Token>, Error> {
        let mut space_before = true;
        loop {
            // Whitespace and comments.
            match self.peek() {
                None => break,
                Some(' ' | '\t' | '\r') => {
                    self.bump();
                    space_before = true;
                    continue;
                }
                Some('#') => {
                    self.take_while(|c| c != '\n');
                    continue;
                }
                _ => {}
            }
            let start = self.pos;
            let c = self.peek().expect("checked above");
            let tok = match c {
                '\n' | ';' => {
                    self.bump();
                    Tok::Newline
                }
                '"' => self.string()?,
                'r' if self.peek2() == Some('"') => {
                    self.bump();
                    Tok::Str(self.raw_string()?)
                }
                '$' if self.peek2().is_some_and(is_name_start) => {
                    self.bump();
                    let name = self.take_while(|c| is_name_char(c) || c == '-').to_string();
                    // `$out/bin`: a path under it (a binary `/` has spaces).
                    if self.peek() == Some('/') && self.peek2().is_some_and(|n| !n.is_whitespace() && n != '=' && !ends_path(n)) {
                        self.bump();
                        Tok::VarPath(name, self.take_while(|c| !ends_path(c)).to_string())
                    } else {
                        Tok::Var(name)
                    }
                }
                '$' => return Err(self.error(start, "`$` starts a variable: `$name`")),
                c if c.is_ascii_digit() => self.number()?,
                c if is_name_start(c) => self.word(),
                '/' if self.peek2().is_some_and(|n| !n.is_whitespace() && n != '=') => {
                    Tok::Path(self.take_while(|c| !ends_path(c)).to_string())
                }
                '.' if self.peek2() == Some('/') => Tok::Path(self.take_while(|c| !ends_path(c)).to_string()),
                '.' if self.peek2().is_some_and(is_name_start) && !self.prev_ends_value(space_before) => {
                    self.bump();
                    Tok::Case(self.take_while(|c| is_name_char(c) || c == '-').to_string())
                }
                '-' if self.peek2() == Some('-') => {
                    self.bump();
                    self.bump();
                    let name = self.take_while(|c| is_name_char(c) || c == '-');
                    if name.is_empty() {
                        return Err(self.error(start, "expected a flag name after `--`"));
                    }
                    Tok::Flag(name.to_string())
                }
                _ => self.symbol(start)?,
            };
            self.push(tok, start, space_before);
            space_before = false;
        }
        let end = self.pos;
        self.out.push(Token { tok: Tok::Eof, span: end..end, space_before: true });
        Ok(self.out)
    }

    /// A name, a `name:variant` command, a word with dots (`notas.txt`), or
    /// a relative path `a/b`.
    fn word(&mut self) -> Tok {
        let start = self.pos;
        self.take_while(|c| is_name_char(c) || c == '-');
        // `notas.txt`, `v1.2`: a dot glued between word characters. (Field
        // access is on variables, `$x.field`, so a bare word has none.)
        while self.peek() == Some('.') && self.peek2().is_some_and(|c| is_name_char(c) || c == '-') {
            self.bump();
            self.take_while(|c| is_name_char(c) || c == '-');
        }
        // `find:text`: a colon glued to two words.
        if self.peek() == Some(':') && self.peek2().is_some_and(is_name_start) {
            self.bump();
            self.take_while(|c| is_name_char(c) || c == '-');
        }
        // `documents/files`: a slash glued to a word continues a path.
        if self.peek() == Some('/') {
            self.take_while(|c| !ends_path(c));
            return Tok::Path(self.src[start..self.pos].to_string());
        }
        Tok::Name(self.src[start..self.pos].to_string())
    }

    fn number(&mut self) -> Result<Tok, Error> {
        let start = self.pos;
        if self.peek() == Some('0') && self.peek2() == Some('x') {
            self.bump();
            self.bump();
            let digits: String = self.take_while(|c| c.is_ascii_hexdigit() || c == '_').chars().filter(|&c| c != '_').collect();
            return i64::from_str_radix(&digits, 16).map(Tok::Int).map_err(|_| self.error(start, "bad hex number"));
        }
        let mut text: String = self.take_while(|c| c.is_ascii_digit() || c == '_').chars().filter(|&c| c != '_').collect();
        let mut float = false;
        if self.peek() == Some('.') && self.peek2().is_some_and(|c| c.is_ascii_digit()) {
            self.bump();
            float = true;
            text.push('.');
            text.extend(self.take_while(|c| c.is_ascii_digit() || c == '_').chars().filter(|&c| c != '_'));
        }
        let unit = self.take_while(|c| c.is_ascii_alphabetic());
        if !unit.is_empty() {
            let value: f64 = text.parse().map_err(|_| self.error(start, "bad number"))?;
            if let Some((_, scale)) = SIZE_UNITS.iter().find(|(u, _)| *u == unit) {
                return Ok(Tok::Size((value * *scale as f64) as u64));
            }
            if let Some((_, scale)) = DURATION_UNITS.iter().find(|(u, _)| *u == unit) {
                return Ok(Tok::Duration((value * *scale as f64) as i64));
            }
            return Err(self.error(start, format!("unknown unit `{unit}` (sizes: B, KB, MB, GB, KiB, MiB, ...; durations: ns, us, ms, s, min, h, d, w)")));
        }
        if float {
            text.parse().map(Tok::Float).map_err(|_| self.error(start, "bad number"))
        } else {
            text.parse().map(Tok::Int).map_err(|_| self.error(start, "integer too large"))
        }
    }

    /// `"..."`: escapes, `{expression}` parts, `{{` and `}}` for braces.
    fn string(&mut self) -> Result<Tok, Error> {
        let start = self.pos;
        self.bump(); // opening quote
        let mut pieces = Vec::new();
        let mut s = String::new();
        loop {
            let c = self.bump().ok_or_else(|| self.error(start, "unterminated string"))?;
            match c {
                '"' => break,
                '{' if self.peek() == Some('{') => {
                    self.bump();
                    s.push('{');
                }
                '}' if self.peek() == Some('}') => {
                    self.bump();
                    s.push('}');
                }
                '}' => return Err(self.error(self.pos - 1, "a lone `}` in a string: write `}}`")),
                '{' => {
                    // The expression, up to the matching brace (strings in it
                    // may hold braces).
                    let code_start = self.pos;
                    let mut depth = 1;
                    let mut in_string = false;
                    loop {
                        let c = self.bump().ok_or_else(|| self.error(code_start - 1, "unterminated `{` in a string"))?;
                        match c {
                            '\\' if in_string => {
                                self.bump();
                            }
                            '"' => in_string = !in_string,
                            '{' if !in_string => depth += 1,
                            '}' if !in_string => {
                                depth -= 1;
                                if depth == 0 {
                                    break;
                                }
                            }
                            _ => {}
                        }
                    }
                    let code = self.src[code_start..self.pos - 1].to_string();
                    if code.trim().is_empty() {
                        return Err(self.error(code_start - 1, "an empty `{}` in a string: write `{{}}` for braces"));
                    }
                    if !s.is_empty() {
                        pieces.push(Piece::Text(core::mem::take(&mut s)));
                    }
                    pieces.push(Piece::Code(code, code_start));
                }
                '\\' => {
                    let e = self.bump().ok_or_else(|| self.error(start, "unterminated string"))?;
                    s.push(match e {
                        'n' => '\n',
                        't' => '\t',
                        'r' => '\r',
                        '\\' | '"' => e,
                        'u' => {
                            let at = self.pos;
                            if self.bump() != Some('{') {
                                return Err(self.error(at, "expected `{` after \\u"));
                            }
                            let hex = self.take_while(|c| c != '}');
                            let code = u32::from_str_radix(hex, 16).ok().and_then(char::from_u32);
                            self.bump();
                            code.ok_or_else(|| self.error(at, "bad \\u{...} escape"))?
                        }
                        _ => return Err(self.error(self.pos - e.len_utf8() - 1, format!("unknown escape `\\{e}`"))),
                    });
                }
                c => s.push(c),
            }
        }
        if pieces.is_empty() {
            return Ok(Tok::Str(s));
        }
        if !s.is_empty() {
            pieces.push(Piece::Text(s));
        }
        Ok(Tok::Interp(pieces))
    }

    /// `r"..."`: exactly what's between the quotes (no escapes, no
    /// interpolation).
    fn raw_string(&mut self) -> Result<String, Error> {
        let start = self.pos;
        self.bump(); // opening quote
        let text = self.take_while(|c| c != '"').to_string();
        if self.bump() != Some('"') {
            return Err(self.error(start, "unterminated raw string"));
        }
        Ok(text)
    }

    fn symbol(&mut self, start: usize) -> Result<Tok, Error> {
        let c = self.bump().expect("caller peeked");
        let next = self.peek();
        let mut two = |tok| {
            self.bump();
            Ok(tok)
        };
        match (c, next) {
            (':', Some(':')) => two(Tok::ColonColon),
            (':', Some('=')) => two(Tok::ColonEq),
            ('=', Some('=')) => two(Tok::EqEq),
            ('!', Some('=')) => two(Tok::NotEq),
            ('<', Some('=')) => two(Tok::Le),
            ('>', Some('=')) => two(Tok::Ge),
            ('-', Some('>')) => two(Tok::Arrow),
            (':', _) => Ok(Tok::Colon),
            ('=', _) => Ok(Tok::Eq),
            ('<', _) => Ok(Tok::Lt),
            ('>', _) => Ok(Tok::Gt),
            ('+', _) => Ok(Tok::Plus),
            ('-', _) => Ok(Tok::Minus),
            ('*', _) => Ok(Tok::Star),
            ('/', _) => Ok(Tok::Slash),
            ('%', _) => Ok(Tok::Percent),
            ('|', _) => Ok(Tok::Pipe),
            (',', _) => Ok(Tok::Comma),
            ('.', _) => Ok(Tok::Dot),
            ('(', _) => Ok(Tok::LParen),
            (')', _) => Ok(Tok::RParen),
            ('[', _) => Ok(Tok::LBracket),
            (']', _) => Ok(Tok::RBracket),
            ('{', _) => Ok(Tok::LBrace),
            ('}', _) => Ok(Tok::RBrace),
            ('!', _) => Err(self.error(start, "`!` isn't an operator; use `not`")),
            _ => Err(self.error(start, format!("unexpected character `{c}`"))),
        }
    }
}

pub fn lex(src: &str) -> Result<Vec<Token>, Error> {
    Lexer { src, pos: 0, out: Vec::new() }.run()
}
