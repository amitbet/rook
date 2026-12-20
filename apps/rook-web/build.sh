#!/usr/bin/env bash
# Build Rook's web client into a self-contained static folder (default
# apps/rook-web/dist): index.html, main.js, the wasm-bindgen glue and the
# optimized module. Serve it from any static server; WebGPU needs a secure
# context (https, or http on localhost). See README.md.
#
# Needs: the wasm32-unknown-unknown target, wasm-bindgen-cli at the same
# version as the crate's wasm-bindgen, binaryen's wasm-opt, and wasi-sdk
# (WASI_SDK, see env.sh).
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
root="$(cd "$here/../.." && pwd)"
out="${1:-$here/dist}"
profile="${PROFILE:-web}"

# shellcheck source=env.sh
. "$here/env.sh"

want="$(sed -n 's/^wasm-bindgen = "=\(.*\)"/\1/p' "$here/Cargo.toml")"
have="$(wasm-bindgen --version | awk '{print $2}')"
if [ "$want" != "$have" ]; then
  echo "wasm-bindgen-cli $have doesn't match the crate's $want:" >&2
  echo "  cargo install wasm-bindgen-cli --version $want" >&2
  exit 1
fi

cd "$root"
cargo build -p rook-web --target wasm32-unknown-unknown --profile "$profile"
wasm="$root/target/wasm32-unknown-unknown/$profile/rook_web.wasm"

rm -rf "$out"
mkdir -p "$out"
wasm-bindgen --target web --no-typescript --out-dir "$out" "$wasm"

# Every WASI call the C side makes is answered inside the module
# (src/wasi.rs); one left over would be an import the page can't give.
if grep -q "wasi_snapshot_preview1" "$out/rook_web.js"; then
  echo "the module still imports WASI calls; answer them in src/wasi.rs:" >&2
  grep -o "wasi_snapshot_preview1[^;]*" "$out/rook_web.js" >&2
  exit 1
fi

if [ "${OPT:-1}" != 0 ]; then
  # The features the module uses stay on, exception handling (exnref)
  # among them: Luau's errors are C++ exceptions.
  wasm-opt -O3 --enable-exception-handling --enable-simd --enable-bulk-memory \
    --enable-nontrapping-float-to-int --enable-sign-ext --enable-mutable-globals \
    --enable-reference-types --enable-multivalue \
    "$out/rook_web_bg.wasm" -o "$out/rook_web_bg.wasm"
fi

cp "$here/web/index.html" "$here/web/main.js" "$out/"

size() { wc -c <"$1" | tr -d ' '; }
bg="$out/rook_web_bg.wasm"
echo "Built $out"
echo "  rook_web_bg.wasm: $(size "$bg") bytes, gzip $(gzip -9c "$bg" | wc -c | tr -d ' '), brotli $(brotli -c -q 11 "$bg" | wc -c | tr -d ' ')"
