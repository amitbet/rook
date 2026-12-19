//! The platform a DynApp-hosted server gives Rook: one thread, no files,
//! no network and no clipboard or credential store. The place arrives as
//! bytes, content requests answer locally, and every web domain is off, so
//! nothing the engine does reaches outside the sandbox.

use std::io::{self, Write};
use std::path::Path;

use rook_platform::Platform;
use rook_platform::clipboard::Clipboard;
use rook_platform::credentials::Credentials;
use rook_platform::files::{Entry, Files};
use rook_platform::network::{Network, Request, Response};
use rook_platform::parallel::Serial;
use rook_platform::threads::Threads;

/// Install the sandbox platform, once per process. Rapier's Rayon pool is
/// made first, on this thread alone (`rook_physics::size_worker_pool`).
pub(crate) fn install() {
    rook_physics::size_worker_pool(1);
    let _ = rook_platform::install(Platform {
        files: Box::new(NoFiles),
        workers: Box::new(Serial),
        threads: Box::new(NoThreads),
        network: Box::new(Offline),
        clipboard: Box::new(NoClipboard),
        credentials: Box::new(NoCredentials),
    });
}

fn unsupported() -> io::Error {
    io::Error::new(
        io::ErrorKind::Unsupported,
        "not available in a hosted server",
    )
}

#[derive(Debug)]
struct NoFiles;

impl Files for NoFiles {
    fn read(&self, _: &Path) -> io::Result<Vec<u8>> {
        Err(io::ErrorKind::NotFound.into())
    }
    fn write(&self, _: &Path, _: &[u8]) -> io::Result<()> {
        Err(unsupported())
    }
    fn create(&self, _: &Path) -> io::Result<Box<dyn Write + Send>> {
        Err(unsupported())
    }
    fn create_dir_all(&self, _: &Path) -> io::Result<()> {
        Err(unsupported())
    }
    fn list(&self, _: &Path) -> io::Result<Vec<Entry>> {
        Err(io::ErrorKind::NotFound.into())
    }
    fn remove_file(&self, _: &Path) -> io::Result<()> {
        Err(unsupported())
    }
    fn rename(&self, _: &Path, _: &Path) -> io::Result<()> {
        Err(unsupported())
    }
    fn exists(&self, _: &Path) -> bool {
        false
    }
}

#[derive(Debug)]
struct NoThreads;

impl Threads for NoThreads {
    fn spawn(&self, _: &str, _: Box<dyn FnOnce() + Send>) -> io::Result<()> {
        Err(unsupported())
    }
}

#[derive(Debug)]
struct Offline;

impl Network for Offline {
    fn send(&self, request: &Request<'_>) -> Result<Response, String> {
        Err(format!("{} is offline in a hosted server", request.url))
    }
}

#[derive(Debug)]
struct NoClipboard;

impl Clipboard for NoClipboard {
    fn text(&self) -> Option<String> {
        None
    }
    fn set_text(&self, _: &str) {}
}

#[derive(Debug)]
struct NoCredentials;

impl Credentials for NoCredentials {
    fn get(&self, _: &str) -> io::Result<Option<String>> {
        Ok(None)
    }
    fn set(&self, _: &str, _: &str) -> io::Result<()> {
        Err(unsupported())
    }
    fn clear(&self, _: &str) -> io::Result<bool> {
        Ok(false)
    }
}
