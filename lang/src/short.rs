//! The fixed registry of short forms (design §11.2).
//!
//! First and last letter; where two commands collide, the more common one
//! keeps it and the other adds its second letter. Fixed: installing
//! something never changes what a short form means. Variants keep the short
//! form of their command (`fd:text` is `find:text`).

use alloc::format;
use alloc::string::String;

/// `(short, full)`.
pub const REGISTRY: &[(&str, &str)] = &[
    ("lt", "list"),
    ("lat", "last"),
    ("cy", "copy"),
    ("me", "move"),
    ("mae", "make"),
    ("re", "remove"),
    ("et", "edit"),
    ("ext", "exit"),
    ("fd", "find"),
    ("we", "where"),
    ("eh", "each"),
    ("ft", "first"),
    ("lh", "length"),
    ("sy", "sort-by"),
    ("ow", "show"),
];

/// The full name for a short form (`lt` → `list`, `fd:text` →
/// `find:text`), or `None` if `name` isn't one.
pub fn expand(name: &str) -> Option<String> {
    let (head, variant) = match name.split_once(':') {
        Some((h, v)) => (h, Some(v)),
        None => (name, None),
    };
    let full = REGISTRY.iter().find(|(s, _)| *s == head)?.1;
    Some(match variant {
        Some(v) => format!("{full}:{v}"),
        None => full.into(),
    })
}

/// The short form of a full name, if it has one.
pub fn short_of(name: &str) -> Option<&'static str> {
    REGISTRY.iter().find(|(_, f)| *f == name).map(|(s, _)| *s)
}
