# rook-web

Rook's client in a web page: Studio-style **Play mode entirely in the
page**. A `ServerHost` and the local player's `ClientHost` run in one
WebAssembly instance, the world draws with Rook's own renderer
(rook-scene, rook-render on wgpu) through **WebGPU**, LocalScripts run in
Luau, and the keyboard and mouse drive the character.

The page plays the DynApp server's original sample world
(`apps/rook-dynapp/src/sample.luau`), built by a server script, so it
ships no place file.

## How it runs

- **One thread.** Each `requestAnimationFrame` applies the input queued
  since the last frame, steps the game, updates the scene and draws it.
  The local server steps at a fixed 60 Hz inside the link (at most four
  steps a frame); the client steps once per drawn frame by the frame's
  time, as rook-client's live Play mode does. Natively the server, the
  renderer and the content loader have threads; here they run inline
  (see "Later" for where workers fit).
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
  `Delta`, as the native window does.
- **Content.** Rook's built-in knowledge only (`ProviderKind::Defaults`),
  every web domain off: nothing reaches Roblox and nothing Roblox owns is
  embedded. Characters are Rook's R6 bodies. What Roblox's install would
  give (sky images, the face decal, material textures, GUI fonts) is
  missing: the sky draws Rook's own, parts their flat look, and GUI text
  draws nothing (rook-gui reads fonts from the install).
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
apps/rook-web/build.sh            # into apps/rook-web/dist
cd apps/rook-web/dist && python3 -m http.server 8765
# open http://localhost:8765/  (?stats shows frame times)
```

`dist/` is self-contained (index.html, main.js, the wasm-bindgen glue
and the module): any static host serves it. WebGPU needs a secure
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

## Changes outside this crate

- `rook-platform`: `time` (`Instant`, `SystemTime`), web-time's clocks,
  which are std's own types except in a browser, where std's `now`
  panics. The portable crates use it; clippy.toml bans std's `now`.
- `rook-render`: `WindowSurface::create` and the adapter request are
  async (a browser hands out its device later); native callers block on
  them as before. WebGPU (with `fragile-send-sync-non-atomic-wasm`, so the
  renderer keeps its Send bounds on the one-threaded page) on the browser
  target; no pollster there.
- `rook-content`: the loader fetches and decodes in `Loader::poll` (4 ms
  a call) when no thread can start, and decoding runs inline.
- `rook-engine`: console output is written as it's printed when there's
  no output thread; log times go through the platform's clock.
- `vendor/mlua`: the heap dump is left out on every WebAssembly target.

## Later

- Web Workers with SharedArrayBuffer (needs cross-origin isolation): the
  server behind the `Link` seam, the content loader's decoding, Rapier's
  pool, and drawing from a worker's OffscreenCanvas.
- Audio: rook-audio's output is cpal's, which has a WebAudio backend;
  the page doesn't open one yet (sounds play silently).
- Fonts for GUI text (an open font shipped with the page), a `fetch`
  network for HttpService and assets, and the system clipboard.
