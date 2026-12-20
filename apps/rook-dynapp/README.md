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
   `ClientHost::deliver` (which holds a remote call naming an instance it
   doesn't have yet until the `Updates` that bring it).
   A frame over `wire::MAX_PIECE` (900 KiB; the agent sends WebSocket
   messages up to 1 MiB), such as the `Joined` of a large place, comes as
   several binary messages: pass every binary message to a
   `wire::Reassembler`, which hands back each whole frame. Pieces carry
   no sequence numbers; the WebSocket delivers them in order.
4. The client sends **binary frames** of `ToServer` messages
   (`wire::encode_to_server(&client_host.outgoing())`), as often as it
   steps. Ids in both directions are the server's; `ClientHost`
   translates them.
5. Chat and presence stay text (`{"t":"chat","text"}`, `joined`, `left`),
   shared with viewers.

Frames start with the version byte and a kind byte. The server takes a
client's frame only up to 256 KiB, and decodes it without trusting it (the
decoder allocates at most a fixed multiple of the frame's size, and every
enum item in a remote value must exist):

- a frame that doesn't decode is dropped with a text `error`;
- a message naming an instance that client can't see (or one destroyed)
  is dropped; in remote arguments such an instance becomes nil, and so
  does anything a script can't send (a raw reference is read as the
  instance it names);
- a client may fire or invoke only remotes, and reply only to invokes sent
  to it; an invoke of something that isn't a RemoteFunction (or one it
  can't see, or one destroyed), past 256 of its own waiting, or past 4096
  waiting in all, is answered at once with an error (at most 256 such
  answers each tick; a flood beyond that goes unanswered);
- an invoke waiting for a callback stops when its client leaves (it never
  runs) and fails when its RemoteFunction is destroyed;
- a click must be on a ClickDetector in Workspace its character is within
  `MaxActivationDistance` of, and a hover ends only after it began;
- a prompt must be an enabled ProximityPrompt in Workspace within reach. A
  hold counts only while that stays so, completes once held its
  `HoldDuration` (less a quarter of it, at most 0.25 s, for the network's
  delay), and must trigger within a second; a trigger must be released
  before the next;
- a pose must name the root of an assembly the client owns, finite,
  within reach, of sane speeds, and a rotation (orthonormal, not
  mirrored). Its move must fit the server time since the last pose taken
  (at most `PoseLimits::max_gap`, 2 s: a long silence buys no teleport)
  at its speeds, plus what's left of `PoseLimits::latency` (0.5 s), which
  bunched-up poses spend once and only time refills. A character may move
  only as its Humanoid could, each axis on its own: across at `WalkSpeed`,
  up at its jump (each times 1.5 plus 16 studs/s), or a faster speed it
  had (off a moving seat) as it falls off (`coast_decay`, 50 studs/s²);
  down as fast as it last went either way (a ceiling may stop or turn a
  jump at once) or as it walks, and faster only as 1.5 times gravity
  takes, paid in time. Joined to what carries it
  (seated), it's posed by that assembly's root, as a loose part. A loose assembly the engine gave the client moves at
  most 500 studs/s and 60 rad/s, its nearest member within 100 studs of
  its character (measured as ownership is assigned). Only a script's
  SetNetworkOwner makes the client's poses trusted outright. A pose past
  these is dropped and the client is sent where the server keeps the
  assembly; a given one goes back to the server for 3 s
  (`Game::pose_limits` holds the numbers). A script's teleport of a
  client's assembly starts its next walk there.

The client owns its character as a Rook client does (the server takes its
poses through network ownership, walking each assembly the client moves to
its newest pose over the tick's steps, as it does a viewer's: its
character always, and up to 256 other assemblies at once). Loose parts
near its character become its own (Rook's automatic network ownership,
docs/behavior/physics/ownership.md), so it pushes them, and the others see
them move; viewers take none, so the server simulates what they walk
into. JSON `pose`
messages are only for viewers. Viewers and full clients play in the same
world.

The server sends a client only remote calls and effects on instances it
can see, checked as they go; a client joining late doesn't hear what was
fired before (nor does the first after everyone left); an invoke to a
client that leaves, or to a viewer (which can't answer), fails in the
invoking script. A client holds at most 4096 messages waiting for the
instances they name; an invoke of a RemoteFunction it still lacks after
the next updates fails.

A connection a frame can't be sent to leaves the game: it missed part of
the replication stream, so it must rejoin. When the send fails, the
server closes it with code 4002, but the agent may close it first, with
1008, when its outbound queue overflows. A client should rejoin on
either.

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
  destroy (a destroyed character's ForceField job read a freed id); an
  invoke waiting for its callback can be cancelled
  (`Runtime::cancel_invoke`) and fails if its remote is destroyed, and
  `take_finished_invokes` says which answered;
  `NetValue::map_instances` reads a raw `Ref` as the instance it names;
  `is_net_datatype` and `prompt_position`, to vet what a client sends.
- `rook-engine`: `ServerHost::leave`, the counterpart of `join`, which
  fails the leaving client's unanswered invokes and cancels its invokes
  waiting for callbacks; `ServerHost::sees`; `ServerHost::refuse` (fail an
  invoke no client can answer) and `pending_invokes`; a client's reply to
  an invoke resumes it only if the invoke went to that client; the server
  sends each client only remotes and effects it can see (other instances
  in arguments become nil), checked when they go; invokes of a
  non-RemoteFunction or a freed id fail at once, and waiting invokes are
  bounded per client and in all; a joining client doesn't get what was
  sent before it joined; `ClientHost` holds a remote call naming an
  instance it hasn't received until the update that brings it (at most
  4096), fails an invoke of a remote that never came, and sends its
  character's pose first; `session::wire`, the binary session protocol
  above.
- `rook-net`: a frame's updates carry each property once, where it first
  changed (so signals fire in the server's order), with its newest value;
  `Source::sees` (visible and not destroyed); instance trees are built,
  applied and dropped without recursion, so a deep one doesn't overflow a
  browser's stack.
- `rook-dom`: `Dom::is_live` (reads a possibly collected id without
  tripping the debug check) and `Attributes::from_vec`.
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
