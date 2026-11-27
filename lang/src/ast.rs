//! The syntax tree.

use crate::Span;
use alloc::boxed::Box;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;

pub type Block = Vec<Stmt>;

#[derive(Clone, Debug)]
pub enum Stmt {
    /// `x: T = v`, `x := v` (mutable); `x: T : v`, `x :: v` (constant).
    Decl { name: String, ty: Option<TypeExpr>, mutable: bool, value: Expr, span: Span },
    /// `x = v`
    Assign { name: String, value: Expr, span: Span },
    /// `> path` or `<<<`
    Nav { to: Nav, span: Span },
    /// `import "./file.kirin"`, `import name "kirin:files"`: binds `$name`.
    Import { name: Option<String>, spec: String, span: Span },
    Pipeline(Pipeline),
}

#[derive(Clone, Debug)]
pub enum Nav {
    Into(Expr),
    Up(u32),
}

/// `head | call | call ...`
#[derive(Clone, Debug)]
pub struct Pipeline {
    pub head: Stage,
    pub rest: Vec<Call>,
}

#[derive(Clone, Debug)]
pub enum Stage {
    Expr(Expr),
    Call(Call),
}

/// `name arg arg --flag`
#[derive(Clone, Debug)]
pub struct Call {
    pub name: String,
    pub args: Vec<Expr>,
    /// `name: value` arguments (for functions).
    pub named: Vec<(String, Expr)>,
    pub flags: Vec<String>,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct Expr {
    pub kind: ExprKind,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub enum Part {
    Text(String),
    Code(Expr),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
    /// `record with { field: value }`: a copy with fields replaced or added.
    With,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnOp {
    Neg,
    Not,
}

#[derive(Clone, Debug)]
pub enum ExprKind {
    Nothing,
    Bool(bool),
    Int(i64),
    Float(f64),
    Size(u64),
    Duration(i64),
    Str(String),
    Path(String),
    Case(String),
    /// `$name`
    Var(String),
    /// `$out/bin`: the variable's path, joined with the rest.
    VarPath(String, String),
    /// A bare word: text (`notas.txt`, `home`).
    Word(String),
    /// `"text {expression} text"`
    Interp(Vec<Part>),
    List(Vec<Expr>),
    Record(Vec<(String, Expr)>),
    /// `some(x)`, `ok(x)`, `err(x)`; `none` is `Variant("none", None)`.
    Variant(String, Option<Box<Expr>>),
    Field(Box<Expr>, String),
    /// `$f(1, name: value)`: calling a function value.
    Apply(Box<Expr>, Vec<Expr>, Vec<(String, Expr)>),
    Unary(UnOp, Box<Expr>),
    Binary(BinOp, Box<Expr>, Box<Expr>),
    If { cond: Box<Expr>, then: Block, otherwise: Option<Box<Expr>> },
    Block(Block),
    Closure(Rc<Closure>),
    /// `(a | b)`
    Pipeline(Box<Pipeline>),
    /// `record { name: type, ... }`: a type as a value.
    Type(TypeExpr),
}

#[derive(Clone, Debug)]
pub struct Param {
    pub name: String,
    pub ty: Option<TypeExpr>,
    /// `name: T = default`: evaluated when the argument isn't given, with
    /// the earlier parameters in scope.
    pub default: Option<Expr>,
}

/// `fn(a: T) -> R { ... }` or `{ |a| ... }`
#[derive(Clone, Debug)]
pub struct Closure {
    pub params: Vec<Param>,
    pub ret: Option<TypeExpr>,
    pub body: Block,
}

#[derive(Clone, Debug, PartialEq)]
pub enum TypeExpr {
    /// `u32`, `string`, or a declared type's name.
    Name(String),
    /// `list<T>`, `option<T>`
    Generic(String, Vec<TypeExpr>),
    /// `record { a: T }`
    Record(Vec<(String, TypeExpr)>),
}

impl core::fmt::Display for TypeExpr {
    fn fmt(&self, f: &mut core::fmt::Formatter) -> core::fmt::Result {
        match self {
            TypeExpr::Name(n) => f.write_str(n),
            TypeExpr::Generic(n, args) => {
                write!(f, "{n}<")?;
                for (i, a) in args.iter().enumerate() {
                    if i > 0 {
                        f.write_str(", ")?;
                    }
                    write!(f, "{a}")?;
                }
                f.write_str(">")
            }
            TypeExpr::Record(fields) => {
                f.write_str("record { ")?;
                for (i, (n, t)) in fields.iter().enumerate() {
                    if i > 0 {
                        f.write_str(", ")?;
                    }
                    write!(f, "{n}: {t}")?;
                }
                f.write_str(" }")
            }
        }
    }
}
