# Grants under zwinger (v0.4.0)

REQ-KS-023, DD-KS-007. Run by [zwinger](https://github.com/pulseengine/zwinger), kapsel takes
the paths it may touch from the plan zwinger enforces, passed in one environment variable:

```json
{"schema":"zwinger.grants.v1","read":["/usr","/home/me/repo"],"write":["/home/me/repo/target"],
 "deny_read":["/home/me/repo/.env"],"deny_write":[],"noexec":[],"exec":[]}
```

Run standalone, kapsel keeps v0.3's grants: the current directory read-write, plus `--rw DIR`
and `--ro DIR` ([first-shell.md](first-shell.md), "Grants").

## When kapsel is under zwinger

Strict mode is on when `ZWINGER_PROFILE` or `ZWINGER_GRANTS` is in the environment, whatever
its value (empty included). zwinger sets both. Then:

- The grants are `ZWINGER_GRANTS` and nothing else. Each `read` entry is a read-only grant of
  that exact path (and everything under it), each `write` entry a read-write one: identity
  grants, `PATH::PATH`, so the paths an agent types are the paths on disk. An entry may be a
  file or a directory; the host resolves it physically when the session starts.
- The current directory is not granted unless the plan names it. A session started in an
  ungranted directory runs there, and a relative path in it is refused like any other path
  outside the grants.
- `--rw` and `--ro` are refused with a usage message (exit 64), and so are the test-only
  `--grants-from-plan` and `--drop-grant`, even with `KAPSEL_TESTING=1`.
- The CLI passes the grant source to the host (`GrantSet::source`), so the help line of a path
  outside the grants (`run:grants`) says the path is outside ZWINGER_GRANTS and that the
  zwinger profile decides the grants, instead of suggesting `--rw DIR` / `--ro DIR` as it does
  standalone.

## What exits 78

kapsel exits 78, prints `kapsel: ZWINGER_GRANTS: <reason>` and runs, checks and compiles
nothing when, in strict mode, `ZWINGER_GRANTS` is:

- not set (only `ZWINGER_PROFILE` is), empty or only white space, or not valid UTF-8;
- not JSON, or not a JSON object;
- missing `schema`, or of a schema other than `zwinger.grants.v1`;
- missing one of `read`, `write`, `deny_read`, `deny_write`, `noexec`, `exec`, or holding
  another key, or one key twice (serde's derived deserializer refuses a repeated field, so the
  two copies cannot disagree silently);
- holding an entry that is not a string, or not an absolute path, or one with a `.` or `..`
  component, an empty component (`//`) or a trailing `/` (other than `/` itself), judged on
  the string as written: zwinger writes resolved paths, so such an entry did not come from it;
- holding a non-empty `exec`: kapsel runs no native tools before v0.5 (REQ-KS-030), so it cannot
  honour an exec allowlist.

A valid plan can still exit 78 when the host refuses a grant at session start: a grant on or
inside kapsel's key or cache directory, as standalone.

`kapsel explain run:grants` describes both modes.

## deny_read, deny_write, noexec

- A path under a `deny_read` entry is not read, also inside a write grant; a `read` entry
  inside a `deny_read` entry is zwinger's stated exception (one public key in a secrets
  directory) and is readable. Writes under `deny_read` are refused whatever the grants say,
  the exception included. A path under `deny_write` is not written. Both fail the
  built-in with status 1 (`kapsel: PATH: denied by ZWINGER_GRANTS (deny_read)`, run error
  `run:grants`). Like the key and cache carve-out, nothing under a `deny_read` path is looked
  up on the way to another path, listings and recursive walks (`ls`, `grep -r`, `cp -r`) leave
  `deny_read` entries out, and a directory on the way to a denied path is not removed, moved
  or replaced as a whole (`holds a path ZWINGER_GRANTS denies`).
- This is a usability pre-check. The kernel sandbox zwinger sets up enforces the same plan.
  Like the key and cache carve-out, the deny lists are matched by path and by file identity:
  by the resolved physical path, case-folded and in Unicode normalization form D, so a deny
  path that does not exist yet is refused under every spelling APFS treats as one name; and
  by the device and inode of each deny path that exists, compared with the object itself and
  with each directory held on the way to it. Removing, moving or replacing a deny path, or a
  directory or symlink on the way to one (by path or identity), is refused. Identity matching
  covers the deny entries themselves and the directories on the way to them, so another name
  (a hard link) for a deny entry that is a file is refused; it does not cover the files inside
  a denied directory, for which the kernel sandbox is the enforcement.
- `noexec` is accepted and not mapped to anything: kapsel executes no file (every command is a
  built-in run by the host), so there is nothing for it to stop. When native tools arrive
  (v0.5), `exec` and `noexec` decide what may run.

## The modes

- `-c`, a script file and the prompt take the same grants. The prompt's completion offers a
  name only when the host would list it: inside the grants, and not a denied path or inside
  one (by path or identity), as listings judge their entries.
- `check` and `compile` run nothing and touch no file of the user's through the host, but they
  validate `ZWINGER_GRANTS` too and refuse the grant flags: one rule for every mode, so a broken
  plan is found by the first command, whichever it is, and nothing is compiled or written
  under a plan kapsel would refuse to run.
- `explain` reads no grants and works whatever the environment.
- The script FILE (run, `check`, `compile`) and `compile -o OUT.wasm` are opened by kapsel itself
  under the name given, not by a built-in, so the grants above do not judge them; the kernel
  sandbox does. `kapsel check FILE` (and a refused run) prints source lines in its
  diagnostics, so a script file's contents are shown whenever the kernel allows kapsel to read
  the file, whatever ZWINGER_GRANTS says about it.

## What kapsel does not defend against

A forged `ZWINGER_GRANTS`, set by someone who controls kapsel's environment, is out of kapsel's
reach: it is information about the sandbox, not the sandbox. The kernel domain zwinger
confines the session in bounds whatever the variable says (zwinger SSC-ZW-13), so a forged plan
can only make kapsel refuse more or try paths the kernel then refuses. kapsel builds no
mitigation for it.
