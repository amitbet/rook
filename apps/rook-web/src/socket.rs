//! The page's WebSocket to a hosted server, as [`crate::net`] uses it:
//! what arrives goes into its [`Inbound`] queue (one copy out of the
//! browser's buffer), and frames go out with `send` (one copy in). The
//! socket is the page's: the DynApp wrapper opens it
//! (`appShell.servers.websocket`) and hands it over, so this only listens
//! and sends, and stops listening when dropped.

use rook_engine::session::host::Joined;
use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::*;
use web_sys::{BinaryType, CloseEvent, MessageEvent, WebSocket};

use crate::net::{Inbound, JoinState, Joining, Message, WireLink};

type Listener = Closure<dyn FnMut(web_sys::Event)>;

/// A socket the page listens to.
pub(crate) struct Socket {
    ws: WebSocket,
    inbound: Inbound,
    listeners: Vec<(&'static str, Listener)>,
}

impl std::fmt::Debug for Socket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Socket")
            .field("url", &self.ws.url())
            .finish_non_exhaustive()
    }
}

impl Socket {
    /// Listen to `ws`, an open socket.
    pub(crate) fn attach(ws: WebSocket) -> Result<Self, JsValue> {
        ws.set_binary_type(BinaryType::Arraybuffer);
        let inbound = Inbound::default();
        let mut listeners: Vec<(&'static str, Listener)> = Vec::new();
        {
            let inbound = inbound.clone();
            listeners.push((
                "message",
                Closure::new(move |e: web_sys::Event| {
                    let Ok(e) = e.dyn_into::<MessageEvent>() else {
                        return;
                    };
                    let data = e.data();
                    let message = if let Some(text) = data.as_string() {
                        Message::Text(text)
                    } else if let Ok(buffer) = data.dyn_into::<js_sys::ArrayBuffer>() {
                        Message::Binary(js_sys::Uint8Array::new(&buffer).to_vec())
                    } else {
                        return;
                    };
                    inbound.borrow_mut().push_back(message);
                }),
            ));
        }
        {
            let inbound = inbound.clone();
            listeners.push((
                "close",
                Closure::new(move |e: web_sys::Event| {
                    let Ok(e) = e.dyn_into::<CloseEvent>() else {
                        return;
                    };
                    inbound.borrow_mut().push_back(Message::Closed {
                        code: e.code(),
                        reason: e.reason(),
                    });
                }),
            ));
        }
        for (kind, listener) in &listeners {
            ws.add_event_listener_with_callback(kind, listener.as_ref().unchecked_ref())?;
        }
        Ok(Self {
            ws,
            inbound,
            listeners,
        })
    }

    pub(crate) fn send_text(&self, text: &str) {
        let _ = self.ws.send_with_str(text);
    }

    /// Start joining as `name`.
    pub(crate) fn join(&self, name: &str) -> Joining {
        let ws = self.ws.clone();
        Joining::start(
            self.inbound.clone(),
            |text| self.send_text(text),
            Box::new(move |frame| {
                let _ = ws.send_with_u8_array(&frame);
            }),
            name,
        )
    }

    /// Close the socket (the page is done with it).
    pub(crate) fn close(&self) {
        let _ = self.ws.close();
    }
}

impl Drop for Socket {
    /// Stops listening; the socket closes too (the page is done with it).
    fn drop(&mut self) {
        self.close();
        for (kind, listener) in &self.listeners {
            let _ = self
                .ws
                .remove_event_listener_with_callback(kind, listener.as_ref().unchecked_ref());
        }
    }
}

/// Joining or joined to a hosted server through the page's socket.
#[derive(Debug)]
pub(crate) struct Connection {
    pub(crate) socket: Socket,
    pub(crate) name: String,
    /// Opens a new socket to the same server (`() => Promise<WebSocket>`),
    /// for joining again after a close that asks for it; without one the
    /// page says it was disconnected.
    pub(crate) reopen: Option<js_sys::Function>,
    /// Waiting for the `Joined`; `None` once joined.
    pub(crate) joining: Option<Joining>,
}

/// What a [`Connection::poll`] brought.
#[derive(Debug)]
pub(crate) enum Polled {
    Nothing,
    Joined(Box<WireLink>, Box<Joined>),
    Failed(crate::net::Event),
}

impl Connection {
    pub(crate) fn new(socket: Socket, name: String, reopen: Option<js_sys::Function>) -> Self {
        let joining = Some(socket.join(&name));
        Self {
            socket,
            name,
            reopen,
            joining,
        }
    }

    /// Move joining along.
    pub(crate) fn poll(&mut self) -> Polled {
        let Some(joining) = self.joining.take() else {
            return Polled::Nothing;
        };
        match joining.poll() {
            JoinState::Waiting(joining) => {
                self.joining = Some(joining);
                Polled::Nothing
            }
            JoinState::Joined(link, joined) => Polled::Joined(link, joined),
            JoinState::Failed(event) => Polled::Failed(event),
        }
    }
}
