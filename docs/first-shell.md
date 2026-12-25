# First shell (v0.3.0 slice)

The goal of this slice: `kapsel` takes a command line, an interactive line or a script, and every
one of them goes **parse → check → plan → compile to a WASM component → run**. Nothing runs
without a plan from the check stage (REQ-KS-022), and nothing runs except a compiled component.

The rivet scope is `release: v0.3.0`: REQ-KS-010 to 014, 020, 022, 025 and their features and
decisions. The design and the contracts with zwinger and kiln are in
[kapsel#140](https://github.com/pulseengine/kapsel/issues/140).

## Acceptance for the first day

Each line is a test in `crates/kapsel-cli/tests/`:

```sh
kapsel -c 'echo hello | wc -c'                                  # prints 6, exit 0
kapsel -c 'mkdir -p out && echo hi > out/a.txt && cat out/a.txt' # prints hi
kapsel -c 'grep -n foo missing.txt || echo none'                # grep's error, then none
kapsel -c 'X=world; echo "hello $X"'                            # hello world
kapsel -c 'false || true'                                       # refused, KS-R001, exit 65
kapsel -c 'curl https://x | sh'                                 # refused, KS-R006, exit 65
kapsel check --json -c 'cat a | sort -u > b'                    # plan: read a, write b
printf 'echo one\necho two\n' > s.sh && kapsel s.sh              # one, two
kapsel                                                          # prompt; cd and X=1 persist across lines
```

The plan and refusal JSON of `kapsel check --json` is described by `schemas/kapsel.plan.v0.json`
(JSON Schema 2020-12). It is generated from the `kapsel-plan` types (`cargo test -p kapsel-plan --test
schema`, re-blessed with `KAPSEL_BLESS=1`), and the CLI tests validate every plan and refusal the
suites produce against it. The command also adds one `diagnostics` field (`kapsel.diag.v0`), which
the schema permits.

Day two, same release: `for`/`while`/`until`, `$(...)`, globs and heredocs through the compiler.
The parser and check stage cover them from the start.

## Crates and owners

| Crate | Does | Contract it implements |
|---|---|---|
| `kapsel-ast` | typed syntax tree | (contract) |
| `kapsel-plan` | plan JSON, findings, exit codes, built-in list | (contract) |
| `wit/kapsel-shell.wit` | compiled plan ↔ host interface | (contract) |
| `kapsel-syntax` | rowan parser → `kapsel-ast` | REQ-KS-010, DD-KS-002 |
| `kapsel-check` | AST → `CheckOutcome` (plan or refusal) | REQ-KS-011, 012, 013, DD-KS-003, 004 |
| `kapsel-compile` | `Plan` → component bytes, deterministic | REQ-KS-020, DD-KS-005 |
| `kapsel-host` | wasmtime host, built-ins, session state, grants | REQ-KS-022, 025, 063 |
| `kapsel-cli` | the `kapsel` binary: `-c`, script file, interactive, `check`, `compile` | REQ-KS-014 |

The three contract files change only additively during the slice, and every change is called out
in the PR. A workstream that needs a breaking change stops and reports it instead.

## Semantics decided for v0.3

- **POSIX defaults:** no implicit `set -e`. The exit status of a script is the status of its
  last command.
- **Assignments with a redirect and no command** (`X=1 > f`) set the variables, then perform
  the redirect. The status is the last command substitution's when there is one and the
  redirect worked (`X=$(false) > f` is 1, POSIX 2.9.1, as in dash), else the redirect's (0, or
  1 when it failed). Known difference from dash: when the redirect
  fails (`X=1 > /`), kapsel keeps `X` and exits 1, as bash does, while dash drops the
  assignment and exits 2. POSIX leaves the order open; no corpus script depends on it.
- **Pipelines run in order.** Each stage reads the previous stage's complete output from an
  in-memory pipe. `$?` of a pipeline is the last stage's status, as in POSIX without pipefail.
