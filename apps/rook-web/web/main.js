// Starts Rook in the page: the wasm-bindgen glue loads the module, and
// Rust runs the rest (input, frames, drawing).
//
// Modes:
// - `?local` (and the default without `?dev`): the sample world in Play
//   mode, its server in the page.
// - `?dev=ws://127.0.0.1:19280/play`: a hosted Rook server's `/play`,
//   joined over a WebSocket this page opens (`&name=` picks the name).
// - Embedded (a DynApp wrapper): `RookWeb.create(canvas)`, then
//   `rook.connect(socket, name, reopen)` with the wrapper's socket.
//
// `?stats` shows frame times and traffic; `window.rook` is the game, for
// the console and tests. Enter or / opens chat.
import init, { RookWeb } from "./rook_web.js";

const overlay = document.getElementById("overlay");
const canvas = document.getElementById("game");
const chatLog = document.getElementById("chat-log");
const chatInput = document.getElementById("chat-input");
const params = new URLSearchParams(location.search);

function fail(message) {
  overlay.textContent = message;
  console.error(message);
}

// An open WebSocket to `url`, frames as ArrayBuffers.
function openSocket(url) {
  return new Promise((resolve, reject) => {
    const ws = new WebSocket(url);
    ws.binaryType = "arraybuffer";
    ws.addEventListener("open", () => {
      // The newest socket, for tests (closing it as a server would).
      window.rookSocket = ws;
      resolve(ws);
    }, { once: true });
    ws.addEventListener("error", () => reject(new Error(`couldn't connect to ${url}`)), { once: true });
  });
}

// Chat: Enter or / on the game opens the box; while it has focus, keys
// type there and don't reach the game (the canvas loses focus, which
// also lets go of whatever was held). Enter sends, Escape cancels.
function setUpChat(rook) {
  canvas.addEventListener("keydown", (e) => {
    if (e.code === "Enter" || e.code === "Slash") {
      e.preventDefault();
      e.stopImmediatePropagation();
      chatInput.hidden = false;
      chatInput.focus();
    }
  }, { capture: true });
  chatInput.addEventListener("keydown", (e) => {
    if (e.code === "Enter" || e.code === "Escape") {
      e.preventDefault();
      if (e.code === "Enter") rook.chat(chatInput.value);
      chatInput.value = "";
      chatInput.hidden = true;
      canvas.focus();
    }
  });
}

function showChat(rook) {
  for (const line of rook.take_chat()) {
    const div = document.createElement("div");
    div.textContent = line;
    chatLog.append(div);
    while (chatLog.children.length > 8) chatLog.firstChild.remove();
    // Lines fade after a while.
    setTimeout(() => div.classList.add("old"), 15000);
  }
}

async function main() {
  if (!navigator.gpu) {
    fail("Rook needs WebGPU: use a recent Chrome, Edge, Safari or Firefox.");
    return;
  }
  await init();
  let rook;
  try {
    rook = await RookWeb.create(canvas);
    window.rook = rook;
    // Captured ahead of the game's own key handling, so Enter opens chat.
    setUpChat(rook);
    const dev = params.get("dev");
    if (dev && !params.has("local")) {
      const name = params.get("name") || "Player";
      rook.connect(await openSocket(dev), name, () => openSocket(dev));
    } else {
      rook.play_local();
    }
  } catch (e) {
    fail(String(e));
    return;
  }
  overlay.textContent = "";
  const stats = params.has("stats");
  setInterval(() => {
    const lines = [];
    const status = rook.status();
    if (status) lines.push(status);
    if (stats) lines.push(rook.gpu(), rook.frame_stats());
    overlay.textContent = lines.join("\n");
    showChat(rook);
  }, 250);
}

main().catch((e) => fail(`Rook failed to start: ${e}`));
