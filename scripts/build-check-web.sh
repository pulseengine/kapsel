#!/usr/bin/env bash
# Build kapsel-check-web.tar.gz, the browser bundle of kapsel's check stage
# (REQ-KS-067, kapsel#185, docs/check-web.md):
#   scripts/build-check-web.sh [OUT_DIR]        (default: target/check-web)
#
# Needs cargo with the wasm32-wasip2 target, node and npm (the versions are
# those of the caller; CI pins Node.js through setup-node). Writes
#   OUT_DIR/kapsel-check-web/      the bundle's files, as the tarball holds them
#   OUT_DIR/kapsel-check-web.tar.gz
# and prints the raw and gzip sizes of the component, the core wasm and the
# tarball. Set CHECK_WEB_SKIP_CARGO=1 to package an already built component.
#
# The tarball holds, at its root:
#   kapsel-check.wasm          the wasm32-wasip2 component (world check-web)
#   kapsel-check.js            jco's ES module: export check(command, grants?)
#   kapsel-check.core.wasm     its core module
#   kapsel-check.d.ts, interfaces/   jco's types
#   index.d.ts                 the API with the kapsel.check-web.v1 result type
#   preview2-shim/             the WASI imports, from the browser build of
#                              @bytecodealliance/preview2-shim (pinned by
#                              scripts/check-web/package-lock.json)
#   VERSION                    the kapsel version
# Nothing is loaded from elsewhere: kapsel-check.js imports ./preview2-shim/
# by relative path, and scripts/check-web/check-imports.mjs holds every module
# load to an allowlist.
set -euo pipefail

# jco-transpile (the library behind `jco transpile`, the version jco 1.42.0
# uses) and preview2-shim come from scripts/check-web/package-lock.json, which
# pins the whole npm tree (versions and sha512 integrity). `npm ci
# --ignore-scripts` installs exactly that tree and runs no package's install
# script; none declares one. The jco CLI is not installed: its tree
# (componentize-js, rolldown, weval and its tar) is not needed to transpile.
JCO_TRANSPILE_VERSION=0.24.0
SHIM_VERSION=0.31.1
# The shim modules the component's imports reach (wasi:cli, clocks, io,
# random) and the modules they import.
SHIM_FILES="cli.js clocks.js io.js random.js common.js environment.js config.js"

root=$(cd "$(dirname "$0")/.." && pwd)
tools="$root/scripts/check-web"
out=${1:-$root/target/check-web}
mkdir -p "$out"
out=$(cd "$out" && pwd)
stage="$out/kapsel-check-web"
tarball="$out/kapsel-check-web.tar.gz"
target_dir=${CARGO_TARGET_DIR:-$root/target}

if [ "${CHECK_WEB_SKIP_CARGO:-}" != 1 ]; then
  # CHECK_WEB_FEATURES is for test builds only (test-trap); the release
  # workflow never sets it.
  (cd "$root" && cargo build --locked --release --target wasm32-wasip2 -p kapsel-check-web \
    ${CHECK_WEB_FEATURES:+--features "$CHECK_WEB_FEATURES"})
fi
wasm="$target_dir/wasm32-wasip2/release/kapsel_check_web.wasm"
[ -f "$wasm" ] || { echo "build-check-web: $wasm is missing" >&2; exit 1; }

(cd "$tools" && npm ci --ignore-scripts --no-audit --no-fund --silent)
shim="$tools/node_modules/@bytecodealliance/preview2-shim"
[ "$(node -p "require('$tools/node_modules/@bytecodealliance/jco-transpile/package.json').version")" = "$JCO_TRANSPILE_VERSION" ] \
  || { echo "build-check-web: jco-transpile is not $JCO_TRANSPILE_VERSION" >&2; exit 1; }
[ "$(node -p "require('$shim/package.json').version")" = "$SHIM_VERSION" ] \
  || { echo "build-check-web: preview2-shim is not $SHIM_VERSION" >&2; exit 1; }

rm -rf "$stage" "$tarball"
mkdir -p "$stage"
cp "$wasm" "$stage/kapsel-check.wasm"

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
(cd "$work" && node "$tools/transpile.mjs" "$stage/kapsel-check.wasm" "$stage" >/dev/null)

mkdir -p "$stage/preview2-shim"
for f in $SHIM_FILES; do
  cp "$shim/dist/browser/$f" "$stage/preview2-shim/$f"
done
cp "$shim/LICENSE" "$stage/preview2-shim/LICENSE"
echo "@bytecodealliance/preview2-shim $SHIM_VERSION (dist/browser), pinned by scripts/check-web/package-lock.json" \
  > "$stage/preview2-shim/SOURCE"

