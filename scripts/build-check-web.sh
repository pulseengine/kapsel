#!/usr/bin/env bash
# Build kapsel-check-web.tar.gz, the browser bundle of kapsel's check stage
# (REQ-KS-067, kapsel#185, docs/check-web.md):
#   scripts/build-check-web.sh [OUT_DIR]        (default: target/check-web)
#
# Needs cargo with the wasm32-wasip2 target, node and npx (the versions are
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
#                              @bytecodealliance/preview2-shim (pinned below)
#   VERSION                    the kapsel version
# Nothing is loaded from elsewhere: kapsel-check.js imports ./preview2-shim/
# by relative path.
set -euo pipefail

JCO_VERSION=1.42.0
SHIM_VERSION=0.31.1
# sha256 of the npm tarball bytecodealliance-preview2-shim-0.31.1.tgz (the
# registry's sha512 integrity is uDVB/IhExDW70Tqu...Vx9uvA==).
SHIM_SHA256=e6b1ad5c8bfc306b2792911ab5f67a0439e456b76cf00080e463f770c5d47870
# The shim modules the component's imports reach (wasi:cli, clocks, io,
# random) and the modules they import.
SHIM_FILES="cli.js clocks.js io.js random.js common.js environment.js config.js"

root=$(cd "$(dirname "$0")/.." && pwd)
out=${1:-$root/target/check-web}
mkdir -p "$out"
out=$(cd "$out" && pwd)
stage="$out/kapsel-check-web"
tarball="$out/kapsel-check-web.tar.gz"
target_dir=${CARGO_TARGET_DIR:-$root/target}

if [ "${CHECK_WEB_SKIP_CARGO:-}" != 1 ]; then
  (cd "$root" && cargo build --locked --release --target wasm32-wasip2 -p kapsel-check-web)
fi
wasm="$target_dir/wasm32-wasip2/release/kapsel_check_web.wasm"
[ -f "$wasm" ] || { echo "build-check-web: $wasm is missing" >&2; exit 1; }

rm -rf "$stage" "$tarball"
mkdir -p "$stage"
cp "$wasm" "$stage/kapsel-check.wasm"

# jco runs in an empty work directory, so no package.json or node_modules of
# the checkout is consulted.
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
(cd "$work" && npx --yes "@bytecodealliance/jco@$JCO_VERSION" transpile "$stage/kapsel-check.wasm" \
  --name kapsel-check -q -o "$stage" \
  --map 'wasi:cli/*=./preview2-shim/cli.js#*' \
  --map 'wasi:clocks/*=./preview2-shim/clocks.js#*' \
  --map 'wasi:io/*=./preview2-shim/io.js#*' \
  --map 'wasi:random/*=./preview2-shim/random.js#*')

# Any import outside ./preview2-shim/ would be a load from elsewhere.
if grep -E '^import ' "$stage/kapsel-check.js" | grep -v 'from "\./preview2-shim/'; then
  echo "build-check-web: kapsel-check.js imports something outside ./preview2-shim/" >&2
  exit 1
fi

(cd "$work" && npm pack --silent "@bytecodealliance/preview2-shim@$SHIM_VERSION" >/dev/null)
shim_tgz="$work/bytecodealliance-preview2-shim-$SHIM_VERSION.tgz"
echo "$SHIM_SHA256  $shim_tgz" | shasum -a 256 -c - >/dev/null
mkdir -p "$work/shim" "$stage/preview2-shim"
tar xzf "$shim_tgz" -C "$work/shim"
for f in $SHIM_FILES; do
  cp "$work/shim/package/dist/browser/$f" "$stage/preview2-shim/$f"
done
cp "$work/shim/package/LICENSE" "$stage/preview2-shim/LICENSE"
echo "@bytecodealliance/preview2-shim $SHIM_VERSION (dist/browser), npm tarball sha256 $SHIM_SHA256" \
  > "$stage/preview2-shim/SOURCE"

version=$(sed -n '/^\[workspace.package\]/,/^\[/s/^version = "\(.*\)"/\1/p' "$root/Cargo.toml")
[ -n "$version" ] || { echo "build-check-web: no workspace version" >&2; exit 1; }
echo "$version" > "$stage/VERSION"

cat > "$stage/index.d.ts" <<'EOF'
// kapsel-check-web: kapsel's check stage in the browser (docs/check-web.md).
//
//   import { check } from "./kapsel-check.js";
//   const r: CheckWebResult = JSON.parse(check("cat x || true"));
//
// check() runs nothing and touches no file.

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
echo "kapsel-check-web $version (jco $JCO_VERSION, preview2-shim $SHIM_VERSION)"
printf '%-34s %10s %10s\n' file raw gzip
for f in "$stage/kapsel-check.wasm" "$stage"/*.core*.wasm; do
  printf '%-34s %10s %10s\n' "$(basename "$f")" "$(size "$f")" "$(gz "$f")"
done
printf '%-34s %10s %10s\n' "$(basename "$tarball")" "$(size "$tarball")" "-"
