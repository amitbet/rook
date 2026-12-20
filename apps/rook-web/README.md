# rook-web

Rook's client in a web page: Studio-style **Play mode entirely in the
page**. A `ServerHost` and the local player's `ClientHost` run in one
WebAssembly instance, the world draws with Rook's own renderer
(rook-scene, rook-render on wgpu) through **WebGPU**, LocalScripts run in
Luau, and the keyboard and mouse drive the character.

It plays either in the page (the DynApp server's original sample world,
`apps/rook-dynapp/src/sample.luau`, built by a server script, so it ships
no place file) or on a **hosted Rook server** (`apps/rook-dynapp`) over a
WebSocket, as a full client: its own Luau, physics and character, beside
other full clients and Rook Play's viewers.

## Page modes and API

`index.html`/`main.js` pick a mode from the URL:

- `?local` (or no `?dev`): the sample world, its server in the page.
- `?dev=ws://127.0.0.1:19280/play[&name=Ann]`: a hosted server's `/play`,
  joined over a socket the page opens (the page must come from the same
  origin, e.g. `http://127.0.0.1:19280/web/`, which the server's public
  listener checks).
- `?stats` adds GPU, frame times and traffic to the overlay.

A wrapper (the DynApp page) drives the module itself:

```js
import init, { RookWeb } from "./rook_web.js";
await init();
const rook = await RookWeb.create(canvas);       // GPU, fonts, input, frame loop
                                                 // rejects with error.name "NoWebGPU"
const open = () => appShell.servers.websocket({ api: "amit-bet/rook", path: "/play" });
rook.connect(await open(), "Ann", open);         // socket: open; WebSocket or the Shell's
// rename, another server, sign-out: rook.disconnect(), then connect again
// or: rook.play_local();
setInterval(() => {
  overlay.textContent = rook.status() ?? "";     // joining, refused, disconnected, GPU lost
  for (const line of rook.take_chat()) show(line); // "Bob: hi", "Bob joined", ...
}, 250);
chatInput.onchange = () => rook.chat(chatInput.value);
```

Nothing reads the page's URL: fonts come from `fonts/` beside the
module (`import.meta.url`), so a wrapper page can live anywhere.
`connect` again (another server) closes the old socket, drops its world
and builds the next from the new `Joined`. `rook.disconnect()` leaves
the server and keeps the GPU and page for the next `connect`: the
socket closes, the world and status go, and a join again still pending
is called off (a socket its `reopen` opens late is closed unused).
`rook.dispose()` closes the socket, drops the game, removes the page's
listeners, ends the frame loop and lets go of the GPU.

Once a Rook can't play any more, `connect` and `play_local` throw an
`Error` whose message the page can show, and `connect` closes the socket
it was handed: `error.name` is `"RookDisposed"` after `dispose()`, and
`"RookStopped"` once drawing failed for good (the GPU was lost and
couldn't be made again three times; `status()` says so too, and the
page has already left the server). Either way, make another with
`RookWeb.create` to play again. A socket without `send`, `close` and
`addEventListener` is a `TypeError`.

