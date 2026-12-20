# Environment for building rook-web for wasm32-unknown-unknown: Luau's C++
# and zstd's C are compiled by wasi-sdk's clang against its wasi-libc and
# libc++ (with WebAssembly exception handling, which Luau's errors use),
# then linked into the Rust module. Source this, or let build.sh do it.
# WASI_SDK defaults to the one beside this checkout's tools.
: "${WASI_SDK:=$HOME/workspace/tools/wasi-sdk-35.0-arm64-macos}"
SYS="$WASI_SDK/share/wasi-sysroot"
LIB="$SYS/lib/wasm32-wasip1"
export CC_wasm32_unknown_unknown="$WASI_SDK/bin/clang"
export CXX_wasm32_unknown_unknown="$WASI_SDK/bin/clang++"
export AR_wasm32_unknown_unknown="$WASI_SDK/bin/llvm-ar"
export CFLAGS_wasm32_unknown_unknown="--target=wasm32-wasip1 --sysroot=$SYS -msimd128 -mbulk-memory -mnontrapping-fptoint -msign-ext -fwasm-exceptions -mllvm -wasm-use-legacy-eh=false -D_WASI_EMULATED_PROCESS_CLOCKS"
export CXXFLAGS_wasm32_unknown_unknown="$CFLAGS_wasm32_unknown_unknown -fexceptions"
export CXXSTDLIB_wasm32_unknown_unknown=c++
export CARGO_TARGET_WASM32_UNKNOWN_UNKNOWN_RUSTFLAGS="-L $LIB/eh -L $LIB \
 -C target-feature=+simd128,+bulk-memory,+nontrapping-fptoint,+sign-ext \
 -C link-arg=-lc++abi -C link-arg=-lunwind -C link-arg=-lc -C link-arg=-lwasi-emulated-process-clocks \
 --cfg getrandom_backend=\"wasm_js\""
