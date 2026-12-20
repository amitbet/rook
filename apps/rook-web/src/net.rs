//! A play session with a server elsewhere, over a WebSocket the page
//! owns (`rook_engine::session::wire`, and the protocol in
//! `apps/rook-dynapp/README.md#full-clients`). Nothing here touches the
//! browser: the page's socket pushes what arrives into an [`Inbound`]
//! queue and sends what a [`Sink`] is handed, so this runs natively in
//! tests against the real server's game.
//!
//! A connection starts [`Joining`]: the join message goes out, the
//! server's text welcome and its binary `Joined` frame come back, and
//! [`Joining::poll`] hands over a [`WireLink`] and that `Joined` to build
//! the client from. From then on the link carries the session: each
//! binary frame (joined from its pieces by a [`Reassembler`]) is that
//! tick's [`ToClient`] batch, and what the client sends goes out as one
//! [`ToServer`] frame per client step.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

use rook_engine::session::host::{Joined, ToClient, ToServer};
use rook_engine::session::wire::{self, Reassembler};
use serde_json::{Value as Json, json};

use crate::link::Link;

/// A message as the socket delivers it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Message {
    Text(String),
    Binary(Vec<u8>),
    /// The socket closed, with its close code and reason.
    Closed {
        code: u16,
        reason: String,
    },
}

/// What the socket delivered and the session hasn't read yet, oldest
/// first. The page's socket pushes; the frame drains.
pub type Inbound = Rc<RefCell<VecDeque<Message>>>;

/// Where frames for the server go: the page's socket.
pub type Sink = Box<dyn FnMut(Vec<u8>)>;

/// The largest frame the client joins from pieces: a large place's
/// `Joined` is the biggest frame there is.
const MAX_FRAME_BYTES: usize = 256 << 20;

/// Close codes the server closes with when the client should join again:
/// the world was replaced (a new place), or a frame couldn't be sent
/// (the client missed part of the replication stream; the agent says the
/// same with 1008 when its queue overflows).
pub const WORLD_REPLACED: u16 = 4001;
pub const SEND_FAILED: u16 = 4002;
pub const POLICY: u16 = 1008;

/// Whether a socket closed with `code` should be joined again.
pub fn rejoins(code: u16) -> bool {
    matches!(code, WORLD_REPLACED | SEND_FAILED | POLICY)
}

/// The most messages and bytes the page queues for the session before
/// it gives up on it: the session reads the queue every frame, and while
/// the page is hidden on a timer, so a queue this long means it stopped
/// reading (two minutes of 30 Hz batches, or a frame the largest a
/// `Joined` may be). Unbounded, a stalled page would keep every batch the
/// server sends until the tab runs out of memory.
pub const MAX_QUEUED_MESSAGES: usize = 3600;
pub const MAX_QUEUED_BYTES: usize = MAX_FRAME_BYTES;

/// Why the page closes a session it stopped reading, with [`POLICY`] so
/// it joins again, as when the agent's own queue overflows.
pub const FELL_BEHIND: &str = "Rook fell behind the server";

impl Message {
    fn bytes(&self) -> usize {
        match self {
            Self::Text(text) => text.len(),
            Self::Binary(bytes) => bytes.len(),
            Self::Closed { reason, .. } => reason.len(),
        }
    }
}

/// What the page's socket delivered, put into the [`Inbound`] queue in the
/// order it arrived, though some of it is read later than the rest: a
/// socket may deliver binary messages as `Blob`s, which are read
/// asynchronously, so what follows one waits for it ([`hold`](Self::hold)
/// and [`fill`](Self::fill)). The queue is bounded
/// ([`MAX_QUEUED_MESSAGES`]); nothing is queued after the socket closed.
#[derive(Debug, Default)]
pub struct Arrivals {
    inbound: Inbound,
    /// Messages behind one still being read, oldest first.
    held: VecDeque<Held>,
    /// The ticket of `held`'s first entry.
    first: u64,
    closed: bool,
}

/// A message [`Arrivals`] holds back.
#[derive(Debug)]
enum Held {
    /// Still being read.
    Reading,
    /// Read: the message, or `None` if it couldn't be.
    Read(Option<Message>),
}

