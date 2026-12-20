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
/// first ([`Queue`]). The page's socket pushes; the frame reads.
pub type Inbound = Rc<RefCell<Queue>>;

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

/// The most the page queues for a session before giving up on it, as
/// messages and as bytes: the session reads the queue every frame, and
/// while the page is hidden on a timer, so a longer queue means it fell
/// too far behind to catch up by replaying (it joins again instead).
/// Measured with 256 moving parts: a minute of 30 Hz batches (1800) is
/// 24.6 MiB and takes about 200 ms to apply, so the steady cap stays
/// near that. Joining allows a whole `Joined` (the largest frame the
/// client joins, [`MAX_FRAME_BYTES`]) and a piece more, which the
/// reassembler would hold anyway; the steady cap applies once joined.
pub const MAX_QUEUED_MESSAGES: usize = 1800;
pub const MAX_QUEUED_BYTES: usize = 24 << 20;
pub const MAX_JOINING_BYTES: usize = MAX_FRAME_BYTES + wire::MAX_PIECE;

/// The most a link applies in one [`WireLink::pump`] after its first
/// message, about 16 ms of work at the rate measured above: what's left
/// waits for the next frame rather than stalling this one.
pub const PUMP_BYTES: usize = 2 << 20;

/// Why the page closes a session it stopped reading, with [`POLICY`] so
/// it joins again, as when the agent's own queue overflows.
pub const FELL_BEHIND: &str = "Rook fell behind the server";

/// Why the page closes a session one of whose messages it couldn't read
/// (a `Blob` that failed or took too long), with [`SEND_FAILED`] so it
/// joins again: without it the replication stream has a gap.
pub const UNREADABLE: &str = "a message from the server couldn't be read";

impl Message {
    fn bytes(&self) -> usize {
        match self {
            Self::Text(text) => text.len(),
            Self::Binary(bytes) => bytes.len(),
            Self::Closed { reason, .. } => reason.len(),
        }
    }
}

/// What the page's socket delivered and the session hasn't read yet, in
/// the order it arrived, though some of it is read later than the rest:
/// a socket may deliver binary messages as `Blob`s, read asynchronously,
/// so a message waits for those before it ([`hold`](Self::hold) and
/// [`fill`](Self::fill)), its size counted from when it arrived.
///
/// Bounded ([`MAX_QUEUED_MESSAGES`], [`MAX_QUEUED_BYTES`], counted as
/// messages come and go): past either, or when a message can't be read,
/// the queue is emptied and ends with a close that joins again, and the
/// socket should be closed too ([`Arrived::Failed`]). Nothing is queued
/// after a close, and a close doesn't wait for reads still pending.
#[derive(Debug)]
pub struct Queue {
    slots: VecDeque<Slot>,
    /// The ticket of `slots`' first entry.
    first: u64,
    /// Bytes in `slots`, those being read as their size when they came.
    bytes: usize,
    max_bytes: usize,
    /// [`joined`](Self::joined) was called.
    joined: bool,
    closed: bool,
}

#[derive(Debug)]
enum Slot {
    Ready(Message),
    /// Being read; this many bytes.
    Reading(usize),
}

impl Default for Queue {
    fn default() -> Self {
        Self {
            slots: VecDeque::new(),
            first: 0,
            bytes: 0,
            max_bytes: MAX_JOINING_BYTES,
            joined: false,
            closed: false,
        }
    }
}

/// What a [`Queue`] did with a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Arrived {
    /// Queued (or reserved, while it's read), or dropped as it came after
    /// the close.
    Kept,
    /// The session failed (the queue was full, or a message couldn't be
    /// read): the queue now ends with the close that joins again, and the
    /// socket should be closed.
    Failed,
}

impl Queue {
    /// Whether the queue ends with a close: nothing more is queued.
    pub fn closed(&self) -> bool {
        self.closed
    }

    /// Messages queued or being read.
    pub fn len(&self) -> usize {
        self.slots.len()
    }

    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    /// Bytes queued or being read.
    pub fn bytes(&self) -> usize {
        self.bytes
    }

    /// The session joined: the steady cap applies from now on, to what
    /// is queued already too (what arrived while joining under the larger
    /// allowance): over it, the session fails as a full queue does.
    pub fn joined(&mut self) -> Arrived {
        self.max_bytes = MAX_QUEUED_BYTES;
        self.joined = true;
        if self.closed || (self.bytes <= self.max_bytes && self.slots.len() <= MAX_QUEUED_MESSAGES)
        {
            return Arrived::Kept;
        }
        self.fail(POLICY, FELL_BEHIND)
    }

    /// The size of the oldest message, if it has been read.
    pub fn front_bytes(&self) -> Option<usize> {
        match self.slots.front() {
            Some(Slot::Ready(message)) => Some(message.bytes()),
            _ => None,
        }
    }

