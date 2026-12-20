//! The platform a web page gives Rook: one thread, files in memory, no
//! network yet, a clipboard of its own and no credential store.
//!
//! - **Threads.** The page's main thread is the only one (no
//!   SharedArrayBuffer, which needs cross-origin isolation): workers run
//!   serially, `threads.spawn` fails, and what Rook runs on threads
//!   natively falls back to running in the frame (the content loader
//!   fetches and decodes in [`rook_content::Loader::poll`], the output
//!   writer prints as lines come, sounds decode at once).
//! - **Files.** In memory for the page's life: settings a run saves are
//!   kept until the tab closes. Nothing reads a place from disk; the page
//!   hands bytes in.
//! - **Network.** Every request fails cleanly (as offline): content comes
//!   from Rook's built-in knowledge only and every web domain is off. A
//!   `fetch`-backed network needs an async answer the engine's blocking
//!   `send` can't wait for on the main thread.
//! - **Clipboard.** TextBox copy and paste within the page; the system
//!   clipboard's API is async and asks permission.

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use rook_platform::Platform;
use rook_platform::clipboard::Clipboard;
use rook_platform::credentials::Credentials;
use rook_platform::files::{Entry, Files};
use rook_platform::network::{Network, Request, Response};
use rook_platform::parallel::Serial;
use rook_platform::threads::Threads;
use rustc_hash::FxHashMap;

/// Install the page's platform, once per process. Rapier's Rayon pool is
/// made first, on this thread alone (`rook_physics::size_worker_pool`).
pub fn install() {
    rook_physics::size_worker_pool(1);
    let _ = rook_platform::install(Platform {
        files: Box::new(MemoryFiles::default()),
        workers: Box::new(Serial),
        threads: Box::new(NoThreads),
        network: Box::new(Offline),
        clipboard: Box::new(PageClipboard::default()),
        credentials: Box::new(NoCredentials),
    });
}

fn unsupported() -> io::Error {
    io::Error::new(io::ErrorKind::Unsupported, "not available in a web page")
}

type Store = Arc<Mutex<FxHashMap<PathBuf, Vec<u8>>>>;

fn lock(store: &Store) -> std::sync::MutexGuard<'_, FxHashMap<PathBuf, Vec<u8>>> {
    store.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Files held in memory, by path. Folders exist implicitly.
#[derive(Debug, Default)]
struct MemoryFiles {
    files: Store,
}

impl Files for MemoryFiles {
    fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        lock(&self.files)
            .get(path)
            .cloned()
            .ok_or_else(|| io::ErrorKind::NotFound.into())
    }

    fn write(&self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        lock(&self.files).insert(path.to_owned(), bytes.to_vec());
        Ok(())
    }

    fn create(&self, path: &Path) -> io::Result<Box<dyn Write + Send>> {
        lock(&self.files).insert(path.to_owned(), Vec::new());
        Ok(Box::new(Appender {
            files: self.files.clone(),
            path: path.to_owned(),
        }))
    }

    fn create_dir_all(&self, _: &Path) -> io::Result<()> {
        Ok(())
    }

    fn list(&self, dir: &Path) -> io::Result<Vec<Entry>> {
        Ok(lock(&self.files)
            .iter()
            .filter(|(path, _)| path.parent() == Some(dir))
            .map(|(path, bytes)| Entry {
                path: path.clone(),
                is_file: true,
                modified: rook_platform::time::UNIX_EPOCH,
                len: bytes.len() as u64,
            })
            .collect())
    }

    fn remove_file(&self, path: &Path) -> io::Result<()> {
        lock(&self.files)
            .remove(path)
            .map(drop)
            .ok_or_else(|| io::ErrorKind::NotFound.into())
    }

    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        let mut files = lock(&self.files);
        let bytes = files.remove(from).ok_or(io::ErrorKind::NotFound)?;
        files.insert(to.to_owned(), bytes);
        Ok(())
    }

    fn exists(&self, path: &Path) -> bool {
        lock(&self.files).contains_key(path)
    }
}

/// A file being written as it goes ([`Files::create`]).
#[derive(Debug)]
struct Appender {
    files: Store,
    path: PathBuf,
}

impl Write for Appender {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        lock(&self.files)
            .entry(self.path.clone())
            .or_default()
            .extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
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
        Err(format!("{} is offline in a web page", request.url))
    }
}

/// The page's own clipboard, shared by its TextBoxes.
#[derive(Debug, Default)]
struct PageClipboard {
    text: Mutex<Option<String>>,
}

impl Clipboard for PageClipboard {
    fn text(&self) -> Option<String> {
        self.text
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn set_text(&self, text: &str) {
        *self.text.lock().unwrap_or_else(PoisonError::into_inner) = Some(text.to_owned());
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_files_round_trip() {
        let files = MemoryFiles::default();
        let dir = Path::new("/data");
        let a = dir.join("a.json");
        files.write(&a, b"{}").unwrap();
        let mut log = files.create(&dir.join("run.log")).unwrap();
        log.write_all(b"one\n").unwrap();
        log.write_all(b"two\n").unwrap();
        assert_eq!(files.read(&a).unwrap(), b"{}");
        assert_eq!(files.read(&dir.join("run.log")).unwrap(), b"one\ntwo\n");
        assert_eq!(files.list(dir).unwrap().len(), 2);
        files.rename(&a, &dir.join("b.json")).unwrap();
        assert!(!files.exists(&a));
        files.remove_file(&dir.join("b.json")).unwrap();
        assert_eq!(files.list(dir).unwrap().len(), 1);
    }
}