The socket is taken by its shape: a `WebSocket`, or anything with
`send`, `close` and `addEventListener` whose events carry `data`, `code`
and `reason`, as the DynApp Shell's `appShell.servers.websocket()`
socket does (plain-object events, a read-only `binaryType`, an async
`send` that rejects when the agent can't send). Binary data may be an
`ArrayBuffer`, any view of one or a `Blob`; order is kept. A send that
throws or rejects closes the session as 4002 does (joining again).

A server from before full clients (Rook Server 0.1/0.2) answers the
join with a viewer's welcome (no `wire`): joining fails at once with
the status "This Rook Server is too old for Rook Client: update Rook
Server to 0.3 or later." and the socket closes (no rejoining).

`connect(socket, name, reopen?)`: `reopen` is `() => Promise<socket>`;
with it, a close the server means as "join again" (4001 world replaced,
4002 or 1008 fell behind) opens a new socket and joins again: up to five
times before a session stays joined for 10 s. A `reopen` that rejects
(the wrapper's "This connection was replaced.") ends the connection
without retrying. Without `reopen`, or on any other close, `status()`
says disconnected. Also: `traffic()` (`[down, up]` bytes), `frame_stats()`,
`character_position()`, `character_position_of(name)`,
`model_part_positions(model)`, `run_local_script(src)`, `key(code, down)`,
`audio_heard()`, `lose_device()` (debugging and tests). `RookWeb.start(canvas)`
is `create` then `play_local`.

Chat: the page's box opens with Enter or `/` (captured before the
game's keys); while it has focus keys type there and the game lets go
of what was held. Enter sends `{"t":"chat","text"}`, Escape cancels.

## How it runs

- **One thread.** Each `requestAnimationFrame` applies the input queued
  since the last frame, steps the game, updates the scene and draws it.
  A hidden tab gets no frames, so a timer steps the game without
  drawing whenever frames stop (as often as the browser runs a hidden
  tab's timers, about once a second): the session keeps reading what
  the server sends, at most 2 MiB a frame (a backlog spreads over a few
  frames). Its queue is bounded, counting a `Blob` still being read by
  its size: 1800 messages, and 24 MiB once joined (a minute of updates
  for 256 moving parts, about 200 ms to apply), the size of a whole
  `Joined` while joining. Past that the page is too far behind to catch
  up by replaying, and the session closes as 1008 (fell behind) to join
  again; so does one with a message that couldn't be read (a `Blob`
  read that failed or took over 10 s), as 4002. A close doesn't wait
  for reads still pending. A page that can't draw any more (the GPU
  gone for good) leaves the server.
  The local server steps at a fixed 60 Hz inside the link; the client
  steps once per drawn frame by the frame's time, as rook-client's live
  Play mode does. Both take the same frame time, capped at 0.1 s (a
  hidden tab, a long frame), and the server keeps the part of a step
  left over, so the two clocks don't drift apart under load. A remote
  link would pace itself by what arrives instead. Natively the server, the
  renderer and the content loader have threads; here they run inline
  (see "Later" for where workers fit).
- **Over a WebSocket** (`src/net.rs`, `src/socket.rs`). The page's
  socket pushes each message into a queue (one copy out of the browser's
  buffer; sends are one copy in), and the frame drains it: the text
  join (`wire::VERSION`, `database_fingerprint()`), the text welcome (or
  error), then the binary `Joined` (every binary message goes through a
  `wire::Reassembler`, so a large world's pieces join), which builds the
  client. Then each binary frame is a tick's `ToClient` batch, applied
  as it arrives; the client steps by the page's frame time and sends at
  the server's tick rate (30 Hz), one `encode_to_server` frame with each
  part's newest pose and everything else in order (2.3 KiB/s up while
  walking, from 4.6). Chat and presence are text. `src/net/tests.rs` runs two page
  clients against the hosted server's own `Game` natively.
- **The `Link` seam** (`src/link.rs`). The client side (`src/play.rs`)
  only consumes what a server sends a joined player (`Joined`, then
  `ToClient`) and produces `ToServer`:

  ```rust
  pub trait Link {
      fn send(&mut self, msg: ToServer);
      fn pump(&mut self, dt: f64, inbox: &mut Vec<ToClient>);
      fn take_log(&mut self) -> Vec<LogEntry> { Vec::new() }
      fn local_server(&self) -> Option<&DataModel> { None }
  }
  ```

  A link is made already joined: its constructor returns the `Joined` the
  client starts from. `LocalLink` runs the server in the page. A WebSocket
  link to a hosted server (`rook_engine::session::wire`) implements the
  same trait: `send` buffers and flushes one `encode_to_server` batch,
  `pump` decodes the binary `ToClient` batches that arrived.
- **Controls** (`src/luau/controls.luau`). Without Roblox's client
  packages there is no PlayerModule (and the page mustn't ship Roblox's),
  so the page runs a camera and walking LocalScript of Rook's own: WASD
  to walk, Space to jump, right mouse drag or the arrow keys to turn, the
  wheel to zoom. Holding the right button sets `MouseBehavior`, which the
  page follows with pointer lock and sends the mouse's movement as
  `Delta`, as the native window does. The browser can take the lock
  away (Escape) or refuse it; the page follows `pointerlockchange` and
  asks again on the next press. A HUD (`RookHud`) shows text, and Space
  also plays a chime.
- **Input the page stops hearing** is let go: keys and buttons held when
  the canvas or the window loses focus, or the tab is hidden, are
  released, and a button let go outside the canvas comes from the window
  (`src/input.rs`, tested natively). The wheel's pixel, line and page
  units all come out as notches.
- **Content.** Rook's built-in knowledge only (`ProviderKind::Defaults`),
  every web domain off: nothing reaches Roblox and nothing Roblox owns is
  embedded. Characters are Rook's R6 bodies. GUI text draws with
  **Source Sans 3** (SIL OFL, `resources/fonts/`, license beside it):
  Rook's own files (`rook_content::resolver::own_files`) answer the
  Defaults provider's `rbxasset://fonts/...` lookups that no install
  does. The page fetches the fonts beside the module rather than
  embedding them (0.9 MB, and the browser caches them apart); the
  native player embeds them (`own-fonts`) as its fallback without an
  install. What else Roblox's install would give (sky images, the face
  decal, material textures) is missing, reported in one warning: the
  sky draws Rook's own, parts their flat look.