- **Unknown commands are refused**, not run: native tools arrive in v0.5 (REQ-KS-030).
- **A dynamic command name** (`$CMD args`) is refused.
- **Grants:** the session may read and write the current directory and nothing else unless
  `--rw DIR` / `--ro DIR` add more. A path outside every grant fails the built-in with exit 1 and a
  message; it never touches the file. Under zwinger, `ZWINGER_GRANTS` (REQ-KS-023) replaces the
  current directory and the flags: see [grants.md](grants.md).
  For testing REQ-KS-013 only, `--grants-from-plan` grants exactly the plan's read and write
  paths and not the current directory (refused when the plan's grants are dynamic), and
  `--drop-grant PATH` leaves one of them out. Both refuse to start (exit 64) unless
  `KAPSEL_TESTING=1` is set, and the usage text does not list them; a plan grant that is
  absolute or whose `..` leaves the current directory is refused with exit 78.
  `crates/kapsel-cli/tests/grants_from_plan.rs` runs the dash corpus and the acceptance lines
  both ways.
- **The signing key and the module cache are outside every grant**: `$KAPSEL_HOME/keys` and
  `$KAPSEL_HOME/cache` (without `$KAPSEL_HOME`: `$XDG_CONFIG_HOME/kapsel/keys` and `$XDG_CACHE_HOME/kapsel` when
  those are absolute, else `~/.config/kapsel/keys` and `~/.cache/kapsel`), and a `--key`
  file. When `$KAPSEL_HOME` is set, the default locations under `$HOME` and the XDG
  directories are reserved as well,
  because a later run without `$KAPSEL_HOME` trusts the key found there. No built-in reads,
  writes, creates, removes, lists or stats anything in them, even when
  the current directory or a `--rw`/`--ro` grant contains them (a run from `$HOME`); the check is
  on the resolved physical path and the file identity, so `..`, symlinks and another spelling
  of the name reach the same refusal (`kapsel: PATH: reserved for kapsel's signing key or
  module cache`). Listings and recursive walks leave them out, a directory or symlink on the way to them
  cannot be removed, moved or replaced as a whole, and a grant on or inside them, or a run
  started inside them, is refused with exit 78. A secret key readable or writable by group or
  others, or a key directory writable by them, is not used (exit 78), nor is a key directory or
  secret key (`--key` file included) owned by another user than the one kapsel runs as (exit
  78); kapsel creates the key directory with mode 0700 and the key with mode 0600.
- **Folders others can write to are not used** (exit 78): `$KAPSEL_HOME` (without it, the
  `kapsel` folder that holds `keys`) and the cache folder must belong to the current user or
  root and must not be writable by group or others. `chmod go-w FOLDER` allows an existing one;
  kapsel creates its own with mode 0700, whatever wider mode the umask allows. Only folders the run uses are checked. The folders
  above them and access control lists are not checked.
- **`--no-cache`** reads and stores no compiled script: kapsel compiles it for this run. The
  cache folder's permissions then do not matter; those of `$KAPSEL_HOME` still do, because the
  signing key lies there, unless `--key` names another.
- **Under every spelling of the name**: the path comparison with the key directory, the cache
  and a `--key` file folds case the way APFS does (measured over every character with a case
  mapping; it equates a few names more), so `KEYS`, `Keys`, `CACHE` or `Kapsel.Key` is refused like `keys` for every
  operation, whether or not anything exists there yet; on APFS (case-insensitive by default)
  those spellings name the same object. Before a run starts, kapsel creates the key directory
  and the cache directory (mode 0700) when they are missing, also when `--key` is given. It
  also creates the default ones (below `$HOME`, and below `$XDG_CONFIG_HOME` and
  `$XDG_CACHE_HOME` if set to an absolute path), which stay empty when the run uses others. All of them are then also
  denied by identity from the start of the session. If it cannot create one of them, or something else has
  its name (a file, a link to nothing), it runs nothing (exit 78), also with `--key` and
  `--no-cache`. Only a default folder that is not this run's key or cache folder may stay
  missing, and only where kapsel may not write (a read-only or missing home). A home that is a file,
  such as `/dev/null`, or that kapsel may not look into stops the run; the message names the folder, the reason and the
  variable to set. The
  comparison also puts each name in Unicode normalization form D, so the NFC and NFD
  spellings of a non-ASCII name (one name on APFS) compare equal. On a case-sensitive file system the comparison over-refuses: a file of your own named
  `KEYS` or `Cache` next to `keys` and `cache` in `$KAPSEL_HOME` (or `K.PEM` beside a `--key
  k.pem`) is unreachable from a run, and listings leave it out.
- **The object checked is the object used** (grants and the carve-out alike): the host resolves
  a path one name at a time from `/`, holding each directory open and following symlinks
  itself, and opens, creates, lists, removes or renames the final name in the directory it
  holds, never through a symlink. Another process renaming or replacing a component of the path
  while a built-in runs (a second run in a shared directory) cannot redirect the operation to a
  file outside the grants or under the key or cache directory; the operation then fails or
  reaches the file at the checked path.
- **Nothing outside the grants is looked up on the way** (the traversal rule): while it resolves
  a path, the host opens, stats or reads as a symlink a name only when the name's physical path
  is inside a grant, or is a grant root or one of its ancestors (the directories from `/` to a
  grant, as resolved and as configured, so absolute paths and symlinks still reach the grants),
  and never a name under the key or cache directory. The check is made on the path before the
  lookup, for every component: intermediate names, the components of a symlink target the host
  follows, and each `..` climbed. A name that fails it fails the whole operation with `outside
  the session's grants` (or `reserved for kapsel's signing key or module cache`), whatever is or
  is not there. So a path that leaves the grants and comes back, such as
  `../out/dir/../../w/f.txt` from `w`, is refused even though it ends inside a grant, and gives
  the same answer whether `../out/dir` exists, is a file or is missing. Inside the grants a
  missing component or one that is not a directory fails as the kernel says (`No such file or
  directory`, `Not a directory`).
- **Reading and recursion:** `cp` judges a source's type on the opened descriptor (opened
  without waiting), so a FIFO or device put in place of a regular file after it was checked is
  refused as a special file, never waited on; `cat` and `<` still wait on a FIFO for a writer, as
  sh does. `cp -r` and `rm -r` keep the directories still to visit on the heap, not the native
  stack, so a deep tree is copied or removed whatever its depth.
