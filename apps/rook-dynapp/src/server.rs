//! The DynApp side: HTTP routes to choose the place, the `/play`
//! WebSocket viewers connect to, and the tick that runs the world.
//!
//! - `GET /api/status`: the place, players and the last load error.
//! - `PUT /api/place?name=<file name>`: the body is a place file; it
//!   replaces the running world, which every viewer rejoins.
//! - `DELETE /api/place`: back to the sample world.
//! - WebSocket `/play`: the viewer protocol (`view.rs`, `game.rs`), and
//!   full Rook clients' binary session protocol (README.md#full-clients).

use dynapp_wasmserver::host::{blobs, log, ws};
use dynapp_wasmserver::{Context, Error, Request, Response, Server, TickContext, WsEvent, WsReply};
use serde_json::json;

use crate::game::{Frame, Game, Out};

const PLACE_BLOB: &str = "place";
const NAME_BLOB: &str = "place-name";
/// Close code telling viewers the world was replaced (rejoin).
const WORLD_CHANGED: u16 = 4001;
/// Close code for a connection a frame couldn't be sent to. The agent may
/// have closed it already (1008, its outbound queue full): clients rejoin
/// on either.
const SEND_FAILED: u16 = 4002;
/// Largest place file accepted (the agent's request body limit).
const MAX_PLACE: usize = 16 << 20;

#[derive(Debug, Default)]
pub struct RookServer {
    game: Option<Game>,
    place_name: Option<String>,
    error: Option<String>,
}

impl RookServer {
    fn game(&mut self) -> &mut Game {
        if self.game.is_none() {
            self.load_saved();
        }
        self.game.as_mut().expect("loaded")
    }

    /// The uploaded place if there is one and it loads, else the sample.
    fn load_saved(&mut self) {
        let saved = blobs::get(PLACE_BLOB).ok().flatten();
        if let Some(blob) = saved {
            let name = blobs::get(NAME_BLOB)
                .ok()
                .flatten()
                .and_then(|b| String::from_utf8(b.data).ok());
            match Game::new(Some(&blob.data)) {
                Ok(game) => {
                    self.game = Some(game);
                    self.place_name = name;
                    self.error = None;
                    self.flush_logs();
                    return;
                }
                Err(e) => self.error = Some(format!("the saved place did not load: {e}")),
            }
        }
        self.game = Some(Game::new(None).unwrap_or_else(|e| panic!("sample world: {e}")));
        self.place_name = None;
        self.flush_logs();
    }

    fn flush_logs(&mut self) {
        if let Some(game) = &mut self.game {
            for line in game.logs.drain(..) {
                log(line.level, &line.text);
            }
        }
    }

    fn status(&mut self) -> serde_json::Value {
        let game = self.game();
        let players = game.players();
        json!({
            "place": self.place_name.clone(),
            "sample": self.place_name.is_none(),
            "players": players,
            "error": self.error,
        })
    }

    /// Swap in a new world; everyone connected is asked to rejoin.
    fn replace(&mut self, game: Game, name: Option<String>) {
        if let Some(old) = &self.game {
            for conn in old.connections() {
                let _ = ws::close(&conn, WORLD_CHANGED);
            }
        }
        self.game = Some(game);
        self.place_name = name;
        self.error = None;
        self.flush_logs();
    }

    /// Send each frame in order. A connection a send fails on (closed, or
    /// too slow to take more) is closed and leaves the game: what it
    /// missed of the replication stream can't be sent again, so carrying
    /// on would leave it out of step with the world.
    fn send(&mut self, mut outs: Vec<Out>) {
        let mut dropped: Vec<String> = Vec::new();
        while !outs.is_empty() {
            let mut failed = Vec::new();
            for out in outs {
                if dropped.contains(&out.conn) || failed.contains(&out.conn) {
                    continue;
                }
                let sent = match &out.frame {
                    Frame::Text(text) => ws::send(&out.conn, text),
                    Frame::Binary(bytes) => ws::send_binary(&out.conn, bytes),
                };
                if let Err(e) = sent {
                    log("warn", &format!("send to {}: {}", out.conn, e.message));
                    failed.push(out.conn);
                }
            }
            outs = Vec::new();
            for conn in failed {
                let _ = ws::close(&conn, SEND_FAILED);
                if let Some(game) = &mut self.game {
                    outs.extend(game.close(&conn));
                }
                dropped.push(conn);
            }
            self.flush_logs();
        }
    }
}

