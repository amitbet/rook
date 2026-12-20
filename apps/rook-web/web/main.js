// Starts Rook in the page: the wasm-bindgen glue loads the module, and
// Rust runs the rest (input, frames, drawing). `?stats` shows frame
// times; `window.rook` is the game, for the console and tests.
import init, { RookWeb } from "./rook_web.js";

const overlay = document.getElementById("overlay");
const canvas = document.getElementById("game");

function fail(message) {
  overlay.textContent = message;
  console.error(message);
}

async function main() {
  if (!navigator.gpu) {
    fail("Rook needs WebGPU: use a recent Chrome, Edge, Safari or Firefox.");
    return;
  }
  await init();
  try {
    window.rook = await RookWeb.start(canvas);
  } catch (e) {
    fail(String(e));
    return;
  }
  overlay.textContent = "";
  // What Rust says over the game (a lost GPU, being recovered or not),
  // and with `?stats` the frame times.
  const stats = new URLSearchParams(location.search).has("stats");
  setInterval(() => {
    const lines = [];
    const status = window.rook.status();
    if (status) lines.push(status);
    if (stats) lines.push(window.rook.gpu(), window.rook.frame_stats());
    overlay.textContent = lines.join("\n");
  }, 500);
}

main().catch((e) => fail(`Rook failed to start: ${e}`));