/// What [`Arrivals`] did with a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Arrived {
    /// Queued (or held behind one being read), or dropped as it came
    /// after the close.
    Kept,
    /// The queue was full: it was emptied and ends with a close
    /// ([`FELL_BEHIND`]); the socket should be closed too.
    Overflowed,
}

impl Arrivals {
    /// The queue the session reads.
    pub fn inbound(&self) -> Inbound {
        self.inbound.clone()
    }

    /// Whether the queue ends with a close: nothing more is queued.
    pub fn closed(&self) -> bool {
        self.closed
    }

    /// Take `message`, which arrived now.
    pub fn deliver(&mut self, message: Message) -> Arrived {
        if self.held.is_empty() {
            self.queue(message)
        } else {
            self.held.push_back(Held::Read(Some(message)));
            Arrived::Kept
        }
    }

    /// Note that a message arrived now that is read later: a ticket for
    /// [`fill`](Self::fill).
    pub fn hold(&mut self) -> u64 {
        self.held.push_back(Held::Reading);
        self.first + self.held.len() as u64 - 1
    }

    /// The message `ticket` was held for has been read (`None` if it
    /// couldn't be): it, and what waited behind it, are queued.
    pub fn fill(&mut self, ticket: u64, message: Option<Message>) -> Arrived {
        let Some(at) = ticket.checked_sub(self.first) else {
            return Arrived::Kept;
        };
        match self.held.get_mut(at as usize) {
            Some(slot @ Held::Reading) => *slot = Held::Read(message),
            _ => return Arrived::Kept,
        }
        let mut arrived = Arrived::Kept;
        while let Some(Held::Read(_)) = self.held.front() {
            let Some(Held::Read(message)) = self.held.pop_front() else {
                break;
            };
            self.first += 1;
            // One that couldn't be read is left out: the session then
            // fails on the gap (a batch it can't apply), as on any bad
            // frame.
            if let Some(message) = message
                && self.queue(message) == Arrived::Overflowed
            {
                arrived = Arrived::Overflowed;
            }
        }
        arrived
    }

    fn queue(&mut self, message: Message) -> Arrived {
        if self.closed {
            return Arrived::Kept;
        }
        let mut inbound = self.inbound.borrow_mut();
        let closing = matches!(message, Message::Closed { .. });
        let bytes: usize = inbound.iter().map(Message::bytes).sum();
        if !closing
            && (inbound.len() >= MAX_QUEUED_MESSAGES || bytes + message.bytes() > MAX_QUEUED_BYTES)
        {
            inbound.clear();
            inbound.push_back(Message::Closed {
                code: POLICY,
                reason: FELL_BEHIND.to_owned(),
            });
            self.closed = true;
            self.first += self.held.len() as u64;
            self.held.clear();
            return Arrived::Overflowed;
        }
        self.closed = closing;
        inbound.push_back(message);
        Arrived::Kept
    }
}

/// What the session tells the page besides the game.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    Chat {
        from: String,
        text: String,
    },
    /// Someone joined (`true`) or left.
    Presence {
        name: String,
        joined: bool,
    },
    /// The server reported an error (a frame it couldn't read).
    Error(String),
    /// The socket closed.
    Closed {
        code: u16,
        reason: String,
    },
    /// The server can't play with this client (its version): what to
    /// tell the player. Joining again wouldn't help.
    Incompatible(String),
}

/// What the page says when a server answers the join as a viewer's: one
/// from before full clients (Rook Server 0.1 and 0.2) ignores
/// `"client":"rook"` and welcomes without `"wire"`, then streams the
/// viewer's frames, which aren't the wire's.
pub const TOO_OLD: &str =
    "This Rook Server is too old for Rook Client: update Rook Server to 0.3 or later.";

/// Why a welcome means the server can't play with this client, if it
/// does: it named no wire version (too old), or another one.
fn incompatible(welcome: &Json) -> Option<String> {
    match welcome["wire"].as_u64() {
        None => Some(TOO_OLD.to_owned()),
        Some(v) if v == u64::from(wire::VERSION) => None,
        Some(v) => Some(format!(
            "This Rook Server speaks wire protocol {v} and this Rook Client {}: update the older of the two.",
            wire::VERSION
        )),
    }
}

