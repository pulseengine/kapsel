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
owner) run the same `cosign verify-blob` with the same identity before the asset is uploaded,
so a release whose bundle would not verify here is not published.

## Building and testing it

```sh
scripts/build-check-web.sh                 # writes target/check-web/, prints sizes
node scripts/check-web-smoke.mjs target/check-web/kapsel-check-web
KAPSEL_BIN=target/debug/kapsel node scripts/check-web-smoke.mjs target/check-web/kapsel-check-web
```

The build needs the `wasm32-wasip2` target and Node.js with `npx`; jco is pinned (1.42.0) and
the shim's npm tarball is checked against a pinned sha256. The build fails if
`kapsel-check.js` imports anything outside `./preview2-shim/`, which is what a new WASI import
(for example `wasi:filesystem`) would produce. The smoke test runs `check()` on a plan, a
KS-R001 refusal, a parse error, a profile and invalid profiles; with `KAPSEL_BIN` it also
compares the bundle's `plan` with the native binary on every committed check input.
`cargo test -p kapsel-check-web` and `cargo test -p kapsel-cli --test check_web_agrees` check
the same function natively.

## Imports

`wasm-tools component wit kapsel-check.wasm` lists, for 0.3.1 built with Rust 1.100:

- `wasi:io/poll`, `wasi:io/error`, `wasi:io/streams`
- `wasi:cli/stdout`, `stderr`, `stdin`, `environment`, `exit`, `terminal-input`,
  `terminal-output`, `terminal-stdin`, `terminal-stdout`, `terminal-stderr`
- `wasi:clocks/monotonic-clock`, `wasi:clocks/wall-clock`
- `wasi:random/insecure-seed`

All `@0.2.12`, and all provided by the preview2 shim. The stdio, environment and exit imports
come from Rust's standard library runtime; the clocks from the time budget of the KS-R001
solver (ordeal) and from `std::time`; `insecure-seed` from the standard library's hash map
seed. There is no `wasi:filesystem` or `wasi:sockets` import.

## Sizes

Measured for 0.3.1 (the numbers each build prints):

| File | Raw | gzip -9 |
|---|---|---|
| `kapsel-check.wasm` | 2,058,286 | 592,822 |
| `kapsel-check.core.wasm` | 2,049,728 | 590,296 |
| `kapsel-check-web.tar.gz` | 1,236,364 | (is gzip) |

The tarball size moves by a few bytes between macOS builds (bsdtar keeps file mtimes; GNU tar
in CI writes them as SOURCE_DATE_EPOCH). REQ-KS-028 caps stage 1 at 5 MB compressed.
