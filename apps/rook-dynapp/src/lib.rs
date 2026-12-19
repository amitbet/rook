//! Rook's server as a DynApp-hosted WebAssembly server (README.md).

pub mod game;
mod platform;
mod server;
pub mod view;

pub use server::RookServer;

#[cfg(target_os = "wasi")]
dynapp_wasmserver::export_server!(RookServer::default());