/// The text that joins a game as `name`, as a full Rook client of this
/// build's wire version and reflection database.
pub fn join_message(name: &str) -> String {
    json!({
        "t": "join",
        "name": name,
        "client": "rook",
        "wire": wire::VERSION,
        "db": format!("{:016x}", wire::database_fingerprint()),
    })
    .to_string()
}

/// The chat message that says `text`.
pub fn chat_message(text: &str) -> String {
    json!({"t": "chat", "text": text}).to_string()
}

/// A text message as an [`Event`], if it's one the page shows.
fn text_event(text: &str) -> Option<Event> {
    let msg: Json = serde_json::from_str(text).ok()?;
    let s = |key: &str| msg[key].as_str().unwrap_or_default().to_owned();
    match msg["t"].as_str()? {
        "chat" => Some(Event::Chat {
            from: s("from"),
            text: s("text"),
        }),
        "joined" => Some(Event::Presence {
            name: s("name"),
            joined: true,
        }),
        "left" => Some(Event::Presence {
            name: s("name"),
            joined: false,
        }),
        "error" => Some(Event::Error(s("message"))),
        _ => None,
    }
}

/// Bytes each way since the connection opened.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Traffic {
    pub down: u64,
    pub up: u64,
}

/// A connection waiting for its `Joined`.
pub struct Joining {
    inbound: Inbound,
    sink: Sink,
    joiner: Reassembler,
    welcomed: bool,
    events: Vec<Event>,
    traffic: Traffic,
}

impl std::fmt::Debug for Joining {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Joining")
            .field("welcomed", &self.welcomed)
            .finish_non_exhaustive()
    }
}

/// How joining went, as of a [`Joining::poll`].
#[derive(Debug)]
pub enum JoinState {
    /// Still waiting.
    Waiting(Joining),
    /// Joined: the link, and the `Joined` to build the client from.
    Joined(Box<WireLink>, Box<Joined>),
    /// The server refused (its error), or the socket closed first.
    Failed(Event),
}

impl Joining {
    /// Join as `name` through a socket that's open: `send_text` sends the
    /// join message, and later frames go to `sink`.
    pub fn start(
        inbound: Inbound,
        mut send_text: impl FnMut(&str),
        sink: Sink,
        name: &str,
    ) -> Self {
        let join = join_message(name);
        send_text(&join);
        Self {
            inbound,
            sink,
            joiner: Reassembler::new(MAX_FRAME_BYTES),
            welcomed: false,
            events: Vec::new(),
            traffic: Traffic {
                down: 0,
                up: join.len() as u64,
            },
        }
    }

    /// Read what arrived: the welcome, then the `Joined` frame (in pieces
    /// or whole). Messages after the `Joined` stay queued for the link.
    pub fn poll(mut self) -> JoinState {
        loop {
            let Some(message) = self.inbound.borrow_mut().pop_front() else {
                return JoinState::Waiting(self);
            };
            match message {
                Message::Text(text) => {
                    self.traffic.down += text.len() as u64;
                    let msg: Json = serde_json::from_str(&text).unwrap_or_default();
                    match msg["t"].as_str() {
                        Some("welcome") => {
                            if let Some(why) = incompatible(&msg) {
                                return JoinState::Failed(Event::Incompatible(why));
                            }
                            self.welcomed = true;
                        }
                        Some("error") if !self.welcomed => {
                            let why = msg["message"].as_str().unwrap_or("refused").to_owned();
                            return JoinState::Failed(Event::Error(why));
                        }
                        _ => self.events.extend(text_event(&text)),
                    }
                }
                Message::Binary(bytes) => {
                    self.traffic.down += bytes.len() as u64;
                    let frame = match self.joiner.push(&bytes) {
                        Ok(Some(frame)) => frame.into_owned(),
                        Ok(None) => continue,
                        Err(e) => {
                            return JoinState::Failed(Event::Error(format!(
                                "bad Joined frame: {e}"
                            )));
                        }
                    };
                    let joined = match wire::decode_joined(&frame) {
                        Ok(joined) => joined,
                        Err(e) => {
                            return JoinState::Failed(Event::Error(format!(
                                "can't read the world: {e}"
                            )));
                        }
                    };
                    let link = WireLink {
                        inbound: self.inbound,
                        sink: self.sink,
                        joiner: self.joiner,
                        outbox: Vec::new(),
                        unsent: 0.0,
                        events: self.events,
                        traffic: self.traffic,
                    };
                    return JoinState::Joined(Box::new(link), Box::new(joined));
                }
                Message::Closed { code, reason } => {
                    return JoinState::Failed(Event::Closed { code, reason });
                }
            }
        }
    }
}