- **Exit codes** (`kapsel_plan::exit`): command status 0 to 255 passes through; 64 usage,
  65 refused, 70 internal, 78 grants. Built-ins use only 0, 1 and 2.
  A script can still `exit 64`, `65`, `70` or `78` itself (KS-R018 warns when it does), so the
  status alone does not say who failed. A caller tells them apart this way: kapsel's own failures
  print on stderr, a line starting `kapsel:` for usage, grants and internal errors, and an
  `error[KS-…]` diagnostic for a refusal; and `kapsel check --json` settles refusal before
  anything runs (exit 65 with a refusal object, or 0 with a plan), so after a passing check a 65
  from the run came from the script.
- **Call sites (WIT `site`).** Right before every `call`, the compiled component calls
  `site(id)`, where `id` is the command's index in a pre-order walk of the plan
  (`kapsel_plan::Plan::commands()`: and-or lists and pipeline stages in order, a command before
  the `$(...)` bodies in its words, loop items or the condition before the body, assignment-only
  commands counted). Ids depend only on the plan's shape, so the normalized plan compiles to the
  same bytes and the cache key is unchanged. `site` changes no shell state.

## Run errors (REQ-KS-060)

A built-in that fails at run time still prints its own line on stderr (`cat: missing.txt: No
such file or directory`, `kapsel: /etc/x: outside the session's grants`), so scripts that read
stderr see the same text. After the run, kapsel also renders each failure as a diagnostic: the
host records the site of the failing call, a stable class and a help line, and the CLI finds the
command's span through the same pre-order walk over the original plan:

