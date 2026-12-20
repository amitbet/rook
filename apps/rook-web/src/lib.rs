//! Rook's client in a web page (README.md): Play mode with the server in
//! the same WebAssembly instance, drawn with WebGPU.
//!
//! Everything but [`web`] (the page: canvas, events, frames) and [`wasi`]
//! (what the C libraries linked in ask of their host) is ordinary Rust
//! that runs natively too, which is how its tests run.

pub mod chime;
pub mod input;
pub mod keys;
pub mod link;
pub mod net;
pub mod platform;
pub mod play;
pub mod stdio;

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
mod socket;
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
mod wasi;
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
mod web;

use std::sync::Arc;

use rook_content::Resolver;
use rook_content::resolver::{Config, ProviderKind};
use rook_engine::Options;
use rook_platform::endpoints::Endpoints;

use crate::link::{Link, LocalLink};
use crate::play::Play;
use rook_engine::session::host::Joined;

/// The world the page plays: the DynApp server's original sample world,
/// built by a server script, so the page carries no place file.
pub const SAMPLE: &str = include_str!("../../rook-dynapp/src/sample.luau");

/// The local player's camera and walking (`src/luau/controls.luau`).
pub const CONTROLS: &str = include_str!("luau/controls.luau");

/// The local player's name and user id.
const PLAYER: (&str, i64) = ("Player1", 1);

/// Engine options for the page: content answers from Rook's built-in
/// knowledge only (nothing reaches Roblox; nothing Roblox owns is
/// shipped) and every web domain is off.
pub fn options() -> Options {
    let endpoints = Endpoints::new(Some("off"), []);
    let config = Config {
        order: vec![ProviderKind::Defaults],
        install: None,
        packages: None,
        folders: Vec::new(),
        overrides_dir: None,
        network: false,
        api_key: None,
        endpoints: endpoints.clone(),
        cache_dir: None,
        cache_max: None,
        kept_dir: None,
    };
    Options {
        content: Some(Arc::new(Resolver::new(config))),
        endpoints: Some(Arc::new(endpoints)),
        // wasm32 addresses 4 GiB at most; Luau's share stays well under.
        memory_limit: 512 << 20,
        // Sounds load in the background as in Roblox: holding a frame
        // until they have would fetch and decode every queued file in it,
        // past the loader's per-frame budget.
        wait_for_sounds: false,
        ..Options::default()
    }
}

/// Play the sample world: a server in the page, and the local player's
/// client joined to it with the page's controls.
pub fn play_sample(options: &Options) -> Result<Play, String> {
    chime::install();
    let server = LocalLink::sample(options, SAMPLE)?;
    let (link, joined) = LocalLink::join(server, PLAYER.0, PLAYER.1).map_err(|e| e.to_string())?;
    Play::new(Box::new(link), &joined, options, &[CONTROLS])
}

/// Play on a server elsewhere: the client for the player `joined` made,
/// with the page's controls, talking through `link`.
pub fn play_remote(
    link: Box<dyn Link>,
    joined: &Joined,
    options: &Options,
) -> Result<Play, String> {
    chime::install();
    Play::new(link, joined, options, &[CONTROLS])
}

#[cfg(test)]
mod tests;
