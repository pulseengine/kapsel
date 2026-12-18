#!/usr/bin/env bash
# Install the pinned wasmtime into DIR (default: $RUNNER_TEMP/wasmtime) and,
# under GitHub Actions, put DIR on PATH for the following steps:
#   scripts/install-wasmtime.sh [DIR]
#
# Keep this equal to the version rules_wasm_component registers (its MODULE.bazel,
# checksums/tools/wasmtime.json, same sha256 values). Components built by
# Rust 1.100 for wasm32-wasip2 import wasi:cli/exit@0.2.12 exit-with-code and
# need wasmtime >= 46.0.0 (ordeal#309). The AOT code in
# file_ops_component_aot.wasm is compiled by this version and loads only in it.
set -euo pipefail

VERSION=51.0.2
dir=${1:-${RUNNER_TEMP:?set RUNNER_TEMP or pass DIR}/wasmtime}

case "$(uname -s)-$(uname -m)" in
  Linux-x86_64)  plat=x86_64-linux;  sum=e612cc8230a5c48671944e35d5f49ebe485c4280ab5caed201ec52b6e5f6ebfe ;;
  Linux-aarch64) plat=aarch64-linux; sum=fdf4d72d805860fe370c1f97d4ff92558525f817a58d0f0020add8479bc6f875 ;;
  Darwin-arm64)  plat=aarch64-macos; sum=69412c86047507c7d450f50e225f2ef5225b1b6488243e028d82e20a7445e601 ;;
  Darwin-x86_64) plat=x86_64-macos;  sum=510bc1f89269edaeac11f2d030cc90fe72775f8a854eb0b80ac3f82823390d5e ;;
  *) echo "no pinned wasmtime $VERSION for $(uname -s)-$(uname -m)" >&2; exit 1 ;;
esac

name="wasmtime-v${VERSION}-${plat}"
mkdir -p "$dir"
tarball="$dir/$name.tar.xz"
curl -fsSLo "$tarball" "https://github.com/bytecodealliance/wasmtime/releases/download/v${VERSION}/${name}.tar.xz"
echo "${sum}  ${tarball}" | shasum -a 256 -c -
tar xJf "$tarball" --strip-components=1 -C "$dir" "$name/wasmtime"
rm "$tarball"
"$dir/wasmtime" --version
if [ -n "${GITHUB_PATH:-}" ]; then
  echo "$dir" >> "$GITHUB_PATH"
fi
