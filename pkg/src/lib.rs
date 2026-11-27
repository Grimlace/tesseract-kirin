//! Kirin packages, the Nix way (design §10.1): a package is a Kirin value
//! saying where its sources come from and how to build them; building it
//! puts the result in a store under a name derived from the hash of
//! everything that went into it.
//!
//! ```kirin
//! hello :: {
//!     name: "hello",
//!     version: "1.0",
//!     sources: [{ url: "https://example.org/hello-1.0.tar.gz", sha256: "…" }],
//!     inputs: { cc: wasi-sdk },          # other packages; `$cc` in steps
//!     build: ["make", "cp hello.wasm $out/"],
//! }
//! ```
//!
//! - [`package`]: a Kirin value to a [`Package`] (checked), and its
//!   **derivation**: the canonical text of everything the build depends
//!   on, with inputs replaced by their store paths. Its hash names the
//!   output: `<store>/<hash>-<name>-<version>`. Change a source, a step or
//!   any input, anywhere down the tree, and the name changes; build the
//!   same thing twice and it's already there.
//! - [`store`]: realizing derivations: fetch sources and check their
//!   sha256, unpack, run the steps with `$out` and the inputs set, then
//!   make the output read-only. Profiles (what's installed) are numbered
//!   generations pointing into the store, so going back is switching a
//!   link.
//!
//! The builder runs on the development machine (with `curl`, `tar` and
//! `sh`) and on the OS, built with its std (the `fetch` service, tar and
//! gzip in Rust, and a small step runner, as there's no shell yet): see
//! `platform`. The package format and hashing are the same on both.

pub mod base32;
pub mod commands;
pub mod package;
mod platform;
pub mod steps;
pub mod store;

pub use package::{Package, Source, Step};

/// The standard modules, by name (`import "kirin:build"`).
pub fn std_module(name: &str) -> Option<&'static str> {
    match name {
        "build" => Some(include_str!("../std/build.kirin")),
        _ => None,
    }
}
pub use store::{Built, Store};