- **Audio.** rook-audio's output through cpal's WebAudio host
  (`rook-audio/web`). The browser starts audio suspended until the
  player interacts, so the first key or mouse press resumes it (and a
  device opened later starts resumed). Sounds load in the background
  (`wait_for_sounds` off), keeping each frame within the loader's
  budget; one large decode still runs to its end in the frame it starts.
  The module needs no `eval` (a page's CSP may be `script-src 'self'
  'wasm-unsafe-eval'`): cpal 0.15's WebAudio host found `AudioContext`
  with `eval`, so `vendor/cpal` reads it as a property instead.
- **Drawing.** The canvas is `bgra8unorm` (WebGPU offers no sRGB canvas
  format); the frame draws through its sRGB view, so colors encode as
  natively. A canvas shown larger than the GPU's largest texture is
  drawn smaller and stretched (from the first configure on), with mouse
  positions scaled to match. A
  lost device (a GPU reset, or `rook.lose_device()`) or a surface with
  no image for 120 frames is made again, up to three times in a row,
  the scene sent afresh while the game keeps its state; then the page
  says it stopped (`rook.status()`, shown over the game).
- **Platform** (`src/platform.rs`): serial workers, no threads, files in
  memory, an offline network, a page-local clipboard, no credentials.

## Building

Needs the `wasm32-unknown-unknown` target, `wasm-bindgen-cli` at the
crate's `wasm-bindgen` version, binaryen's `wasm-opt`, and
[wasi-sdk](https://github.com/WebAssembly/wasi-sdk) (`WASI_SDK`; `env.sh`
has the default):

```sh
rustup target add wasm32-unknown-unknown
cargo install wasm-bindgen-cli --version 0.2.129
brew install binaryen
apps/rook-web/build.sh            # into apps/rook-web/dist (or a folder given)
cd apps/rook-web/dist && python3 -m http.server 8765
# open http://localhost:8765/  (?stats shows frame times)
```

`dist/` is self-contained (index.html, main.js, the wasm-bindgen glue,
the module and `fonts/`): any static host serves it. build.sh builds in
a temporary folder and replaces only the files it builds; it refuses a
non-empty folder it didn't build (one it built holds `.rook-web-dist`). WebGPU needs a secure
context (https, or localhost) and a browser with WebGPU and WebAssembly
exception handling (exnref): current Chrome, Edge, Firefox or Safari.

### Why this toolchain

wgpu's WebGPU backend needs wasm-bindgen and web-sys, which means the
`wasm32-unknown-unknown` target. Luau is C++ that raises its errors as
C++ exceptions, so it needs a libc, libc++ and WebAssembly exception
handling, which that target doesn't have. So:

- Luau (and zstd) are compiled by **wasi-sdk's clang for
  `wasm32-wasip1`** with `-fwasm-exceptions` (exnref) against wasi-libc
  and the exception-handling libc++, and linked statically into the Rust
  module (`env.sh` points the `cc` crate there). Rust's and wasi-libc's
  allocators coexist: each takes its own pages with `memory.grow`.
- wasi-libc's system calls are imports named
  `__imported_wasi_snapshot_preview1_*`; **`src/wasi.rs` defines them**,
  so the linker resolves them inside the module (stdout and stderr to the
  console, the page's clocks, no files). `build.sh` fails if one is left.
- C++ static constructors run once at start (`__wasm_call_ctors` from
  the wasm-bindgen start function); otherwise the linker reruns them
  around every export and Luau's flag registry loops.
- Emscripten was the alternative (mlua supports Luau there), but wgpu
  has only WebGL there, and rook-render's scatter (grass and detail) and
  local-light passes are compute shaders, which WebGL lacks.

The `web` profile builds with fat LTO, one codegen unit, `opt-level = 3`
and `panic = "abort"`, with SIMD128, bulk memory, non-trapping float
conversions and sign extension on for Rust and C alike; `wasm-opt -O3`
then runs with those features and exception handling enabled.

Measured in headless Chrome on an M-series Mac (sample world, walking
and turning; frame work is CPU time per frame, two runs each; Luau is a
2M-iteration vector loop plus 200k CFrame products):

| Build | Module (brotli) | Frame work avg | Luau loop |
| --- | --- | --- | --- |
| `-O3`, SIMD (shipped) | 15.26 MB (3.69 MB) | 0.54 / 0.71 ms | 408 / 405 ms |
| `-O3`, no SIMD (`ROOK_WEB_SIMD=0`) | 15.22 MB (3.71 MB) | 0.63 / 0.86 ms | 411 / 416 ms |
| `-Os`, SIMD | 15.20 MB (3.69 MB) | 0.70 / 0.87 ms | 508 / 406 ms |
| no wasm-opt (`OPT=0`) | 19.46 MB (3.84 MB) | 0.72 / 0.95 ms | 482 / 484 ms |

`-O4` aborts wasm-opt 134 on this module. SIMD trims frame work a
little (near these runs' noise) and doesn't change Luau; wasm-opt
is worth about 15% on Luau and 4 MB raw. The page also skips the
renderer's per-stage timings (each clock read crosses into JavaScript)
and its depth format is chosen once at setup.

## Changes outside this crate

- `rook-platform`: `time` (`Instant`, `SystemTime`), web-time's clocks,
  which are std's own types except in a browser, where std's `now`
  panics. The portable crates use it. (clippy can't ban std's `now`
  instead: natively the re-export is the same function.)
- `rook-render`: `WindowSurface::create` and the adapter request are
  async (a browser hands out its device later); native callers block on
  them as before. WebGPU (with `fragile-send-sync-non-atomic-wasm`, so the
  renderer keeps its Send bounds on the one-threaded page) on the browser
  target; no pollster there.
- `rook-content`: the loader fetches and decodes in `Loader::poll` (4 ms
  a call) when threads aren't supported, and decoding runs inline (a
  native thread that fails to start is still an error). Rook's own files
  (`resolver::own_files`: fonts, and what an app adds) answer Defaults
  lookups no install does; a missing install is `not-installed`, summed
  up in one warning rather than one per file.
- `rook-gui`: test of text drawn with Rook's own fonts.
- `rook-audio`: `web` (cpal's WebAudio host), `Output::resume`, and
  `Output::heard` (frames played, last peak) to check sound goes out.
- `rook-engine`: console output is written as it's printed when threads
  aren't supported; log times go through the platform's clock.
- `rook-render`: the frame draws through an sRGB view of a non-sRGB
  surface format; `WindowSurface::broken` (device lost, or no image for
  120 frames), `max_size`, `lose_device`, `fit_texture` (`create` fits
  its size to the device before the first configure); per-stage timing can be
  turned off; the depth format is cached. Also fixed: image table growth
  rebuilt its pipelines for the surface's format instead of the frame's.
- `vendor/mlua`: the heap dump is left out on every WebAssembly target.
- `vendor/cpal` (0.15.3): the WebAudio host finds `AudioContext` as a
  property of the global object rather than with `eval` (as cpal 0.16
  does).
- `rook-lua`: RaycastParams' and OverlapParams' instance lists and a
  RaycastResult hold their instances as a script's handle does, so none
  is collected (and on wasm32, where an instance's key is its slot, the
  value read back as the instance made in its slot next) while the
  value lives.

## Later

- Web Workers with SharedArrayBuffer (needs cross-origin isolation): the
  server behind the `Link` seam, the content loader's decoding, Rapier's
  pool, and drawing from a worker's OffscreenCanvas.
- A full client's character doesn't push loose parts the server
  simulates: Rook has no automatic network-ownership hand-off, and a
  client treats assemblies it doesn't own as fixed, so the character
  stops against them (natively too). A viewer's server-walked character
  does push them.
- A `fetch` network for HttpService and assets, and the system
  clipboard.
