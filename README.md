# kirin

Kirin, the OS's shell, configuration and scripting language
(`../docs/design.md` §11).

```
lang/   crate `kirin`: lexer, parser, evaluator, values. no_std + alloc,
        so the same code runs in the OS shell and on the host.
cli/    crate `kirin-cli`: a host REPL over your real files (binary `kirin`)
```

Try it:

```sh
cargo run -p kirin-cli            # REPL; Ctrl-D leaves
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

In the REPL, the host commands are `list`, `read`, `here`, `find:text`,
`find:file` and `find:all`; the language's own built-ins are `where`,
`sort-by`, `each`, `first`, `last`, `length`, `reverse` and `fail`. In the
OS, commands come from services through the namespace.

## Status (M4, step 1)

Done: declarations (`::`, `:=`, `: T =`, `: T :`), functions as constants,
closures, records, lists, options and results, paths, enum cases, units,
pipelines with row scopes, short forms from the fixed registry, navigation,
type checks (including declared record types), errors with source
positions, tables.

Not yet: `match`, `try`/`catch`, string interpolation, a date-time type
(the REPL's `list` has `age` instead of `modified`), the formatter (which
expands short forms on save), commands generated from WIT, the OS shell.

`cargo test` runs the language tests; `cargo xtask unit` in `../meta` runs
them with everything else.
