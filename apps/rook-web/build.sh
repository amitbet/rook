#!/usr/bin/env bash
# Build Rook's web client into a self-contained static folder (default
# apps/rook-web/dist): index.html, main.js, the wasm-bindgen glue, the
# optimized module and the fonts. The folder must be new, empty, or one
# this script built (it holds .rook-web-dist); only the files it builds
# are replaced there, so pointing it at the wrong folder deletes nothing. Serve it from any static server; WebGPU needs a secure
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
marker=".rook-web-dist"
# What a build writes, and so all it replaces.
built=(index.html main.js rook_web.js rook_web_bg.wasm fonts "$marker")

if [ -e "$out" ]; then
  if [ ! -d "$out" ]; then
    echo "$out isn't a folder" >&2
    exit 1
  fi
  if [ ! -e "$out/$marker" ] && [ -n "$(ls -A "$out")" ]; then
    echo "$out has files this script didn't build; give an empty or new folder" >&2
    exit 1
  fi
fi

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
wasm="${CARGO_TARGET_DIR:-$root/target}/wasm32-unknown-unknown/$profile/rook_web.wasm"

# Built in a folder of its own, then moved into place.
stage="$(mktemp -d "${TMPDIR:-/tmp}/rook-web.XXXXXX")"
trap 'rm -rf "$stage"' EXIT
wasm-bindgen --target web --no-typescript --out-dir "$stage" "$wasm"

# Every WASI call the C side makes is answered inside the module
# (src/wasi.rs); one left over would be an import the page can't give.
if grep -q "wasi_snapshot_preview1" "$stage/rook_web.js"; then
  echo "the module still imports WASI calls; answer them in src/wasi.rs:" >&2
  grep -o "wasi_snapshot_preview1[^;]*" "$stage/rook_web.js" >&2
  exit 1
fi

if [ "${OPT:-1}" != 0 ]; then
  # The features the module uses stay on, exception handling (exnref)
  # among them: Luau's errors are C++ exceptions. WASM_OPT overrides the
  # optimization level (measuring others).
  # shellcheck disable=SC2086
  wasm-opt ${WASM_OPT:--O3} --enable-exception-handling --enable-simd --enable-bulk-memory \
    --enable-nontrapping-float-to-int --enable-sign-ext --enable-mutable-globals \
    --enable-reference-types --enable-multivalue \
    "$stage/rook_web_bg.wasm" -o "$stage/rook_web_bg.wasm"
fi

cp "$here/web/index.html" "$here/web/main.js" "$stage/"
# Rook's own fonts (SIL OFL), fetched by the page beside the module.
mkdir -p "$stage/fonts"
cp "$root"/resources/fonts/SourceSans3-*.otf "$root/resources/fonts/SourceSans3-LICENSE.md" "$stage/fonts/"
touch "$stage/$marker"

mkdir -p "$out"
for name in "${built[@]}"; do
  rm -rf "${out:?}/$name"
  mv "$stage/$name" "$out/$name"
done

size() { wc -c <"$1" | tr -d ' '; }
bg="$out/rook_web_bg.wasm"
echo "Built $out"
echo "  rook_web_bg.wasm: $(size "$bg") bytes, gzip $(gzip -9c "$bg" | wc -c | tr -d ' '), brotli $(brotli -c -q 11 "$bg" | wc -c | tr -d ' ')"
