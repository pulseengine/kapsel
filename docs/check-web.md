# kapsel-check-web: the check stage in the browser

Stage 1 of the browser playground (REQ-KS-067, part of REQ-KS-028; kapsel#185). A page
types a command and shows its plan, its grants and any refusal, using kapsel's own parser
and check stage compiled to WebAssembly. Nothing runs: stage 2, which runs commands, waits
for REQ-KS-024.

## The release asset

Each release from the first one that carries it attaches:

| Asset | What it is |
|---|---|
| `kapsel-check-web.tar.gz` | the bundle |
| `kapsel-check-web.tar.gz.sha256` | its sha256, in `sha256sum` format |
| `kapsel-check-web.tar.gz.sigstore.json` | keyless cosign bundle, signed by `release.yml` at the release tag |

The tarball is also listed in the signed `SHA256SUMS.txt`. Its files sit at the root of the
archive:

| File | |
|---|---|
| `kapsel-check.wasm` | the wasm32-wasip2 component, world `check-web` ([wit/kapsel-check-web.wit](../wit/kapsel-check-web.wit)) |
| `kapsel-check.js` | the ES module jco transpiled from it |
| `kapsel-check.core.wasm` | its core module, fetched by `kapsel-check.js` relative to its own URL |
| `kapsel-check.d.ts`, `interfaces/` | jco's types |
| `index.d.ts` | the API with the result type |
| `preview2-shim/` | the WASI imports: the browser build of `@bytecodealliance/preview2-shim` 0.31.1 (`cli`, `clocks`, `io`, `random` and the modules they import), with its LICENSE and a SOURCE line |
| `VERSION` | the kapsel version |

`kapsel-check.js` imports only `./preview2-shim/*.js`. The bundle loads nothing from a CDN or
any other origin, so it can be served from one directory as it is.

## API

```js
import { check } from "./kapsel-check.js";

const r = JSON.parse(check("cat x || true"));
// r.outcome === "refused", r.findings[0].rule === "KS-R001"

const g = JSON.parse(check("echo hi > out.txt", JSON.stringify({
  schema: "zwinger.grants.v1", read: ["/usr"], write: ["/w"],
  deny_read: [], deny_write: [], noexec: [], exec: [],
})));
```

`check(command: string, grants?: string): string`

- `command` is the shell text, checked as `kapsel check -c COMMAND` checks it (the
  diagnostics name the source `-c`).
- `grants`, when given, is a JSON `zwinger.grants.v1` profile. It is read by the parser
  `kapsel` uses for `ZWINGER_GRANTS` (`kapsel_plan::zwinger::parse`), so the same profiles
  are refused with the same text. When it is omitted, the standalone grants apply: the
  current directory.
- The call runs nothing and touches no file. The component has no `wasi:filesystem` import
  (see "Imports" below).
- The module's top-level code fetches `kapsel-check.core.wasm` once, when the module is
  imported. A page that loads the bundle after the first interaction imports it then.

### Serving it

Serve `.wasm` files as `Content-Type: application/wasm`. In a browser, `kapsel-check.js`
loads the core module with `WebAssembly.compileStreaming(fetch(url))`, and
`compileStreaming` rejects a response with any other MIME type, so the module import would
fail. `.js` files must be served as JavaScript (`text/javascript`), as for any ES module.

### Call it from a Web Worker

`check()` is synchronous and has no time limit. The KS-R001 decision runs ordeal's solver
with no bound (`kapsel-check/src/decide.rs` calls `ordeal::smtlib::solve_str_with_term`,
which runs `Solver::check_with_term`, which runs `solve_core(Bound::None)`; ordeal 0.38.1).
A large or adversarial command can therefore keep
the calling thread busy for as long as the solver needs. The result never depends on engine
speed or on a clock: no deadline or budget exists on this path. The site should import the
bundle inside a Web Worker and call `check()` there, so the page stays responsive. To stop a
check that runs too long, terminate the worker.

### After a trap

A trap is a panic inside the component (a kapsel bug), or the engine running out of memory
or stack. When one happens, that call throws (`RuntimeError: wasm trap: ...`), and the
panic message goes to `console.error` through the shim's stderr. From then on, every call on
the same instance throws `RuntimeError: wasm trap: cannot enter component instance`. The
module instance cannot be used again, so reload on trap:
terminate the worker and start a new one. In a page, import the module again under a new
URL, for example with a query string. The new instance works. The smoke test checks this
behaviour with a test build that traps on a planted command (`CHECK_WEB_FEATURES=test-trap`,
`CHECK_WEB_TRAP=1`, see below); the release bundle has no planted trap.

## Result: `kapsel.check-web.v1`

```json
{
  "schema": "kapsel.check-web.v1",
  "outcome": "plan | refused | error",
  "plan": { "...": "the object kapsel check --json prints" },
  "grants": {"source": "standalone | zwinger", "read": [], "write": [],
             "deny_read": [], "deny_write": [], "noexec": []},
  "findings": [{"rule": "KS-R001", "severity": "refuse | warn", "message": "...",
                "line": 1, "col": 7, "help": "..."}],
  "diagnostics": "error[KS-R001]: ...\n"
}
```

| Field | |
|---|---|
| `outcome` | `plan`: the command was planned (warnings may be present). `refused`: the check stage refused it; a parse error is a refusal with rule KS-R000, as in the CLI. `error`: the grants profile could not be read; nothing was checked. |
| `plan` | the exact object `kapsel check --json -c COMMAND` prints for this command at the same commit: the plan (`kapsel.plan.v0`) or the refusal, with its `diagnostics` (`kapsel.diag.v0`). Present for `plan` and `refused`. |
| `grants` | the grants the check ran under: the profile's paths with `source: "zwinger"`, or `source: "standalone"` with `.` read and write. Present for `plan` and `refused`. The grants do not change the plan. |
| `findings` | the refusal's findings or the plan's warnings, in span order. `line` and `col` are 1-based, `col` in characters, at the start of the span. `help` is omitted when the finding has none. Empty for `error`. |
| `diagnostics` | kapsel's rustc-style rendering of the findings, without ANSI colour (`""` for a plan without warnings). For `error`, kapsel's grants message: ``kapsel: grants: <reason>`` and ``kapsel: nothing was checked; see `kapsel explain run:grants` ``, with control characters escaped. |

The full TypeScript type is in `index.d.ts`.

## Verifying the asset (for the site's deploy)

Download the three assets from the pinned tag, then:

```sh
TAG=v0.5.0   # the pinned kapsel tag
gh release download "$TAG" --repo pulseengine/kapsel \
  -p kapsel-check-web.tar.gz -p kapsel-check-web.tar.gz.sha256 \
  -p kapsel-check-web.tar.gz.sigstore.json

cosign verify-blob \
  --bundle kapsel-check-web.tar.gz.sigstore.json \
  --certificate-identity-regexp '^https://github\.com/pulseengine/kapsel/\.github/workflows/release\.yml@refs/tags/v' \
  --certificate-oidc-issuer https://token.actions.githubusercontent.com \
  kapsel-check-web.tar.gz

sha256sum -c kapsel-check-web.tar.gz.sha256      # macOS: shasum -a 256 -c

mkdir -p site/kapsel/playground
tar xzf kapsel-check-web.tar.gz -C site/kapsel/playground
```

Both commands must exit 0 before the tarball is served. The release steps in
[check-web-release.patch](check-web-release.patch) (to be applied to `release.yml` by the
owner) build the bundle only on a `v*` tag ref. They build it in a job without a signing
token, and the signing job runs the same `cosign verify-blob` with the same identity before
anything is pushed or uploaded. A release whose bundle would not verify here is therefore not
published.

## Building and testing it

```sh
scripts/build-check-web.sh                 # writes target/check-web/, prints sizes
node scripts/check-web-smoke.mjs target/check-web/kapsel-check-web
KAPSEL_BIN=target/debug/kapsel node scripts/check-web-smoke.mjs target/check-web/kapsel-check-web

# the trap case, on a test build
CARGO_TARGET_DIR=target/trap-build CHECK_WEB_FEATURES=test-trap \
  scripts/build-check-web.sh target/check-web-trap
CHECK_WEB_TRAP=1 node scripts/check-web-smoke.mjs target/check-web-trap/kapsel-check-web
```

- **Requirements:** the `wasm32-wasip2` target, plus Node.js with npm.
- **Pinned tools:** `@bytecodealliance/jco-transpile` 0.24.0 and preview2-shim 0.31.1 come
  from `scripts/check-web/package-lock.json`, which pins the whole npm tree (versions and
  sha512 integrity). jco-transpile is the library behind `jco transpile`, the version jco
  1.42.0 uses. `scripts/check-web/transpile.mjs` calls it with the options the CLI sets, and
  its output is byte-identical to `jco transpile` (all 19 files compared). The jco CLI is not
  installed, because its tree (componentize-js, rolldown, weval with a vulnerable `tar`) is
  not needed. The lockfile has 33 packages, most of them platform bindings.
- **Install:** the build installs that tree with `npm ci --ignore-scripts`. No package in the
  tree declares an install script.
- **Scan:** `trivy fs --severity HIGH,CRITICAL scripts/check-web` (trivy 0.70.0) finds
  nothing.
- **Import check:** `scripts/check-web/check-imports.mjs` holds every module load in the
  bundle to an allowlist: static `import ... from`, `import "x"`, `export ... from` and
  dynamic `import(...)`.
  - `kapsel-check.js` may import only `./preview2-shim/{cli,clocks,io,random}.js`. It may
    make one dynamic import, exactly `import("node:fs/promises")`: jco's Node.js branch
    for reading the core wasm. That branch is taken only when
    `globalThis.process.versions.node` is set, so a browser fetches instead.
  - Shim modules may import only shim files shipped next to them.
  - Anything else fails the build, including a new WASI import, which jco maps to an
    unmapped shim module.
  - Each build also runs a planted case: the bundle with jco's dynamic import rewritten to
    another URL must fail the check.
- **Smoke test:** runs `check()` on a plan, a KS-R001 refusal, a parse error, a profile and
  invalid profiles.
  - With `KAPSEL_BIN` set, it also compares the bundle's `plan` with the native binary on
    every committed check input.
  - On a release build, it checks that the trap command does not trap.
- **Native tests:** `cargo test -p kapsel-check-web` and
  `cargo test -p kapsel-cli --test check_web_agrees` check the same function natively.

## Imports

`wasm-tools component wit kapsel-check.wasm` lists, for 0.3.1 built with Rust 1.100:

- `wasi:io/poll`, `wasi:io/error`, `wasi:io/streams`
- `wasi:cli/stdout`, `stderr`, `stdin`, `environment`, `exit`, `terminal-input`,
  `terminal-output`, `terminal-stdin`, `terminal-stdout`, `terminal-stderr`
- `wasi:clocks/monotonic-clock`, `wasi:clocks/wall-clock`
- `wasi:random/insecure-seed`

All are `@0.2.12`, and the preview2 shim provides all of them. There is no
`wasi:filesystem` or `wasi:sockets` import. The callers below come from the core module's
name section (`wasm-tools print kapsel-check.core.wasm`).

- **stdio, environment, exit and the terminal interfaces:** Rust's standard library runtime
  for wasm32-wasip2 (wasi-libc), which the component links like any wasip2 program. The
  only stdout or stderr output is a panic message.
- **`wasi:clocks/monotonic-clock` `now` and `wasi:clocks/wall-clock` `now`:** wasi-libc's
  `__clock_gettime`, which serves every clock id. That function is reached from
  `std::time::Instant::now` and from wasi-libc's `__timedwait` (lock waits).
  - `Instant::now` is linked through ordeal's `SatSolver::run`, which checks a deadline
    when it is given one.
  - On the check path no deadline is given (`Bound::None`), so the clock is linked but not
    read.
  - The library is single-threaded, so the lock wait is never taken.
- **`monotonic-clock` `subscribe-duration`:** wasi-libc's `__wasilibc_pollable_block_on`,
  used by its stream writes.
- **`wasi:random/insecure-seed`:** the seed the standard library's `HashMap` uses (in
  kapsel-syntax's lowering and in ordeal). Every native run and every instance draws its own
  seed. Even so, the bundle's plan JSON was equal to the native binary's on all 267
  committed check inputs (`check-web-smoke.mjs` with `KAPSEL_BIN`).

## Sizes

Measured for 0.3.1 (the numbers each build prints):

| File | Raw | gzip -9 |
|---|---|---|
| `kapsel-check.wasm` | 2,058,282 | 592,818 |
| `kapsel-check.core.wasm` | 2,049,724 | 590,293 |
| `kapsel-check-web.tar.gz` | 1,236,407 | (is gzip) |

The tarball size moves by a few bytes between macOS builds (bsdtar keeps file mtimes; GNU tar
in CI writes them as SOURCE_DATE_EPOCH). REQ-KS-028 caps stage 1 at 5 MB compressed.