# Every module load (static, export-from, dynamic) must be on the allowlist
# of check-imports.mjs, so the bundle loads nothing from elsewhere and a new
# WASI import (which jco would map to an unmapped shim module) fails here.
node "$tools/check-imports.mjs" "$stage"
# Planted case: the same bundle with jco's dynamic import rewritten to
# another target must fail the check, or the check is not working.
cp -R "$stage" "$work/planted"
sed 's#import("node:fs/promises")#import("https://example.invalid/fs.js")#' \
  "$stage/kapsel-check.js" > "$work/planted/kapsel-check.js"
if cmp -s "$stage/kapsel-check.js" "$work/planted/kapsel-check.js"; then
  echo "build-check-web: planted case: jco's dynamic import was not found to rewrite" >&2
  exit 1
fi
if node "$tools/check-imports.mjs" "$work/planted" 2>/dev/null; then
  echo "build-check-web: planted case: a rewritten dynamic import passed the import check" >&2
  exit 1
fi
echo "check-imports: planted rewritten dynamic import fails, as it must"

version=$(sed -n '/^\[workspace.package\]/,/^\[/s/^version = "\(.*\)"/\1/p' "$root/Cargo.toml")
[ -n "$version" ] || { echo "build-check-web: no workspace version" >&2; exit 1; }
echo "$version" > "$stage/VERSION"

cat > "$stage/index.d.ts" <<'EOF'
// kapsel-check-web: kapsel's check stage in the browser (docs/check-web.md).
//
//   import { check } from "./kapsel-check.js";
//   const r: CheckWebResult = JSON.parse(check("cat x || true"));
//
// check() runs nothing and touches no file. It is synchronous and has no time
// limit: call it in a Web Worker. After a trap (a thrown RuntimeError) the
// instance cannot be used again: start a new worker. Serve .wasm as
// application/wasm.

/** One finding, in span order. `line` and `col` are 1-based (col in characters). */
export interface CheckWebFinding {
  rule: string;
  severity: "refuse" | "warn";
  message: string;
  line: number;
  col: number;
  help?: string;
}

/** The grants the check reports: the zwinger.grants.v1 profile, or the current directory. */
export interface CheckWebGrants {
  source: "zwinger" | "standalone";
  read: string[];
  write: string[];
  deny_read: string[];
  deny_write: string[];
  noexec: string[];
}

/** JSON.parse(check(...)). */
export interface CheckWebResult {
  schema: "kapsel.check-web.v1";
  outcome: "plan" | "refused" | "error";
  /** The object `kapsel check --json -c COMMAND` prints; absent when outcome is "error". */
  plan?: Record<string, unknown>;
  /** Absent when outcome is "error". */
  grants?: CheckWebGrants;
  findings: CheckWebFinding[];
  /** kapsel's rendered rustc-style text, without ANSI colour; "" for a plan without warnings. */
  diagnostics: string;
}

/**
 * Parses and checks `command`. `grants` is a JSON zwinger.grants.v1 profile;
 * omitted, the standalone grants apply (the current directory). Returns the
 * CheckWebResult as a JSON string.
 */
export declare function check(command: string, grants?: string): string;
EOF

# A tarball of the stage directory's contents, files in name order with
# fixed owner and mode where the tar supports it.
if tar --version 2>/dev/null | grep -q 'GNU tar'; then
  tar --sort=name --owner=0 --group=0 --numeric-owner --mode=a+rX,u+w,go-w \
    --mtime="@${SOURCE_DATE_EPOCH:-0}" -C "$stage" -cf - . | gzip -n -9 > "$tarball"
else
  (cd "$stage" && find . -type f | LC_ALL=C sort | tar --uid 0 --gid 0 -cf - -T -) | gzip -n -9 > "$tarball"
fi

size() { wc -c < "$1" | tr -d ' '; }
gz() { gzip -9 -n -c "$1" | wc -c | tr -d ' '; }
echo "kapsel-check-web $version (jco-transpile $JCO_TRANSPILE_VERSION, preview2-shim $SHIM_VERSION)"
printf '%-34s %10s %10s\n' file raw gzip
for f in "$stage/kapsel-check.wasm" "$stage"/*.core*.wasm; do
  printf '%-34s %10s %10s\n' "$(basename "$f")" "$(size "$f")" "$(gz "$f")"
done
printf '%-34s %10s %10s\n' "$(basename "$tarball")" "$(size "$tarball")" "-"
