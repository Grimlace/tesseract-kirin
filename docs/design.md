# Design: Kirin and packages

This repo's part of Tesseract's design. Section numbers are the whole
design's, so they have gaps here; [the index](https://github.com/Grimlace/tesseract-meta/blob/HEAD/docs/README.md) says where each is.

## 11. Kirin: shell, configuration and scripting language

**Kirin** (working name) is one language for the shell, for configuration
and for scripts. It is a real programming language specialized for driving
the OS, not a Bash equivalent, and not "easy for non-developers" in the SQL
sense: it is programmatic, and every line says what it intends. The model
is nushell's: typed values flowing through pipelines.

### 11.1 Principles

- **Typed values, not text.** Commands take and return typed values ([§6](https://github.com/Grimlace/tesseract-types/blob/HEAD/docs/design.md#6-data-model-and-interface-language)).
  Most commands *are* protocol methods from WIT, so the shell knows every
  signature: it completes arguments by type and rejects mistakes before
  running anything.
- **No hidden string processing.** No implicit word splitting, no implicit
  glob expansion, no quoting puzzles. A path is a `path`, a list is a
  `list`; a glob is an explicit value (`glob "*.png"`).
- **Errors are values:** `result`s, as in the protocols, not exit codes
  with text on stderr. Unhandled errors stop a pipeline and say where.
- **One language, two modes, decided by capabilities:**
  - *Config mode*: evaluated with **no capabilities**, so it is pure,
    cacheable and parallel. Its output is a typed value, `SystemConfig`.
  - *Shell and script mode*: the same language, holding capabilities.
    Every effect goes through a capability the script visibly holds.
- **Apply = reconcile.** Each service gets its slice of the desired state,
  compares it with the actual state and converges. `config diff` shows
  typed differences before anything changes; each apply is a generation.

```
# config (pure)
firewall.rules += { allow: tcp, port: 22, from: lan }
services.display.renderer = "gpu-basic"

# shell (effectful), same types and the same services
firewall:add-rule { allow: tcp, port: 22, from: lan }
rng:next-u64 | into hex
fs query { kind: image } | sort-by size | first 5
```

### 11.2 Names and short forms

- Commands have full, descriptive names: `list`, `copy`, `move`, `remove`.
- Core commands also have a **short form**: first and last letter
  (`list` → `lt`, `copy` → `cy`). Where two collide, the more common command
  keeps it and the other adds its second letter (`move` keeps `me`, `make`
  gets `mae`; `list` keeps `lt`, `last` gets `lat`). Variants keep theirs:
  `fd:text`. Short forms come from a **fixed registry**, documented and stable:
  installing something never changes what a short form means. Other
  commands get short forms only as user aliases, and defining an alias that
  collides is an error.
- **Short forms are for the prompt.** When a script or config is saved, the
  formatter expands them to full names, so code that others read says
  `list`, not `lt`. The shell says when it does this (a one-line notice),
  and the expansion can be turned off per user or per file.
- **Protocol methods are commands named `service:method`**, the same form as
  `find:text`: `rng:next-u64`, `log:recent 10`. The service name is the
  namespace name, and the signature comes from the protocol's schema, which
  codegen emits with parameter names and docs. Arguments are checked
  against the schema before anything is sent (`rng:fill 5000000000` → `len:
  5000000000 doesn't fit in u32; usage: rng:fill len: u32 -> ...`).
  `service:describe` lists a service's methods as a table.
  - A pipeline's input is the method's first argument:
    `{ level: .info, message: "hi", fields: [] } | log:write`.
  - A method returning `result` gives its `ok` value, and its `err` fails the
    command (`rng:fill failed: .too-long`), as unhandled errors do (§11.1).
  - WIT to Kirin: integers become `int` (an `int` holds every `s64` and every
    `u64`), records become records (with `option` fields optional on the way
    in), enum cases become `.case`, a variant case with a payload becomes
    `{ case: payload }`, flags become a list of cases, tuples become lists,
    and `os:types/time` instants and durations become durations. Handles
    can't be passed from the shell yet.

### 11.3 Syntax

Declarations follow Jai and Odin: the name, a colon, then either a type or
the value.

```kirin
count: u32 = 0          # mutable, typed
count := 0              # mutable, inferred
limit: u32 : 10         # constant, typed
limit :: 10             # constant, inferred
count = $count + 1      # reassign (mutable only)

recent :: fn(dir: path) -> list<file> { list $dir | where $modified > now - 3d }
Entry  :: record { level: level, message: string }
```

- **One form for everything named:** values, functions (constants holding
  closures) and types. A config file is mostly `::` constants.
- **Every declaration has a value.** No zero-initialized `x: u32`, which
  would also make `{ a: u32 }` ambiguous between a record and a block.
- **Variables are `$name`** (decisions [D12](decisions.md#d12-kirin-syntax-variables-words-strings-imports-packages-2026-11)): `$count`, `$entry.level`,
  `{ |e| $e.size }`. A declaration names without the sigil (`count := 0`).
- **Bare words are text**, so file names need no quotes:
  `read notas.txt`, `list documents`, `> home`. Quotes write names with
  spaces (`read "file 1.txt"`). Commands declare their arguments' types,
  so a word passed where a path is expected is a path.
- **A path under a variable:** `$out/bin/clang` (no spaces: a `/` with
  spaces divides).
- **Strings interpolate** `{expression}`: `"{$cc}/bin/clang"`; `{{` and `}}`
  are braces. **Raw strings** `r"…"` take everything literally (shell code).
- **Imports**, after Odin: `import "./wasi-sdk.kirin"` binds `$wasi-sdk`,
  `import sdk "./wasi-sdk.kirin"` binds `$sdk`, `import "kirin:files"` takes
  a standard module. A file's value is its last expression.
- **`with`** makes a changed copy of a record: `$doom with { opt: "-O3" }`.
- **Functions take named parameters with defaults**:
  `fn(opt: string = "-O2", data: any = $freedoom) { … }`. Call them like a
  command (`greet mundo greeting: hello`) or glued to the value
  (`$doom(opt: "-O3")`, `$build.c-project(name: "doom", …)`). A default
  sees the parameters before it. Closures keep the names visible where
  they were made, so a function imported from another file keeps that
  file's names.
- **Commands declare their arguments** (`read path`, `move from to`,
  `list [dir]`): wrong counts and kinds are reported before the command
  runs, and words or strings where a path goes become paths.
- **`join`** and **`replace`**: `[a, b] | join " "`;
  `$system | replace $openssl $mine` swaps a value everywhere inside
  (instead of Nix's overlays).
- **Builders are Kirin** (`import "kirin:build"`): `c-project` turns a few
  fields into a package's steps, all visible in `pkg:plan`. Its step is a
  Kirin block (`glob` the sources, `parallel` the compiles, `run` the link),
  so it runs the same on the development machine and on the OS, with
  wasi-sdk or with clang as WebAssembly. A build step can also be a script
  file (`./build.sh`), whose contents count in the hash.
- Enum cases are written `.warn`, picked by the expected type.
- **Paths start at your namespace root:** `/home/documents/notes.md`,
  `/store/lib/http`, `/volumes/usb0`, or `./drafts` relative to where you
  are. `/home` *is* this user's home: every process has its own view, so
  there is no `~`, no `$HOME`, and no global root to confuse it with.
- **Command variants:** `find:text`, written without spaces, is one command
  name. Declarations put a space after the colon (`x: u32 = 1`); the
  formatter enforces it, and `x:u32 = 1` gets an error pointing at the fix.
- **Whitespace that matters, all of it formatter-enforced:** a binary `-` or
  `/` has spaces around it (`a - b`, `a / b`), since `next-u64` is a name and
  `docs/notes` is a path; a dot after a variable is field access
  (`$entry.level`), a dot inside a word is part of it (`notas.txt`), and a
  dot after a space is an enum case (`.warn`).
- **Units are literals:** `1MB`, `4KiB`, `500ms`, `3d`, so
  `where $size > 1MB` compares sizes.
- **Commands and arguments:** a statement starts with a command name or an
  expression. The right side of a declaration or assignment is a whole
  pipeline: `files := list /home | where $size > 1MB`. Arguments are expressions separated by spaces; flags are
  `--name`. In a pipeline, each command receives the previous value as its
  input. In `where` and `sort-by`, the current row's fields are variables
  (and the row is `$it`): `where $size > 1MB`; `sort-by modified` takes a
  field's name.
- **Errors:** `fail` raises one, `try { } catch { |e| }` handles it, `match`
  destructures `result`s and `option`s.

### 11.4 Search: `find:`

`find:text "TODO" /home/projects` (rows of `{ file, line, column, text }`),
`find:file { name: "*.md" } /home`, and `find:all "invoice"`, which returns
a record with one table per category (files, text, apps, settings, ...),
shown as sections. Categories come from services implementing a
`searchable` interface: a new category is a new service, not a new flag.

### 11.5 Moving around

- `> path` moves into a directory (`> documents/files`, or without the
  space: `>documents/files`). It takes any path: `> /store/lib/http`,
  `> /home`.
- `<` moves up one level; stack them: `<<<` is three levels up.
- `>` and `<` mean this **only at the start of a statement**. Inside an
  expression they are comparisons (`x > 3`). The language has no shift
  operators (`shl`, `shr` are functions), so `<<` and `<<<` are free.

### 11.6 The console: no pty, no VT100

Terminals today are a byte stream with escape codes, extended by
workarounds (kitty's graphics and keyboard protocols). Here, two protocols
over channels replace it:

- **Output as values.** Commands return typed values: tables, records,
  trees, images, rich text, progress. The console is a *renderer* of
  values, closer to a notebook than to a terminal: tables can be sorted
  after the fact, images are just values, and a rerun can update its
  output in place. Plain text is one value type among others.
- **Surfaces for full-screen programs.** Editors and the like get a grid of
  styled cells plus images, and receive **typed input events**: keys with
  modifiers, presses and releases, text input (IME) and the mouse as data,
  with no escape-sequence ambiguity.
- The console is a service, restartable without killing the shell, as the
  compositor is ([§9.3](https://github.com/Grimlace/tesseract-userspace/blob/HEAD/docs/design.md#93-graphics-our-own-display-protocol)).
- A **VT bridge** component runs ported terminal programs and ssh sessions
  to other systems inside a surface.

**Today** (M4), on the serial console:

- The **`console` service** owns the console device and speaks
  `os:console/console.screen`: `show(document)`, `show-error`, `print`,
  `read-line(prompt)`. Clients send **values, not text**: a `document` is a
  value tree flattened into a list (WIT has no recursive types), and the
  console decides how it looks. On a text terminal (`term::render`): a list
  of records is a table, a record of lists is sections, sizes and durations
  are rounded in tables, everything else prints as a Kirin literal, with
  color.
- **Line editing** lives in the console too (`term::edit`): cursor keys,
  word moves, Home/End, history, Ctrl-W/U/K/L/C/D. `read-line` is answered
  only when the person presses Enter; until then the console keeps the
  request and watches the keyboard.
- The **shell** only runs Kirin: it reads lines from the console, and sends
  results and errors back as values.
- With a display, the same protocol is served by the **terminal**, which
  draws values natively ([§9.3](https://github.com/Grimlace/tesseract-userspace/blob/HEAD/docs/design.md#93-graphics-our-own-display-protocol)); the serial console stays for headless use
  and tests.

### 11.7 One shared environment

Instead of each process copying a bag of strings at start, and each shell
reading its own startup files, the **environment is a service** in the
namespace holding typed, layered values:

- **Layers:** system → user → session → project → process. Each is a typed
  record in the declarative configuration, so environments have
  generations and rollback like everything else.
- **Typed values:** `path` is a `list<path>`, not a colon-separated string.
  Many uses of `PATH` disappear: commands are found through the namespace
  and the store.
- **Shared and live:** every new shell reads the same values. Shells
  subscribe to changes; other programs see a snapshot from when they
  started, unless they ask for updates.
- **Project layers** activate when you move into a project (like direnv),
  only with permission: cloning a repository must not change your
  environment when you enter it.
- **No secrets in the environment.** Secrets come from a secrets
  capability, so they never leak into children by accident.
