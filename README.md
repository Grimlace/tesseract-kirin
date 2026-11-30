# tesseract-kirin

Kirin: [Tesseract](https://github.com/Grimlace/tesseract-meta)'s shell, configuration, scripting and package
language ([design.md §11](docs/design.md)).

## Build and run

This repo is one part of [Tesseract](https://github.com/Grimlace/tesseract-meta). It builds inside the whole
system, whose repos sit side by side in one folder:

```sh
mkdir os && cd os
git clone https://github.com/Grimlace/tesseract-meta.git meta
cd meta
./fetch.sh              # clone the other repos next to it
cargo xtask run --gui   # build everything and boot it in QEMU
```

What to install first is in the [main README](https://github.com/Grimlace/tesseract-meta#build-and-run).

Kirin also runs on Linux. With the other repos fetched, from this folder:

```sh
cargo run -p kirin-cli            # a prompt; Ctrl-D leaves
cargo run -p kirin-cli -- x.kirin # run a file
```

```kirin
> /home/projects                          # /home is your home
lt | where size > 10KB | sort-by size --reverse
big :: fn(dir: path, n: u32) -> any { list dir | sort-by size --reverse | first n }
big ./src 3 | each { |f| f.name }
fd:text "TODO" ./src                       # find:text, rows of { file, line, column, text }
count: u32 = 0
count = count + 1
<<                                         # two levels up
```


## Features

- **Typed values and pipelines**: records, lists, options, results, paths,
  units. Nothing parses another program's text.
- **Services are commands**: each method of a service in view, typed from
  its interface.
- Functions, closures, imports, and short forms for interactive use.
- **Packages**: built into a content-addressed store, with profiles,
  generations and rollback, on Linux and on the OS.

Not yet: sandboxed builds, `match`, `try`/`catch`, a formatter. What's
next is in [introspection.md](https://github.com/Grimlace/tesseract-meta/blob/HEAD/docs/introspection.md).

## Architecture

```
lang/      lexer, parser, evaluator, values; no_std, so the same code is the
           OS's shell and the host's prompt
pkg/       packages: fetching, building, the store, profiles
builder/   the service that alone may change /store on the OS
cli/       `kirin`, the command, on Linux and on the OS
```

`cargo test` runs the language's tests; `cargo xtask unit` in `meta` runs
them with everything else.

## License

[MPL-2.0](LICENSE): changes to these files are shared under the same license;
they may be combined with code under any other.

The docs in `docs/` are [CC BY 4.0](docs/LICENSE).
