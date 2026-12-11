#!/usr/bin/env bash
# Builds the Worker into build/ with pinned tools only. worker-build would
# otherwise download esbuild, wasm-bindgen and wasm-opt itself, unchecked.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")"
want=$(awk '/^name = "wasm-bindgen"$/ { getline; gsub(/version = |"/, ""); print; exit }' ../../Cargo.lock)
bin=${WASM_BINDGEN_BIN:-$(command -v wasm-bindgen || true)}
if [ -z "$bin" ]; then
  echo "build.sh: wasm-bindgen $want is needed: cargo install --locked wasm-bindgen-cli@$want" >&2
  exit 1
fi
have=$("$bin" --version | awk '{ print $2 }')
if [ "$have" != "$want" ]; then
  echo "build.sh: wasm-bindgen $have found, $want needed (Cargo.lock)" >&2
  exit 1
fi
esbuild=$(node -p "require.resolve('esbuild/bin/esbuild', { paths: [require.resolve('wrangler')] })")
# worker-build downloads its own esbuild when the given one cannot run.
if [ ! -x "$esbuild" ]; then
  echo "build.sh: esbuild is not executable: $esbuild (run pnpm install)" >&2
  exit 1
fi
WASM_BINDGEN_BIN="$bin" ESBUILD_BIN="$esbuild" worker-build --release --no-opt
