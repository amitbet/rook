//! The page's socket to a hosted server, as [`crate::net`] uses it: what
//! arrives goes into its [`Inbound`] queue (one copy out of the browser's
//! buffer, in order, bounded: [`crate::net::Queue`]), and frames go out with
//! `send` (one copy in). The socket is the page's: the DynApp wrapper
//! opens it (`appShell.servers.websocket`) and hands it over, so this
//! only listens and sends, and stops listening when dropped.
//!
//! The socket is taken by its shape, not its class: the DynApp Shell's
//! (`shared/shell/serverWebSocket.js`) relays a WebSocket through the
//! agent and is a plain object that acts like one. Its `binaryType` can't
//! be set (it delivers `ArrayBuffer`s), its events are plain objects,
//! and its `send` returns a promise that rejects when the agent can't
//! send. So the socket needs `send`, `close` and `addEventListener`, and
//! an event's `data`, `code` and `reason` are read as properties; binary
//! data may come as an `ArrayBuffer`, a view of one or a `Blob`.

use js_sys::{Function, Reflect};
use rook_engine::session::host::Joined;
use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::*;

use crate::net::{Arrived, Inbound, JoinState, Joining, Message, SEND_FAILED, WireLink};

type Listener = Closure<dyn FnMut(JsValue)>;

/// A socket the page listens to.
pub(crate) struct Socket {
    ws: JsValue,
    arrivals: Inbound,
    listeners: Vec<(&'static str, Listener)>,
    /// Called when a `send` fails later (its promise rejects).
    send_failed: Function,
}

impl std::fmt::Debug for Socket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Socket")
            .field("url", &get(&self.ws, "url").as_string())
            .finish_non_exhaustive()
    }
}

/// `value[key]`, or `undefined`.
fn get(value: &JsValue, key: &str) -> JsValue {
    Reflect::get(value, &JsValue::from_str(key)).unwrap_or(JsValue::UNDEFINED)
}

/// `value[key]`, if it's a function.
fn method(value: &JsValue, key: &str) -> Option<Function> {
    get(value, key).dyn_into::<Function>().ok()
}

/// Close `ws` (with `code` and `reason`, if given), whatever it is.
pub(crate) fn close_socket(ws: &JsValue, code_reason: Option<(u16, &str)>) {
    let Some(close) = method(ws, "close") else {
        return;
    };
    let _ = match code_reason {
        Some((code, reason)) => close.call2(ws, &code.into(), &reason.into()),
        None => close.call0(ws),
    };
}

/// Queue what a socket's message event carries.
fn deliver_data(arrivals: &Inbound, ws: &JsValue, data: &JsValue) {
    let message = if let Some(text) = data.as_string() {
        Message::Text(text)
    } else if let Some(buffer) = data.dyn_ref::<js_sys::ArrayBuffer>() {
        Message::Binary(js_sys::Uint8Array::new(buffer).to_vec())
    } else if js_sys::ArrayBuffer::is_view(data) {
        // Any view (a typed array, a DataView): its bytes, by property.
        let number = |key| get(data, key).as_f64().unwrap_or(0.0) as u32;
        let bytes = js_sys::Uint8Array::new_with_byte_offset_and_length(
            &get(data, "buffer"),
            number("byteOffset"),
            number("byteLength"),
        );
        Message::Binary(bytes.to_vec())
    } else if let Some(blob) = data.dyn_ref::<web_sys::Blob>() {
        // Read later; it counts against the queue from now, and what
        // arrives meanwhile waits behind it. A read that fails, or takes
        // longer than [`READ_TIMEOUT_MS`], fails the session.
        let Some(ticket) = arrivals.borrow_mut().hold(blob.size() as usize) else {
            overflowed(Arrived::Failed, ws);
            return;
        };
        expire_read(arrivals, ws, ticket);
        let read = wasm_bindgen_futures::JsFuture::from(blob.array_buffer());
        let (arrivals, ws) = (arrivals.clone(), ws.clone());
        wasm_bindgen_futures::spawn_local(async move {
            let message = read.await.ok().and_then(|buffer| {
                let buffer = buffer.dyn_into::<js_sys::ArrayBuffer>().ok()?;
                Some(Message::Binary(js_sys::Uint8Array::new(&buffer).to_vec()))
            });
            let arrived = arrivals.borrow_mut().fill(ticket, message);
            overflowed(arrived, &ws);
        });
        return;
    } else {
        return;
    };
    let arrived = arrivals.borrow_mut().deliver(message);
    overflowed(arrived, ws);
}

/// How long a `Blob` may take to read before the session gives up on it.
const READ_TIMEOUT_MS: i32 = 10_000;

/// Fail the session if `ticket`'s read is still pending after
/// [`READ_TIMEOUT_MS`] (filling it now does nothing if it was read).
fn expire_read(arrivals: &Inbound, ws: &JsValue, ticket: u64) {
    let (arrivals, ws) = (arrivals.clone(), ws.clone());
    let expire = Closure::once_into_js(move || {
        let arrived = arrivals.borrow_mut().fill(ticket, None);
        overflowed(arrived, &ws);
    });
    if let Some(window) = web_sys::window() {
        let _ = window.set_timeout_with_callback_and_timeout_and_arguments_0(
            expire.unchecked_ref(),
            READ_TIMEOUT_MS,
        );
    }
}

/// Close the socket when the session failed (the page fell behind, or
/// couldn't read a message): the queue now ends with the close that
/// joins again.
fn overflowed(arrived: Arrived, ws: &JsValue) {
    if arrived == Arrived::Failed {
        close_socket(
            ws,
            Some((1000, "Rook fell behind or couldn't read the server")),
        );
    }
}

