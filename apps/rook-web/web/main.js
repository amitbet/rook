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
  if (new URLSearchParams(location.search).has("stats")) {
    setInterval(() => {
      overlay.textContent = `${window.rook.gpu()}\n${window.rook.frame_stats()}`;
    }, 1000);
  }
}

main().catch((e) => fail(`Rook failed to start: ${e}`));
