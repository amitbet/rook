//! The thread that writes printed lines to the terminal and the log file.
//!
//! A terminal write is slow on Windows consoles and the log file flushes
//! every line, so a game that prints or errors every frame would pay both
//! in frame time if the printing thread wrote them itself. Lines go
//! through a channel instead, in the order they were printed. Lines
//! already waiting go to the terminal in one write: a prompt redraws
//! itself after each write, so a burst of output costs it one redraw.

use std::sync::mpsc::{self, Receiver, Sender, SyncSender};
use std::sync::{Mutex, OnceLock};

enum Job {
    /// A line with its color codes, for the log file and, if `terminal`,
    /// the terminal.
    Line { text: String, terminal: bool },
    /// Answer once every line sent before it is written.
    Flush(SyncSender<()>),
}

static JOBS: OnceLock<Option<Mutex<Sender<Job>>>> = OnceLock::new();

/// The output thread's inbox; `None` on a platform without threads (a
/// browser), where lines are written as they're printed.
fn jobs() -> Option<&'static Mutex<Sender<Job>>> {
    JOBS.get_or_init(|| {
        let (tx, rx) = mpsc::channel();
        match rook_platform::get()
            .threads
            .spawn("rook-output", Box::new(move || write(&rx)))
        {
            Ok(()) => Some(Mutex::new(tx)),
            Err(e) if e.kind() == std::io::ErrorKind::Unsupported => None,
            Err(e) => panic!("start the output thread: {e}"),
        }
    })
    .as_ref()
}

fn send(job: Job) -> bool {
    let Some(jobs) = jobs() else {
        // No thread to hand it to: written here, and flushes are at once.
        if let Job::Line { text, terminal } = job {
            crate::logging::record(&text);
            if terminal {
                super::show(text, true);
            }
        }
        return false;
    };
    jobs.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .send(job)
        .is_ok()
}

/// Queue a line for the log file and, if `terminal`, the terminal.
pub(super) fn line(text: String, terminal: bool) {
    send(Job::Line { text, terminal });
}

/// Wait until every line printed so far is written. Returns at once if
/// the output thread has died (a panicking prompt), since nothing is left
/// to wait for.
pub fn flush() {
    let (tx, rx) = mpsc::sync_channel(1);
    if send(Job::Flush(tx)) {
        let _ = rx.recv();
    }
}

fn write(rx: &Receiver<Job>) {
    // Read once: an environment lookup per line costs more than the line.
    let no_color = std::env::var_os("NO_COLOR").is_some();
    let mut next = rx.recv().ok();
    while next.is_some() {
        let mut shown = String::new();
        let mut flush = None;
        // Up to a flush, which answers once what came before it is written.
        while let Some(job) = next.take() {
            match job {
                Job::Line { text, terminal } => {
                    crate::logging::record(&text);
                    if terminal {
                        if !shown.is_empty() {
                            shown.push('\n');
                        }
                        shown.push_str(&text);
                    }
                    next = rx.try_recv().ok();
                }
                Job::Flush(done) => flush = Some(done),
            }
        }
        if !shown.is_empty() {
            super::show(shown, no_color);
        }
        if let Some(done) = flush {
            let _ = done.send(());
        }
        next = rx.recv().ok();
    }
}