/// A send failed (`why`): the session closes as the server closes it
/// when it can't send ([`SEND_FAILED`]), which joins again, and so does
/// the socket.
fn send_failed(arrivals: &Inbound, ws: &JsValue, why: &JsValue) {
    let why = why
        .dyn_ref::<js_sys::Error>()
        .map(|e| String::from(e.message()))
        .or_else(|| why.as_string())
        .unwrap_or_else(|| "the socket couldn't send".into());
    if !arrivals.borrow().closed() {
        web_sys::console::warn_1(&format!("Rook: send failed: {why}").into());
    }
    arrivals.borrow_mut().deliver(Message::Closed {
        code: SEND_FAILED,
        reason: format!("send failed: {why}"),
    });
    close_socket(ws, None);
}

impl Socket {
    /// Listen to `ws`, an open socket: a `WebSocket`, or anything with its
    /// `send`, `close` and `addEventListener` (the DynApp Shell's).
    pub(crate) fn attach(ws: JsValue) -> Result<Self, JsValue> {
        let add = method(&ws, "addEventListener");
        let (Some(add), Some(_), Some(_)) = (add, method(&ws, "send"), method(&ws, "close")) else {
            return Err(js_sys::TypeError::new(
                "Rook needs a socket with send, close and addEventListener",
            )
            .into());
        };
        // A WebSocket delivers Blobs unless told otherwise; the Shell's
        // has a read-only binaryType (it always delivers ArrayBuffers),
        // which `Reflect.set` leaves as it is rather than throwing.
        if get(&ws, "binaryType").as_string().as_deref() != Some("arraybuffer") {
            let _ = Reflect::set(&ws, &"binaryType".into(), &"arraybuffer".into());
        }
        let arrivals = Inbound::default();
        let mut listeners: Vec<(&'static str, Listener)> = Vec::new();
        {
            let (arrivals, ws) = (arrivals.clone(), ws.clone());
            listeners.push((
                "message",
                Closure::new(move |e: JsValue| deliver_data(&arrivals, &ws, &get(&e, "data"))),
            ));
        }
        {
            let arrivals = arrivals.clone();
            listeners.push((
                "close",
                Closure::new(move |e: JsValue| {
                    // 1006 is what a WebSocket says for a close it wasn't
                    // told the code of.
                    let code = get(&e, "code").as_f64().map_or(1006, |c| c as u16);
                    let reason = get(&e, "reason").as_string().unwrap_or_default();
                    arrivals
                        .borrow_mut()
                        .deliver(Message::Closed { code, reason });
                }),
            ));
        }
        for (kind, listener) in &listeners {
            add.call2(&ws, &JsValue::from_str(kind), listener.as_ref())?;
        }
        // Kept by the promises it's handed to, which may reject after the
        // socket is dropped: JavaScript owns it (one per socket).
        let send_failed = {
            let (arrivals, ws) = (arrivals.clone(), ws.clone());
            Closure::<dyn FnMut(JsValue)>::new(move |why: JsValue| {
                send_failed(&arrivals, &ws, &why);
            })
            .into_js_value()
            .unchecked_into::<Function>()
        };
        Ok(Self {
            ws,
            arrivals,
            listeners,
            send_failed,
        })
    }

    fn inbound(&self) -> Inbound {
        self.arrivals.clone()
    }

    /// Send `data`. A send that throws, or whose promise rejects later,
    /// closes the session ([`send_failed`]).
    fn send(ws: &JsValue, arrivals: &Inbound, on_fail: &Function, data: &JsValue) {
        let Some(send) = method(ws, "send") else {
            return;
        };
        match send.call1(ws, data) {
            Ok(sent) => {
                // The Shell's `send` is async: a promise (or any
                // thenable) that rejects when the agent can't send.
                if let Some(then) = method(&sent, "then") {
                    let _ = then.call2(&sent, &JsValue::UNDEFINED, on_fail);
                }
            }
            Err(why) => send_failed(arrivals, ws, &why),
        }
    }

    pub(crate) fn send_text(&self, text: &str) {
        Self::send(&self.ws, &self.arrivals, &self.send_failed, &text.into());
    }

    /// Start joining as `name`.
    pub(crate) fn join(&self, name: &str) -> Joining {
        let (ws, arrivals, on_fail) = (
            self.ws.clone(),
            self.arrivals.clone(),
            self.send_failed.clone(),
        );
        Joining::start(
            self.inbound(),
            |text| self.send_text(text),
            Box::new(move |frame| {
                let bytes = js_sys::Uint8Array::from(frame.as_slice());
                Self::send(&ws, &arrivals, &on_fail, &bytes);
            }),
            name,
        )
    }

    /// Close the socket (the page is done with it).
    pub(crate) fn close(&self) {
        close_socket(&self.ws, None);
    }
}

impl Drop for Socket {
    /// Stops listening; the socket closes too (the page is done with it).
    fn drop(&mut self) {
        self.close();
        if let Some(remove) = method(&self.ws, "removeEventListener") {
            for (kind, listener) in &self.listeners {
                let _ = remove.call2(&self.ws, &JsValue::from_str(kind), listener.as_ref());
            }
        }
    }
}

/// Joining or joined to a hosted server through the page's socket.
#[derive(Debug)]
pub(crate) struct Connection {
    pub(crate) socket: Socket,
    pub(crate) name: String,
    /// Opens a new socket to the same server (`() => Promise<socket>`),
    /// for joining again after a close that asks for it; without one the
    /// page says it was disconnected.
    pub(crate) reopen: Option<Function>,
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
    pub(crate) fn new(socket: Socket, name: String, reopen: Option<Function>) -> Self {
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