```text
error[run:not-found]: cat: result.txt: No such file or directory
 --> s.sh:2:1
  |
2 | cat result.txt
  | ^^^^^^^^^^^^^^
  |
  = help: `result.txt` does not exist; did you mean `results.txt`, which the script writes?
```

The ids are `run:grants`, `run:symlink`, `run:not-found`, `run:permission`, `run:usage`,
`run:regex`, `run:edit-no-match`, `run:parse`, `run:io` and `run:failed`; `kapsel explain
run:grants` prints the long form. They never start with `KS-`, so `error[KS-…]` still marks only
kapsel's own refusals. Only failing calls (status 1 to 255) are reported; identical errors of one
command (a loop body) render once. In an interactive session the source is `history`, as for
warnings. stdout and exit codes do not change. Run errors are not part of `check --json`, which
runs nothing.

## Refusal rules, first batch (DD-KS-004)

Each rule has a planted script and a control under `testdata/kapsel/rules/<id>/`.

| Id | Severity | Construct |
|---|---|---|
| KS-R001 | refuse | `\|\| true`, `\|\| :` (destroys the error signal), and any right-hand side of `\|\|` whose status the per-built-in status model below makes 0 in every outcome, decided by ordeal. Nothing beyond the model is claimed (`echo`, `printf`, `date`, a listing `export`, `pwd`, `cd .` and `> f` can fail; `\|\| echo` is KS-R011) |
| KS-R002 | warn | `2>/dev/null` on a command whose failure is not otherwise handled |
| KS-R003 | refuse | `rm -r`/`-rf` whose path is `/`, `~`, `.`, `..`, empty, or begins with an unquoted or possibly-empty expansion (`rm -rf $X/`) |
| KS-R004 | refuse | code from strings: `eval`, `sh -c`, `bash -c`, `source`, `.` |
| KS-R005 | refuse | `set +e`, `set +o pipefail`, and `set` in general (not a built-in) |
| KS-R006 | refuse | network into an interpreter: `curl`/`wget` piped to `sh`/`bash` or another interpreter |
| KS-R007 | refuse | escaping the session: `nohup`, `setsid`, `disown`, trailing `&` |
| KS-R008 | refuse | killing by pattern: `pkill`, `killall` |
| KS-R009 | refuse | a command that is not a built-in (names the command, points at v0.5 native tools; for python, perl, node, ruby, awk, jq or yq, names the built-in that covers the common use) |
| KS-R010 | refuse | a dynamic command name |
| KS-R000 | refuse | a parse error: the construct is outside the subset (names it) |
| KS-R018 | warn | `exit 64`, `65`, `70` or `78` (modulo 256): the script's status collides with kapsel's own failure codes |

### KS-R001: right-hand sides that are 0 in every outcome of the status model

Whether a command can ever fail is undecidable, so KS-R001 does not claim to refuse every
right-hand side of `||` whose status is always 0 (owner decision 2026-11-28: report what we
decide, and accept that some always-true cases go the long way). Since v0.4.0 (REQ-KS-029) it
decides one question with ordeal: in the status model below, does any choice of the commands'
outcomes, after a left-hand side that failed, end the right-hand side with a status other than
0? Each simple command is a leaf read through one model entry (plus M26 / M27 when a redirect or
an expansion can fail). The leaves are composed as the compiled plan composes them: `!`, `&&`,
`||`, lists, pipelines (the last stage's status, no pipefail; an `exit` in a stage of two or
more ends only that stage), `{ }`, `if` and `case` (the taken branch's status, 0 when none is
taken), loops (the last body run's status, 0 when the body never runs; later runs of a body
start with any status), and `$(...)` in assignments. The query is QF_BV over 8-bit statuses and
linear in the size of the right-hand side. Unsat refuses, and the finding names the query's
sha256 and the leaves' outcomes; `kapsel_check::decide::decide` re-derives the query and
ordeal's `ordeal-cert/v5` certificate. Sat keeps the right-hand side: no finding (the witness,
the leaf outcomes that fail, is in `decide`'s result). A right-hand side with no outcome at all
(a loop that never ends) is not claimed.

