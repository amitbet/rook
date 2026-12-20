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
- **Viewers, and full Rook clients.** Each WebSocket on `/play` joins as a
  player. A viewer (Rook Play's three.js page) gets the view below; a full
  client (Rook's own client in the browser) gets Rook's replication stream
  ([Full clients](#full-clients)). For a viewer, its replication stream
  (`rook-net`'s `Source`) is translated into JSON for structure and
  properties and a binary frame of CFrames per tick (`src/view.rs`
  documents the format). LocalScripts and GUI don't run in a viewer.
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

## Full clients

A full client runs `rook_engine::session::host::ClientHost` (Luau,
physics, its own character) and speaks the play session's own messages,
encoded by `rook_engine::session::wire` (its module documentation has the
encoding):

1. **Join** with a text message: `{"t":"join","name":"Ann","client":"rook",
   "wire":1,"db":"<16 hex digits>"}`, where `wire` is `wire::VERSION` and
   `db` (optional) is `wire::database_fingerprint()` in hex. A server that
   speaks another version, or has another reflection database, answers
   `{"t":"error","message":...,"wire":<its version>,"db":<its hex>}` and
   doesn't join it.
2. The server answers with a text `{"t":"welcome","name","step","wire",
   "db"}`, then one **binary `Joined` frame** (`wire::decode_joined`), which
   builds the client (`ClientHost::new`).
3. **Each tick** (the agent's 30 Hz, two 60 Hz server steps) the client
   gets at most one binary frame (`wire::decode_to_client`): that tick's
   `ToClient` messages in order, ownership, effects, Tool activations and
   remote calls first, then the replicated `Updates`. Deliver each to
   `ClientHost::deliver`.
4. The client sends **binary frames** of `ToServer` messages
   (`wire::encode_to_server(&client_host.outgoing())`), as often as it
   steps. Ids in both directions are the server's; `ClientHost`
   translates them.
5. Chat and presence stay text (`{"t":"chat","text"}`, `joined`, `left`),
   shared with viewers.

Frames start with the version byte and a kind byte. The server takes a
client's frame only up to 256 KiB, and decodes it without trusting it: a
frame that doesn't decode is dropped with a text `error`; a message naming
an instance that client can't see is dropped (in remote arguments it
becomes nil); a click must be on a ClickDetector and a pose finite and
within reach. The client owns its character as a Rook client does (the
server takes its poses through network ownership, walking the character
to each over the tick's steps as it does a viewer's). Viewers and full
clients play in the same world.

A frame is small: in the sample world a tick with one script-moved part is
68 bytes, a walking character's pose 79 bytes up (43 when it faces along an
axis), and each loose part physics moves about 90 bytes (its CFrame and
velocities).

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
- `rook-engine`: `ServerHost::leave`, the counterpart of `join`;
  `ServerHost::sees`; a client's reply to an invoke resumes it only if the
  invoke went to that client; `session::wire`, the binary session protocol
  below.
- `rook-net`: a frame's updates carry each property once (the last), not
  once per server step that changed it.
- `rook-terrain`: `Grid::stored_chunks` and `Grid::put_stored_chunk`, so a
  grid crosses the network stored as it was.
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