    /// The oldest message, if it has been read.
    pub fn pop_front(&mut self) -> Option<Message> {
        if !matches!(self.slots.front(), Some(Slot::Ready(_))) {
            return None;
        }
        let Some(Slot::Ready(message)) = self.slots.pop_front() else {
            return None;
        };
        self.first += 1;
        self.bytes -= message.bytes();
        Some(message)
    }

    /// Take `message`, which arrived now.
    pub fn deliver(&mut self, message: Message) -> Arrived {
        if self.closed {
            return Arrived::Kept;
        }
        if let Message::Closed { .. } = message {
            if !self.joined {
                // Closed before joining: nothing queued can be used (the
                // world never arrived whole), and it may be most of a
                // large `Joined`; only the close is kept.
                self.first += self.slots.len() as u64;
                self.slots.clear();
                self.bytes = 0;
            }
            // The session is over: reads still pending (and what came
            // after them) would be joined again anyway.
            if let Some(at) = self
                .slots
                .iter()
                .position(|s| matches!(s, Slot::Reading(_)))
            {
                for slot in self.slots.drain(at..) {
                    self.bytes -= match slot {
                        Slot::Ready(m) => m.bytes(),
                        Slot::Reading(n) => n,
                    };
                }
            }
            self.closed = true;
            self.push(message);
            return Arrived::Kept;
        }
        if !self.fits(message.bytes()) {
            return self.fail(POLICY, FELL_BEHIND);
        }
        self.push(message);
        Arrived::Kept
    }

    /// Note that a message of `bytes` arrived now that is read later: a
    /// ticket for [`fill`](Self::fill), or `None` if the session failed
    /// (it doesn't fit) or is closed.
    pub fn hold(&mut self, bytes: usize) -> Option<u64> {
        if self.closed {
            return None;
        }
        if !self.fits(bytes) {
            self.fail(POLICY, FELL_BEHIND);
            return None;
        }
        self.slots.push_back(Slot::Reading(bytes));
        self.bytes += bytes;
        Some(self.first + self.slots.len() as u64 - 1)
    }

    /// The message `ticket` was held for has been read, or couldn't be
    /// (`None`: an error, or it took too long), which fails the session.
    pub fn fill(&mut self, ticket: u64, message: Option<Message>) -> Arrived {
        if self.closed {
            return Arrived::Kept;
        }
        let Some(at) = ticket.checked_sub(self.first) else {
            return Arrived::Kept;
        };
        let at = at as usize;
        let Some(&Slot::Reading(reserved)) = self.slots.get(at) else {
            return Arrived::Kept;
        };
        let Some(message) = message else {
            return self.fail(SEND_FAILED, UNREADABLE);
        };
        self.bytes = self.bytes - reserved + message.bytes();
        self.slots[at] = Slot::Ready(message);
        if self.bytes > self.max_bytes {
            return self.fail(POLICY, FELL_BEHIND);
        }
        Arrived::Kept
    }

    /// Whether one more message of `bytes` fits.
    fn fits(&self, bytes: usize) -> bool {
        self.slots.len() < MAX_QUEUED_MESSAGES && self.bytes + bytes <= self.max_bytes
    }

    fn push(&mut self, message: Message) {
        self.bytes += message.bytes();
        self.slots.push_back(Slot::Ready(message));
    }

    /// End the session: the queue is emptied and holds only the close.
    fn fail(&mut self, code: u16, reason: &str) -> Arrived {
        self.first += self.slots.len() as u64;
        self.slots.clear();
        self.bytes = 0;
        self.push(Message::Closed {
            code,
            reason: reason.to_owned(),
        });
        self.closed = true;
        Arrived::Failed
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
                    // Over the steady cap, the queue now ends with the
                    // close that joins again, which the link reads first.
                    self.inbound.borrow_mut().joined();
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

    /// What arrived (up to [`PUMP_BYTES`]), applied whatever the time: the server
    /// keeps its own clock, and the client steps by the page's.
    fn pump(&mut self, dt: f64, inbox: &mut Vec<ToClient>) {
        self.unsent += dt;
        // At most [`PUMP_BYTES`] a call (or one larger message alone): a
        // backlog is applied over a few frames, and one too long to catch
        // up on fails the session as it arrives ([`Queue`]).
        let mut applied = 0;
        loop {
            // Stop before the message that would take this call past the
            // bound; one larger than it is applied alone.
            let Some(next) = self.inbound.borrow().front_bytes() else {
                return;
            };
            if applied > 0 && applied + next > PUMP_BYTES {
                return;
            }
            let Some(message) = self.inbound.borrow_mut().pop_front() else {
                return;
            };
            applied += next.max(1);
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
