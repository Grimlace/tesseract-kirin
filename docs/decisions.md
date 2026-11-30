# Decisions: Kirin and packages

What was chosen and why, newest last. The design says how things work; this
says what was chosen and what was left open. **Proposed** marks a choice made
to keep moving that is still open to change. Numbers are the whole system's:
[the index](https://github.com/Grimlace/tesseract-meta/blob/HEAD/docs/README.md) says where each is.

## D2. Builds are Kirin first, with Linux build tools available

A package says what it is and how to build it in Kirin, as a Nix flake
does. Steps are Kirin by default. For the software that exists, a build
can also run bash and the common Linux build tools (coreutils, make, tar,
sed, clang, …), ported to run on the OS, inside the build's sandbox.

*Why:* Kirin steps are typed and checkable before running; existing
projects come with shell scripts and Makefiles we shouldn't have to
rewrite.

*Built:* a package's `build` is a Kirin block (or a list of steps, Kirin
blocks or shell text). The builder runs a block in the unpacked sources,
with `$out`, `$src` and each input as variables, and these commands:
- `mkdir`, `copy` (links stay links), `write`, `read`, `exists`;
- `glob` (`*`, `**`) and `list`;
- `run`, and any other name runs that program. Its output goes to the log,
  and its standard output is the value.
- `> dir` moves into a directory.

The derivation hashes the block's text, plus every outside value it uses
(`$name`), so changing either renames the output. Shell steps keep their
old derivation lines, so existing store paths don't change. Shell steps
need `sh` on the development machine; on the OS, until `sh` is ported, a
small runner covers simple ones. `$out/bin` is a path under `$out`,
since a `/` without spaces is never division.

## D3. The store is `/store`, at the root

`/store/<hash>-<name>-<version>`, as in NixOS: the hash covers everything
that went into the build, so versions and variants of the same thing never
conflict. Outputs are read-only. What's installed is a profile: numbered
generations of links into the store.

*Built:* the files service refuses every change under `/store` but from a
connection with the role `builder`, which sees the whole tree.

**Installing.** `pkg:install $p os` in `kirin` on the OS builds into
`/store` and makes a generation of the profile:
- each generation is `/system/profiles/os-<n>/`, a link per name into the
  store;
- `/system/profile` links to the current generation, so rolling back moves
  that link;
- what building needs is in `/system/kirin`: sources, build directories,
  logs, and derivations (apart from the outputs, whose hash they share).

`cargo xtask run` writes the same format onto the disk directly, keeping
three generations.

**Removing.** `pkg:gc` removes what no generation reaches, directly or
through references (store hashes in a package's bytes, or a link's
target).

An app's own package is granted to it read-only as `/app` (through the
profile's links), and `/home/apps/<name>` as `/data`.

**The builder service** (`kirin/builder`, `os:builder`) is the one program
init gives the `builder` role. A client hands it a package the way a
flake is handed over, as a folder: the client's `kirin`, when it can't
change `/store` itself, puts the script's folder in the builder's staging
area, and the builder runs the script there. It allows imports from that
folder and the `pkg:` commands, and nothing else, so it never reads a
client's files for it. Steps' programs get the builder's namespace.

## D4. Builds happen on the OS

The host-side builder (`kirin/pkg` driven from the Linux CLI) is a
stepping stone. Order: filesystem and storage drivers, then networking,
then the builder as a service on the OS with compilers that run as
WebAssembly programs.

## D8. Lessons from Nix

Nix is slow to evaluate, and its language and interfaces grew over time
into several overlapping standards (channels, flakes, `nix-env`, the new
CLI). Kirin packages aim for:

- one way to define a package and one CLI;
- a pleasant, clear syntax (to be designed together, see Open);
- fast checks: evaluation results cached by the hash of their inputs, and
  type checks before anything runs;
- sandboxing that comes from the filesystem ([D7](https://github.com/Grimlace/tesseract-fs/blob/HEAD/docs/decisions.md#d7-the-filesystem-ours-with-jails-built-in)), not from emulating it.

## D12. Kirin syntax: variables, words, strings, imports, packages (2026-11)

- **Variables are written `$name`** (`$x`, `$config.path`, `{ |e| $e.size }`);
  declarations stay `name :: value`. Programs are unambiguous to read and
  to generate.
- **Bare words are text.** Since a variable always has `$`, a bare word in
  an argument is a word: `read notas.txt`, `list documents`, `> home`.
  Quoted strings always work and are the way to write names with spaces:
  `read "file 1.txt"`; completion adds the quotes. Commands **declare
  their arguments' types** (services through WIT, built-ins directly):
  a word or string passed where a path is expected becomes a path, and
  wrong arguments are reported before the command runs.
- **Strings interpolate `{expression}`**: `"{$cc}/bin/clang"`, `"{1 + 2}"`;
  `{{` and `}}` are literal braces. **Raw strings** `r"…"` don't
  interpolate at all (shell code with its own `${…}`).
- **Imports**, after Odin: `import "./wasi-sdk.kirin"` binds `$wasi-sdk`
  (the file's name), `import sdk "./wasi-sdk.kirin"` binds `$sdk`;
  `import "kirin:files"` takes a module of the standard library. A file's
  value is its last expression. Imports are cached by the file's hash.
- **Packages** are functions with named parameters and defaults
  (`doom(opt: "-O3")`); `$pkg with { … }` makes a variant; `replace`
  swaps one dependency everywhere instead of Nix's overlays. Build steps
  are Kirin commands; `sh` is the escape hatch, taking a string or a
  script file (`sh ./build.sh`).