/// The session's link once joined: the server's ticks in, the client's
/// messages out, one frame per client step.
pub struct WireLink {
    inbound: Inbound,
    sink: Sink,
    joiner: Reassembler,
    outbox: Vec<ToServer>,
    /// Seconds since the last frame went up.
    unsent: f64,
    events: Vec<Event>,
    traffic: Traffic,
}

/// How often the client sends: the hosted server's tick (the agent's
/// 30 Hz). The server reads what came at each tick, so frames sent more
/// often only carry poses it never uses: of a part's poses only the
/// newest goes ([`coalesce`]).
pub const SEND_INTERVAL: f64 = 1.0 / 30.0;

/// `outbox` with each part's poses but the newest dropped. Everything
/// else keeps its order (clicks, remotes and tool moves all count).
pub fn coalesce(outbox: &mut Vec<ToServer>) {
    let mut seen = rustc_hash::FxHashSet::default();
    let mut keep: Vec<bool> = outbox
        .iter()
        .rev()
        .map(|msg| match msg {
            ToServer::Pose { part, .. } => seen.insert(*part),
            _ => true,
        })
        .collect();
    keep.reverse();
    let mut keep = keep.into_iter();
    outbox.retain(|_| keep.next().unwrap_or(true));
}

impl std::fmt::Debug for WireLink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WireLink")
            .field("traffic", &self.traffic)
            .finish_non_exhaustive()
    }
}

impl Link for WireLink {
    fn send(&mut self, msg: ToServer) {
        self.outbox.push(msg);
    }

    /// Everything that arrived, applied whatever the time: the server
    /// keeps its own clock, and the client steps by the page's.
    fn pump(&mut self, dt: f64, inbox: &mut Vec<ToClient>) {
        self.unsent += dt;
        loop {
            let Some(message) = self.inbound.borrow_mut().pop_front() else {
                return;
            };
            match message {
                Message::Text(text) => {
                    self.traffic.down += text.len() as u64;
                    self.events.extend(text_event(&text));
                }
                Message::Binary(bytes) => {
                    self.traffic.down += bytes.len() as u64;
                    let decoded = match self.joiner.push(&bytes) {
                        Ok(Some(frame)) => wire::decode_to_client(&frame),
                        Ok(None) => continue,
                        Err(e) => Err(e),
                    };
                    match decoded {
                        Ok(messages) => inbox.extend(messages),
                        // A tick the client can't read leaves it behind
                        // the server's stream: only a rejoin mends that.
                        Err(e) => self.events.push(Event::Closed {
                            code: SEND_FAILED,
                            reason: format!("a frame didn't decode: {e}"),
                        }),
                    }
                }
                Message::Closed { code, reason } => {
                    self.events.push(Event::Closed { code, reason });
                }
            }
        }
    }

    /// Sends at most every [`SEND_INTERVAL`], the newest pose of each
    /// part with everything else sent since.
    fn flush(&mut self) {
        if self.outbox.is_empty() || self.unsent < SEND_INTERVAL {
            return;
        }
        // On the server's cadence, without catching up after a long
        // frame.
        self.unsent = (self.unsent - SEND_INTERVAL).min(SEND_INTERVAL);
        coalesce(&mut self.outbox);
        let frame = wire::encode_to_server(&self.outbox);
        self.outbox.clear();
        self.traffic.up += frame.len() as u64;
        (self.sink)(frame);
    }

    fn take_events(&mut self) -> Vec<Event> {
        std::mem::take(&mut self.events)
    }

    fn traffic(&self) -> Option<Traffic> {
        Some(self.traffic)
    }
}

impl WireLink {
    /// Count a text message the page sent itself (chat).
    pub fn note_sent(&mut self, bytes: usize) {
        self.traffic.up += bytes as u64;
    }
}

#[cfg(test)]
mod tests;
