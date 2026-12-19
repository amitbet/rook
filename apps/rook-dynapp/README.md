# rook-dynapp

Rook's server as a [DynApp](https://dynapp.io) hosted server: a WASI
preview 1 reactor the DynApp agent runs in its WebAssembly sandbox, with a
small protocol for browser viewers (the Rook Play app). The DynApp package
that ships it is `amit-bet/rook-server`; its build lives in the DynApp
repository (`apps/rook-server/build.mjs`) and pins a commit of this branch.

## What runs

- **One place.** The owner uploads a `.rbxl`/`.rbxlx` file (`PUT
  /api/place`), kept in the server's blob store; without one the server
  builds an original sample world from `src/sample.luau`. `DELETE
  /api/place` goes back to it.
- **The server half only.** `ServerHost` steps the DataModel at 60 Hz from
  the agent's 30 Hz `onTick`, as `rook-server` does from its thread. Scripts,
  physics, characters and replication are Rook's.
- **Viewers, not Rook clients.** Each WebSocket on `/play` joins as a
  player. Its replication stream (`rook-net`'s `Source`) is translated into
  JSON for structure and properties and a binary frame of CFrames per tick
  (`src/view.rs` documents the format). LocalScripts and GUI don't run in
  a viewer.
- **The server walks viewers' characters.** A viewer can't simulate
  physics, so one that joins with `"input": true` sends input (`{"t":
  "input", "seq", "move": [x, z], "jump"}`), its character is the
  server's (`SetNetworkOwner(nil)`), and Rook's Humanoid walks it from
  `MoveDirection` and `Jump`: pushing, ramps, moving platforms and scripts'
  WalkSpeed work as for any server-simulated character. After each tick
  the server sends `{"t":"ack","seq"}`, the newest input that state has
  seen, so the viewer can correct its prediction. A viewer that doesn't
  ask for input sends poses instead, as a Rook client does, which the
  server takes through network ownership.
- **A sandbox.** `src/platform.rs` gives the engine no files, no threads,
  no network and no credential store. Content answers from Rook's built-in
  knowledge only and every web domain is off, so nothing reaches Roblox.
  Characters are Rook's built-in R6 bodies.

## Changes outside this crate

Kept small so they can go upstream:

- `rook-content`: no ISPC texture compressor on WebAssembly (images stay
  RGBA8; a server never uploads textures).
- `rook-physics`: on WebAssembly, Rayon's global pool uses the calling
  thread as its only worker. On a server, a client's character walks to
  each pose it sends (a kinematic target) instead of being teleported there,
  so it pushes the loose parts it walks into rather than nudging them.
- `rook-lua`: asset ids pass to Luau as numbers (`mlua::Integer` is 32-bit
  on wasm32); a collected instance drops its pending Debris/ForceField
  destroy (a destroyed character's ForceField job read a freed id).
- `rook-engine`: `ServerHost::leave`, the counterpart of `join`.
- `vendor/mlua`: mlua 0.12.2 with the Luau heap dump left out on WASI (no
  `tmpfile` there), patched in through `[patch.crates-io]`.

## Building

Needs the `wasm32-wasip1` Rust target and [wasi-sdk](https://github.com/WebAssembly/wasi-sdk)
(Luau's C++ is built with WebAssembly exception handling, which the agent's
wazero runtime runs):

```sh
SDK=/path/to/wasi-sdk SYS=$SDK/share/wasi-sysroot
export CC_wasm32_wasip1=$SDK/bin/clang CXX_wasm32_wasip1=$SDK/bin/clang++ AR_wasm32_wasip1=$SDK/bin/llvm-ar
export CFLAGS_wasm32_wasip1="--sysroot=$SYS -fwasm-exceptions -mllvm -wasm-use-legacy-eh=false -D_WASI_EMULATED_PROCESS_CLOCKS"
export CXXFLAGS_wasm32_wasip1="$CFLAGS_wasm32_wasip1 -fexceptions" CXXSTDLIB_wasm32_wasip1=c++
export CARGO_TARGET_WASM32_WASIP1_RUSTFLAGS="-L $SYS/lib/wasm32-wasip1/eh -L $SYS/lib/wasm32-wasip1 \
  -C target-feature=+exception-handling -C link-arg=-lc++abi -C link-arg=-lunwind \
  -C link-arg=-lwasi-emulated-process-clocks \
  -C link-arg=$SYS/lib/wasm32-wasip1/crt1-reactor.o -C link-arg=--export=_initialize"
cargo build -p rook-dynapp --target wasm32-wasip1 --profile dynapp
```

The reactor link flags matter: without `_initialize`, wasm-ld reruns C++
static constructors around every agent call and Luau's flag registry loops.

`cargo test -p rook-dynapp` runs the game loop and the DynApp dispatch
natively with the same sandbox platform.