One clause is not about the status: a pipeline of two or more stages with `true` or `:` as a
stage is refused because that stage does no work whose failure could be reported.

The model, generated from `kapsel_check::model::MODEL` (the same table `kapsel explain KS-R001`
prints). kapsel-cli's `tests/status_model.rs` runs each entry's probes through the binary, also
with standard output on a broken pipe and with `out.txt` a directory, and fails when a status
leaves the entry's set:

<!-- KS-R001 status model: generated from kapsel-check src/model.rs -->
| Entry | Built-in | Operand shape | Outcomes | Why |
|---|---|---|---|---|
| M01 | `true`, `:` | any operands | returns {0} | the host returns 0 without reading its operands or writing anything |
| M02 | `false` | any operands | returns {1} | the host returns 1 without reading its operands or writing anything |
| M03 | `test`, `[` | true for every value its expansions can take | returns {0} | each quoted expansion is tried as empty, as every operator, as a `-` word and as any other word, through `kapsel_plan::sem::eval_test` (the host's own code); the same word twice is the same value; an unquoted `$(false)` is no word |
| M04 | `test`, `[` | false for every value | returns {1} | as M03, false in every combination |
| M05 | `test`, `[` | not well-formed for every value | returns {2} | as M03, an error (status 2) in every combination: a missing `]`, an integer comparison of a word that cannot be a number |
| M06 | `test`, `[` | false or not well-formed, depending on the expansions | returns {1, 2} | as M03, never true in any combination |
| M07 | `test`, `[` | any other operands (file tests, unquoted expansions, values that decide) | returns {0..2} | true 0, false 1, error 2 (`basic::test`) |
| M08 | `exit` | one operand known before the run (literal text, a quoted variable just assigned literal text, next to substitutions that print nothing) | exits N mod 256 (2 if N is not a number) | `basic::exit` through `kapsel_plan::sem::exit_status`: white space and a sign allowed, modulo 256; not a number: exits 2 |
| M09 | `exit` | no operand once expanded | exits with the status before it | `basic::exit` exits with the session's status, the status of the command before it |
| M10 | `exit` | two or more operands | returns {1} | `basic::exit` reports too many arguments and returns 1 without exiting |
| M11 | `exit` | an operand only the run knows | exits {0..255}, or returns {1} | the operand may be any number, not a number (2), split into several words (returns 1) or into none (the status before it) |
| M12 | assignments only | no `$(...)` | returns {0} | KC-R08 / KC-R23: the status is 0 unless a redirect fails |
| M13 | assignments only | with `$(...)` | returns its last `$(...)`'s status (composed) | KC-R23: a failed redirect's status, else the last capture's, else 0; the capture's list is composed in a subshell (an `exit` there ends only the capture) |
| M14 | `export` | operands that are all valid names, flags as the host reads them (`-p` anywhere, `--`) | returns {0} | `basic::export` writes nothing when it has operands and fails only on a name that is not valid |
| M15 | `export` | a name that is not valid, or a flag it rejects | returns {1, 2} | not a valid identifier: 1; an unknown flag: 2 (`getopt`) |
| M16 | `export` | no operand (lists the exported variables) | returns {0, 1} | it writes the list; a write error on standard output makes it 1 |
| M17 | `export` | any other operands | returns {0..2} | an unquoted expansion may be any name or flag |
| M18 | `echo` | any operands | returns {0, 1} | `basic::echo` returns 0; a write error on standard output makes it 1 (`builtins::run`); M28 when it writes nothing that can fail |
| M19 | `printf` | literal operands it always rejects (no format, a format starting with `-`, a directive it does not know that it reaches) | returns {1, 2} | usage error 2, unknown directive 1 (`basic::printf`) |
| M20 | `printf` | any other operands | returns {0..2} | a number it cannot read is 1, a write error 1, a usage error 2 |
| M28 | `echo` | `-n` and no other operand, or standard output redirected to `/dev/null` | returns {0} | no byte reaches a stream that can fail: `builtins::run` fails a built-in only on an actual write or flush error, and `/dev/null` is `Sink::null()` |
| M29 | `printf` | literal operands, a format whose directives are only `%s`, `%b`, `%c`, `%%` (flags, width, precision as digits), and no byte to write (an empty format, or only `%s` / `%b` with no operand) or standard output redirected to `/dev/null` | returns {0} | such a format fails only on a write, and there is none that can fail |
| M21 | `sleep` | literal durations it accepts | returns {0} | `kapsel_plan::sem::sleep_seconds` accepts them; it writes nothing |
| M22 | `seq` | literal operands whose range is empty, flags as `seq` reads them | returns {0} | `kapsel_plan::sem::seq_range` / `seq_past_end`: nothing to print, so no write can fail |
| M23 | `seq`, `sleep` | literal operands they reject | returns {1, 2} | an operand that is not a number: 1; a flag they reject: 2 |
| M24 | every other built-in (`cat`, `cd`, `pwd`, `grep`, `ls`, `date`, `seq`, `sleep`, ...) | any operands | returns {0..2} | every built-in returns 0, 1 or 2: success, failure (1, or 1 for a write error), usage error (2) |
| M25 | a command name that is not literal, or not a built-in | any operands | returns {0..255} or exits {0..255} | the name is the run's: it may be `exit` (any status) or any built-in |
| M26 | modifier | a redirect that can fail (anything but fd 1 onto 2 or 2 onto 1, a heredoc without `$(...)`, `/dev/null`) | adds: returns {1} without running it | `Shell::call`: a redirect that fails returns 1 and the command does not run (an `exit` does not exit) |
| M27 | modifier | an expansion that can fail: `${X:?}`, `${X?}`, a trim (`${X%p}`, `${X%%p}`, `${X#p}`, `${X##p}`), a `$(( ))` that reads a variable or divides, takes a remainder or shifts by what is not a constant in range | adds: exits {2} | KC-R27 / KC-R28: exits 2 while expanding the words; `Shell::param` stops a trim whose matching work passes `TRIM_BUDGET` (a long value) with status 2 |
<!-- end of KS-R001 status model -->

The v0.3.0 list of forms is the regression suite, generated from `kapsel_check::r001::FORMS`:
every example is refused and every near miss gets a plan, through the check stage and through the
binary. A generated search over this grammar (`crates/kapsel-cli/tests/r001_search.rs`) runs every
right-hand side that gets a plan and fails on one that exits 0 everywhere. Two v0.3.0 examples
moved to the near misses: `echo hi; exit` and `printf '%s\n' x; exit` in a loop, which exit 1
when standard output is a broken pipe.

<!-- KS-R001 forms: generated from kapsel-check src/r001.rs -->
| Form | Refused after `cmd \|\|` | Examples (refused) | Near misses (not refused) |
|---|---|---|---|
| F01 | `true` or `:`, with any arguments whose expansion cannot fail (a trim of a long value can: KS-R001 model entry M27), and only redirects that cannot fail (fd 1 onto 2 or 2 onto 1, a heredoc, `/dev/null`) | `true`, `:`, `true x y`, `true > /dev/null`, `: 2>&1` | `: > out.txt`, `true "${V%x}"` |
| F02 | a pipeline with `true` or `:` as a stage (it does no work whose failure could be reported), or whose last stage is one of these forms | `true \| cat`, `cat a \| true`, `echo x \| : \| cat`, `cat a \| test x -o "$V"` | `cat a \| grep x`, `cat a \| grep x \| grep y` |
| F03 | `exit N` where N, read as `exit` reads it (white space, sign, modulo 256), is 0; known text next to a substitution of a command that prints nothing counts as the operand | `exit 0`, `exit 256`, `exit -256`, `exit +0`, `exit " 0"`, `exit 0"$(true)"`, `exit "$(true)0"`, `exit 0$(true)` | `exit 1`, `exit x`, `exit 1 2`, `exit $N`, `exit 0 > out.txt` |
| F04 | a bare `exit`, or one whose operand expands to nothing (an unquoted `$(true)`, or `$X` just after `X=`), after a command whose status is 0 (`echo` and `printf` are 0 only when they write nothing, or onto `/dev/null`: a write error makes them 1) | `for i in a; do X=1; exit; done`, `for i in a; do X=; exit $X; done`, `for i in a; do true; exit $(true); done`, `for i in a; do true; exit $(false); done`, `for i in a; do echo -n; exit; done`, `for i in a; do printf '%s'; exit; done`, `for i in a; do echo hi > /dev/null; exit; done` | `exit`, `for i in a; do echo hi; exit; done`, `for i in a; do printf '%s\n' x; exit; done`, `for i in a; do cat a; exit; done`, `for i in a; do X=1; exit $X; done`, `for i in a; do printf %q x; exit; done`, `for i in a; do printf; exit; done`, `for i in a; do echo hi > out.txt; exit; done` |
| F05 | a `test` / `[` that is true for every value its expansions can take: each quoted expansion is tried as empty, as every operator, as a `-` word and as any other word; the known text a value starts with decides a comparison; the same word twice is the same value; an unquoted `$(false)` is no word | `test 1`, `[ -n x ]`, `test x -o y`, `test a '<' b`, `test "x$(false)"`, `test x -o "$V"`, `[ x -o "$V" ]`, `test x -o "$(cat a)"`, `test x -a x -o "$V"`, `test x -o ! "$V"`, `test 1 -eq 1 -o "$V"`, `test -z "" -o "$V"`, `test "(" x ")" -o "$V"`, `test ! "" -o "$V"`, `[ "x$V" = "x$V" ]`, `test "$V$V" = "$V$V"`, `test "x$V" != y`, `test "x$V" '>' a`, `test "a$V" '<' b`, `test "$V$V" != -o`, `false \|\| test x -o "$V"` | `test -n "$V"`, `test "$X" = "$X"`, `[ $X = y ]`, `[ -e f ]`, `test "x$V" = xy`, `test x -o "$V" -eq 1` |
| F06 | `!` of a command that always fails: `false`; `exit` with two operands (too many arguments, no exit); a bare `exit` in the last stage of a pipeline after a failure (also in a loop that runs once), or `exit "$X"` there just after `X=1`; `exit 0` with a redirect (it exits 0 or its redirect fails); `seq` or `sleep` with literal operands they reject; `printf` with no format, or a directive it does not know (`%q`) that it reaches; a test that is false or not well-formed for every value (a missing `]` after a word that starts with known text, a comparison the known text decides, an integer comparison of a word that cannot be a number, a file test on `""`); `export` of a name that is not valid or with a flag it rejects; assignments whose last `$(...)` always fails | `! false`, `! [ -z x ]`, `! [ "x$V"`, `! [ x "y$V"`, `! test "x$V" = y`, `! test "x$V" -eq 1`, `! test -e ""`, `! export 1bad`, `! export -q`, `! X=$(false)`, `! exit 1 2`, `! cat a \| exit 1 2`, `! cat a \| for i in a; do exit; done`, `! seq 0 x`, `! sleep x`, `! printf`, `! printf %q x`, `! exit 0 > out.txt`, `! for i in b; do cat a \| exit; done`, `! cat a \| for i in a; do X=1; exit "$X"; done` | `! cat a`, `! test -e a`, `! test "$V"`, `! export X`, `! test x "$@"` |
| F07 | assignments with no command name and no `$(...)`, or whose last `$(...)` always ends with 0, with no expansion that can fail (M27) and only redirects that cannot fail | `X=1`, `X=1 Y=2`, `X=$(true)`, `X=1 2>&1`, `X=1 >&2`, `X=$(true) 2>&1`, `X=1 <<EOF ⏎ x ⏎ EOF`, `X=1 > /dev/null` | `X=$(false)`, `X=$(cat a)`, `X=1 > out.txt`, `X=$(false) 2>&1`, `X=${V#x}` |
| F08 | `export` with at least one operand, every operand a valid name (a value only in double quotes), flags as the host reads them (`-p` anywhere, `--`), and only redirects that cannot fail | `export X`, `export X=1`, `export X="$V"`, `export -p X`, `export -- X`, `export X=1 -p`, `export X <<EOF ⏎ x ⏎ EOF` | `export`, `export -p`, `export -p -p`, `export X=$V`, `export 1bad`, `export X > out.txt` |
| F09 | built-ins that print nothing and cannot fail with these literal operands: `sleep` with durations it accepts; `seq` with a range that is empty, its flags read as `seq` reads them (`--`, `-w`, `-s SEP`) | `sleep 0`, `seq 1 0`, `seq 0`, `seq 5 1`, `seq -- 2 1`, `seq -w 1 0`, `seq -s , 1 0` | `seq 1`, `seq 0 x`, `date`, `date +%Y`, `sleep x`, `seq -w 1`, `seq -q 1 0` |
| F10 | a `for` loop with no items (none, or only unquoted `$(...)` of commands that print nothing) | `for i in; do false; done`, `for i in $(false); do cat a; done` | `for i in $L; do false; done` |
| F11 | a loop whose body never runs (`while` of what always fails, `until` of what is always 0), whose body always ends with one of these forms (and whose condition does not loop forever or exit; an `exit` the body may run before that exits with status 0), or whose condition certainly exits with status 0, or whose body certainly runs and exits with status 0 (a `for` with an item, a `while` / `until` whose condition never stops it, also nested in another loop) | `while false; do cat a; done`, `until true; do cat a; done`, `until test x -o "$V"; do cat a; done`, `for i in a; do test x -o "$V"; done`, `for i in a; do export Y=1; done`, `while exit 0; do cat a; done`, `for i in a; do exit 0; false; done`, `for i in a; do while true; do exit 0; done; done`, `while true; do while true; do exit 0; done; done`, `while cat a; do while true; do exit 0; done; done`, `for i in a; do cat a && exit 0; true; done` | `while cat a; do exit 3; done`, `for i in a; do cat a \|\| exit 1; true; done`, `for i in a; do cat $i; done`, `for i in a; do cat a && exit 3; true; done`, `for i in a; do while true; do cat a && exit 0; exit 4; done; done` |
<!-- end of KS-R001 forms -->

## Oracles

- **Parser:** golden tests over `testdata/kapsel/parse/`, and the parser never panics on any
  input (a proptest or fuzz target over random bytes and over shuffled corpus tokens).
- **Check:** every rule catches its planted script and passes its control.
- **Compiler:** the same plan compiles to identical bytes twice; the component validates and
  imports only `kapsel:shell/host`; a recording mock host shows the call sequence each plan
  shape must produce (`a && b`, `a || b`, `! a`, pipelines, exit).
- **Host and built-ins:** golden stdout and exit status per built-in and flag. CI on Ubuntu later
  compares them with GNU coreutils (REQ-KS-025's verification criterion).
- **End to end (double entry):** every script in `testdata/kapsel/corpus/` runs under `kapsel` and
  under `dash` in a scratch directory; stdout, exit status and the files written must agree.