impl Server for RookServer {
    fn handle(&mut self, req: Request, ctx: Context) -> Result<Response, Error> {
        let owner = ctx.user.as_ref().is_some_and(|u| u.role == "owner");
        if req.method != "GET" && !owner {
            return Ok(Response::json(
                403,
                &json!({"error":"only the server's owner can change the world"}),
            ));
        }
        match (req.method.as_str(), req.path.as_str()) {
            ("GET", "/api/status") => Ok(Response::json(200, &self.status())),
            ("PUT", "/api/place") => {
                let bytes = req.bytes()?;
                if bytes.is_empty() || bytes.len() > MAX_PLACE {
                    return Ok(Response::json(
                        413,
                        &json!({"error":"a place file up to 16 MiB"}),
                    ));
                }
                let name = req
                    .query
                    .get("name")
                    .cloned()
                    .filter(|n| !n.is_empty())
                    .unwrap_or_else(|| "place".into());
                let name: String = name.chars().take(120).collect();
                let game = match Game::new(Some(&bytes)) {
                    Ok(game) => game,
                    Err(e) => {
                        return Ok(Response::json(
                            422,
                            &json!({"error":format!("not a place Rook can load: {e}")}),
                        ));
                    }
                };
                blobs::put(PLACE_BLOB, &bytes, "application/octet-stream")?;
                blobs::put(NAME_BLOB, name.as_bytes(), "text/plain")?;
                self.replace(game, Some(name));
                Ok(Response::json(200, &self.status()))
            }
            ("DELETE", "/api/place") => {
                let game = Game::new(None).map_err(Error::new)?;
                blobs::delete(PLACE_BLOB)?;
                blobs::delete(NAME_BLOB)?;
                self.replace(game, None);
                Ok(Response::json(200, &self.status()))
            }
            _ => Ok(Response::json(404, &json!({"error":"not found"}))),
        }
    }

    fn websocket_enabled(&self) -> bool {
        true
    }

    fn websocket(&mut self, event: WsEvent) -> Result<Option<WsReply>, Error> {
        let outs = match event.event.as_str() {
            "open" => {
                self.game().open(&event.conn_id);
                return Ok(Some(WsReply {
                    accept: true,
                    ..Default::default()
                }));
            }
            "message" => match &event.binary {
                None => {
                    let text = event.text.clone();
                    self.game().message(&event.conn_id, &text)
                }
                Some(bytes) => self.game().binary(&event.conn_id, bytes),
            },
            "close" => self.game().close(&event.conn_id),
            _ => Vec::new(),
        };
        self.flush_logs();
        self.send(outs);
        Ok(None)
    }

    fn on_tick(&mut self, ctx: TickContext) -> Result<bool, Error> {
        let game = self.game();
        if !game.has_connections() {
            return Ok(true);
        }
        let outs = game.tick(ctx.dt_ms as f64 / 1000.0);
        self.flush_logs();
        self.send(outs);
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use dynapp_wasmserver::host::set_test_host;
    use serde_json::Value;

    use super::*;

    fn event(kind: &str, conn: &str, text: &str) -> WsEvent {
        WsEvent {
            event: kind.to_owned(),
            conn_id: conn.to_owned(),
            text: text.to_owned(),
            ..Default::default()
        }
    }

    #[test]
    fn a_connection_a_frame_cannot_reach_is_closed_and_leaves() {
        // The agent refuses binary frames to "a" (as it does over its
        // send budget) and takes everything else.
        let closed = Rc::new(RefCell::new(Vec::new()));
        let seen = Rc::clone(&closed);
        set_test_host(move |op, args| {
            let args: Value = serde_json::from_slice(args).expect("json");
            if op == "ws.send" && args["connId"] == "a" && args.get("bytes").is_some() {
                return br#"{"error":{"code":"Busy","message":"over budget"}}"#.to_vec();
            }
            if op == "ws.close" {
                let conn = args["connId"].as_str().unwrap_or_default().to_owned();
                seen.borrow_mut().push((conn, args["code"].as_u64()));
            }
            br#"{"result":null}"#.to_vec()
        });
        let mut server = RookServer::default();
        for conn in ["a", "b"] {
            server.websocket(event("open", conn, "")).expect("open");
        }
        let full = json!({
            "t":"join","name":"A","client":"rook",
            "wire":rook_engine::session::wire::VERSION,
            "db":format!("{:016x}", rook_engine::session::wire::database_fingerprint()),
        });
        server
            .websocket(event("message", "b", r#"{"t":"join","name":"B"}"#))
            .expect("join");
        server
            .websocket(event("message", "a", &full.to_string()))
            .expect("join");
        assert_eq!(
            *closed.borrow(),
            [("a".to_owned(), Some(u64::from(SEND_FAILED)))]
        );
        assert_eq!(server.game().players(), ["B"]);
    }
}
