//! The seam between the page's client and its server. The client side
//! ([`crate::play::Play`]) only consumes what a server sends a joined
//! player ([`Joined`], then [`ToClient`]) and produces [`ToServer`]; a
//! [`Link`] carries them. [`LocalLink`] runs the server in the page, in
//! the same Wasm instance, as Studio's Play mode runs it beside the
//! client; [`crate::net::WireLink`] talks to a hosted server over a
//! WebSocket, with the client unchanged.

use rook_engine::session::host::{Joined, ServerHost, ToClient, ToServer};
use rook_engine::{DataModel, Options};
use rook_lua::{LogEntry, MessageType};

/// The server's fixed step: 60 Hz, as Rook's and Roblox's.
pub const STEP: f64 = 1.0 / 60.0;

/// The most real time one frame may stand for, in seconds: a page that
/// falls behind (a background tab, a long frame) drops the rest, as the
/// native window does. The client steps by at most this
/// ([`crate::play::Play::advance`]) and passes the same clamped time to
/// the link, so the local server drops exactly what the client drops and
/// the two clocks stay together.
pub const MAX_FRAME: f64 = 0.1;

/// Server steps one pump can take: [`MAX_FRAME`] and the remainder of the
/// last pump. Only a caller that ignores [`MAX_FRAME`] reaches it; the
/// time past it is dropped then.
const MAX_STEPS: u32 = 8;

/// The client's connection to its server. A link is made already joined:
/// whatever makes it returns the [`Joined`] the client starts from, so the
/// client never sees a half-open link.
pub trait Link {
    /// Hand a message to the server. A remote link sends it at once; the
    /// local one delivers it before its next step, as the native server
    /// thread takes everything sent before it steps.
    fn send(&mut self, msg: ToServer);

    /// Let `dt` seconds of real time pass on the link (at most
    /// [`MAX_FRAME`]) and add what the server sent meanwhile to `inbox`,
    /// oldest first. The local link steps its server by `dt` here; a
    /// remote one keeps its own time and only drains what arrived.
    fn pump(&mut self, dt: f64, inbox: &mut Vec<ToClient>);

    /// Send what [`send`](Self::send) was handed since the last call:
    /// the client calls this once per step, so a remote link sends one
    /// frame a step (the local one has nothing to send).
    fn flush(&mut self) {}

    /// What the link heard besides the game since the last call (chat,
    /// presence, errors, a closed socket).
    fn take_events(&mut self) -> Vec<crate::net::Event> {
        Vec::new()
    }

    /// Bytes each way, for a link that has a wire.
    fn traffic(&self) -> Option<crate::net::Traffic> {
        None
    }

    /// The server's script output since the last call, for the page's
    /// console. A remote server keeps its own.
    fn take_log(&mut self) -> Vec<LogEntry> {
        Vec::new()
    }

    /// The server's DataModel, where the server runs in the page (debug
    /// readouts only; the client must not depend on it).
    fn local_server(&self) -> Option<&DataModel> {
        None
    }
}

/// A server running in the page, stepped at 60 Hz from the page's frames.
#[derive(Debug)]
pub struct LocalLink {
    host: ServerHost,
    /// What the client sent since the server last stepped.
    outbox: Vec<ToServer>,
    /// Real time the server hasn't stepped yet, in seconds.
    behind: f64,
    /// The client's index on the server.
    index: usize,
}

impl LocalLink {
    /// Start a server around `server` (a DataModel whose scripts started)
    /// and join one player to it.
    pub fn join(
        server: DataModel,
        name: &str,
        user_id: i64,
    ) -> Result<(Self, Joined), rook_engine::EngineError> {
        let mut host = ServerHost::new(server);
        let (index, joined) = host.join(name, user_id)?;
        let link = Self {
            host,
            outbox: Vec::new(),
            behind: 0.0,
            index,
        };
        Ok((link, joined))
    }

    /// A server for the built-in world: an empty place with `script` run
    /// as a server script once it starts.
    pub fn sample(options: &Options, script: &str) -> Result<DataModel, String> {
        let mut server = DataModel::new(options).map_err(|e| e.to_string())?;
        server.start();
        server.run_extra_script(script)?;
        Ok(server)
    }

    /// One server frame: what the client sent goes in, the server steps,
    /// and its remote calls then its replicated changes go to `inbox`.
    fn step(&mut self, inbox: &mut Vec<ToClient>) {
        for msg in self.outbox.drain(..) {
            self.host.deliver(self.index, msg);
        }
        self.host.step();
        inbox.extend(
            self.host
                .outgoing()
                .into_iter()
                .filter(|(to, _)| *to == self.index)
                .map(|(_, msg)| msg),
        );
        inbox.extend(self.host.updates().into_iter().nth(self.index));
    }
}

impl Link for LocalLink {
    fn send(&mut self, msg: ToServer) {
        self.outbox.push(msg);
    }

    /// Steps the server by whole 60 Hz steps, keeping the fraction of a
    /// step left over for the next pump.
    fn pump(&mut self, dt: f64, inbox: &mut Vec<ToClient>) {
        self.behind = (self.behind + dt).min(f64::from(MAX_STEPS) * STEP);
        while self.behind >= STEP {
            self.behind -= STEP;
            self.step(inbox);
        }
    }

    fn take_log(&mut self) -> Vec<LogEntry> {
        self.host.server().take_log()
    }

    fn local_server(&self) -> Option<&DataModel> {
        Some(self.host.server())
    }
}

/// A log entry's level as the page's console shows it.
pub fn console_level(kind: MessageType) -> &'static str {
    match kind {
        MessageType::Output => "log",
        MessageType::Info => "info",
        MessageType::Warning => "warn",
        MessageType::Error => "error",
    }
}
