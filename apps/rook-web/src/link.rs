//! The seam between the page's client and its server. The client side
//! ([`crate::play::Play`]) only consumes what a server sends a joined
//! player ([`Joined`], then [`ToClient`]) and produces [`ToServer`]; a
//! [`Link`] carries them. [`LocalLink`] runs the server in the page, in
//! the same Wasm instance, as Studio's Play mode runs it beside the
//! client; a link over a WebSocket to a hosted server is the other
//! implementation this leaves room for, with the client unchanged.

use rook_engine::session::host::{Joined, ServerHost, ToClient, ToServer};
use rook_engine::{DataModel, Options};
use rook_lua::{LogEntry, MessageType};

/// The server's fixed step: 60 Hz, as Rook's and Roblox's.
pub const STEP: f64 = 1.0 / 60.0;

/// Server steps taken at most in one [`Link::pump`]: a page that falls
/// behind (a background tab, a long frame) drops time rather than
/// spiralling, as the native server thread does past its lag limit.
const MAX_STEPS: u32 = 4;

/// The client's connection to its server. A link is made already joined:
/// whatever makes it returns the [`Joined`] the client starts from, so the
/// client never sees a half-open link.
pub trait Link {
    /// Hand a message to the server. A remote link sends it at once; the
    /// local one delivers it before its next step, as the native server
    /// thread takes everything sent before it steps.
    fn send(&mut self, msg: ToServer);

    /// Let `dt` seconds of real time pass on the link and add what the
    /// server sent meanwhile to `inbox`, oldest first. The local link
    /// steps its server here; a remote one only drains what arrived.
    fn pump(&mut self, dt: f64, inbox: &mut Vec<ToClient>);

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

    fn pump(&mut self, dt: f64, inbox: &mut Vec<ToClient>) {
        self.behind += dt;
        let mut steps = 0;
        while self.behind >= STEP {
            if steps == MAX_STEPS {
                self.behind = 0.0;
                break;
            }
            self.behind -= STEP;
            steps += 1;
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
