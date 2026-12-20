//! One running place and the viewers playing in it, independent of the
//! DynApp transport: connections come in as ids and text or binary
//! messages, and each call says what to send to which connection.

use std::sync::Arc;

use glam::{Mat3, Vec3};
use rook_content::Resolver;
use rook_content::resolver::{Config, ProviderKind};
use rook_dom::InstanceId;
use rook_engine::session::host::{ServerHost, ToClient, ToServer};
use rook_engine::session::wire;
use rook_engine::{DataModel, Options};
use rook_lua::MessageType;
use rook_platform::endpoints::Endpoints;
use rook_types::CFrame;
use serde_json::{Value as Json, json};

use crate::view::{Batch, View};

/// The world the server runs when no place was uploaded.
pub const SAMPLE: &str = include_str!("sample.luau");

/// The server's fixed step, as Roblox's and Rook's.
const STEP: f64 = 1.0 / 60.0;
/// Steps taken at most in one tick: a server that falls behind drops time
/// rather than spiralling.
const MAX_STEPS: u32 = 6;
/// Longest chat line passed on.
const MAX_CHAT: usize = 200;
/// Longest player name.
const MAX_NAME: usize = 20;
/// Largest binary frame a full client may send: a tick's poses, clicks and
/// remote calls fit many times over.
const MAX_CLIENT_FRAME: usize = 256 << 10;
/// Farthest from the origin, and fastest, a full client's pose may put a
/// part (a corrupt or hostile pose must not reach physics).
const MAX_POSE_DISTANCE: f32 = 1e6;
const MAX_POSE_SPEED: f32 = 1e4;

/// Something to send.
#[derive(Debug, Clone, PartialEq)]
pub enum Frame {
    Text(String),
    Binary(Vec<u8>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Out {
    pub conn: String,
    pub frame: Frame,
}

/// A log line from the place's scripts or the server.
#[derive(Debug, Clone, PartialEq)]
pub struct Log {
    pub level: &'static str,
    pub text: String,
}

#[derive(Debug)]
struct Client {
    conn: String,
    name: String,
    player: InstanceId,
    binary: bool,
    /// The newest pose the viewer sent and the root it moves, not yet
    /// walked to.
    pose: Option<Pose>,
    /// Where the last delivered pose put its part, and that part.
    shown: Option<(InstanceId, CFrame)>,
    /// The viewer sends input and the server walks its character (it
    /// joined with `"input": true`), rather than sending poses.
    input: bool,
    /// The newest input applied.
    seq: u64,
    /// A Rook client (`rook_engine`'s `ClientHost`, in a browser) speaking
    /// the binary session protocol (`rook_engine::session::wire`): it gets
    /// Rook's replication stream instead of the view, and simulates its
    /// own character.
    full: bool,
}

#[derive(Debug, Clone, Copy)]
struct Pose {
    part: InstanceId,
    cframe: CFrame,
    linear: Vec3,
    angular: Vec3,
}

pub struct Game {
    host: ServerHost,
    view: View,
    /// In the host's client order.
    clients: Vec<Client>,
    /// Connections that are open but haven't joined.
    lobby: Vec<String>,
    behind: f64,
    next_user: i64,
    pub logs: Vec<Log>,
}

impl std::fmt::Debug for Game {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Game")
            .field("clients", &self.clients)
            .finish_non_exhaustive()
    }
}

/// Engine options for a sandbox: content answers locally (Rook's built-in
/// knowledge only) and every web domain is off.
fn options() -> Options {
    let endpoints = Endpoints::new(Some("off"), []);
    let config = Config {
        order: vec![ProviderKind::Defaults],
        install: None,
        packages: None,
        folders: Vec::new(),
        overrides_dir: None,
        network: false,
        api_key: None,
        endpoints: endpoints.clone(),
        cache_dir: None,
        cache_max: None,
        kept_dir: None,
    };
    Options {
        content: Some(Arc::new(Resolver::new(config))),
        endpoints: Some(Arc::new(endpoints)),
        memory_limit: 256 << 20,
        ..Options::default()
    }
}

impl Game {
    /// Load `place` (a .rbxl/.rbxlx file), or the sample world, and start
    /// its scripts.
    pub fn new(place: Option<&[u8]>) -> Result<Self, String> {
        crate::platform::install();
        let options = options();
        let mut server = match place {
            Some(bytes) => DataModel::load_place(bytes, &options).map_err(|e| e.to_string())?,
            None => DataModel::new(&options).map_err(|e| e.to_string())?,
        };
        server.start();
        if place.is_none() {
            server.run_extra_script(SAMPLE)?;
        }
        let mut game = Self {
            host: ServerHost::new(server),
            view: View::default(),
            clients: Vec::new(),
            lobby: Vec::new(),
            behind: 0.0,
            next_user: 0,
            logs: Vec::new(),
        };
        game.collect_logs();
        Ok(game)
    }

    pub fn players(&self) -> Vec<String> {
        self.clients.iter().map(|c| c.name.clone()).collect()
    }

    /// Whether anyone is connected (a server with nobody can stop ticking).
    pub fn has_connections(&self) -> bool {
        !self.clients.is_empty() || !self.lobby.is_empty()
    }

    pub fn connections(&self) -> Vec<String> {
        self.clients
            .iter()
            .map(|c| c.conn.clone())
            .chain(self.lobby.iter().cloned())
            .collect()
    }

    pub fn open(&mut self, conn: &str) {
        self.lobby.push(conn.to_owned());
    }

    pub fn close(&mut self, conn: &str) -> Vec<Out> {
        self.lobby.retain(|c| c != conn);
        let Some(index) = self.index(conn) else {
            return Vec::new();
        };
        let client = self.clients.remove(index);
        self.host.leave(index);
        self.collect_logs();
        let msg = json!({"t":"left","name":client.name}).to_string();
        self.broadcast(&msg)
    }

    fn index(&self, conn: &str) -> Option<usize> {
        self.clients.iter().position(|c| c.conn == conn)
    }

    fn broadcast(&self, text: &str) -> Vec<Out> {
        self.clients
            .iter()
            .map(|c| Out {
                conn: c.conn.clone(),
                frame: Frame::Text(text.to_owned()),
            })
            .collect()
    }

    /// A text message from a connection.
    pub fn message(&mut self, conn: &str, text: &str) -> Vec<Out> {
        let Ok(msg) = serde_json::from_str::<Json>(text) else {
            return Vec::new();
        };
        match msg["t"].as_str() {
            Some("join") => self.join(conn, &msg),
            Some("pose") => {
                self.pose(conn, &msg);
                Vec::new()
            }
            Some("input") => {
                self.input(conn, &msg);
                Vec::new()
            }
            Some("chat") => self.chat(conn, &msg),
            _ => Vec::new(),
        }
    }

    fn join(&mut self, conn: &str, msg: &Json) -> Vec<Out> {
        if self.index(conn).is_some() || !self.lobby.iter().any(|c| c == conn) {
            return Vec::new();
        }
        let full = msg["client"].as_str() == Some("rook");
        if full && let Err(e) = check_wire(msg) {
            let err = json!({"t":"error","message":e,"wire":wire::VERSION,"db":db_hex()});
            return vec![Out {
                conn: conn.to_owned(),
                frame: Frame::Text(err.to_string()),
            }];
        }
        let name = clean_name(msg["name"].as_str().unwrap_or(""), self.next_user + 1);
        self.next_user += 1;
        // Negative ids, like Studio's test players: never a real account.
        let user_id = -self.next_user;
        let joined = match self.host.join(&name, user_id) {
            Ok((_, joined)) => joined,
            Err(e) => {
                let err = json!({"t":"error","message":format!("could not join: {e}")});
                return vec![Out {
                    conn: conn.to_owned(),
                    frame: Frame::Text(err.to_string()),
                }];
            }
        };
        let player = joined.player;
        self.lobby.retain(|c| c != conn);
        self.clients.push(Client {
            conn: conn.to_owned(),
            name: name.clone(),
            player,
            binary: msg["binary"].as_bool().unwrap_or(false),
            pose: None,
            shown: None,
            input: !full && msg["input"].as_bool().unwrap_or(false),
            seq: 0,
            full,
        });
        self.collect_logs();
        let joined_msg = json!({"t":"joined","name":name}).to_string();
        let others = self.clients.iter().filter(|c| c.conn != conn).map(|c| Out {
            conn: c.conn.clone(),
            frame: Frame::Text(joined_msg.clone()),
        });
        if full {
            // The welcome, then the replicated world to build the client's
            // DataModel from (`ClientHost::new`).
            let welcome =
                json!({"t":"welcome","name":name,"step":STEP,"wire":wire::VERSION,"db":db_hex()});
            let mut sends = vec![
                Out {
                    conn: conn.to_owned(),
                    frame: Frame::Text(welcome.to_string()),
                },
                Out {
                    conn: conn.to_owned(),
                    frame: Frame::Binary(wire::encode_joined(&joined)),
                },
            ];
            sends.extend(others);
            return sends;
        }
        let dom = &self.host.server().runtime().world().dom;
        let you = self.view.handle(player);
        let mut out = Vec::new();
        let welcome = json!({"t":"welcome","you":you,"name":name,"step":STEP,"input":true});
        out.push(welcome);
        out.extend(self.view.snapshot(dom));
        let mut sends: Vec<Out> = out
            .into_iter()
            .map(|m| Out {
                conn: conn.to_owned(),
                frame: Frame::Text(m.to_string()),
            })
            .collect();
        sends.extend(others);
        sends
    }

    /// Move each viewer's root `alpha` of the way from where it was shown to
    /// its newest pose, before a step: a tick's poses are spread over its
    /// steps, so the server's copy walks (and pushes what it meets) at the
    /// viewer's pace instead of jumping once a tick.
    fn walk(&mut self, alpha: f32) {
        for index in 0..self.clients.len() {
            let Some(pose) = self.clients[index].pose else {
                continue;
            };
            let cframe = match self.clients[index].shown {
                Some((part, from)) if part == pose.part && alpha < 1.0 => {
                    from.lerp(pose.cframe, alpha)
                }
                _ => pose.cframe,
            };
            if alpha >= 1.0 {
                self.clients[index].pose = None;
                self.clients[index].shown = Some((pose.part, pose.cframe));
            }
            self.host.deliver(
                index,
                ToServer::Pose {
                    part: pose.part,
                    cframe,
                    linear: pose.linear,
                    angular: pose.angular,
                },
            );
        }
    }

    /// How an input viewer wants its character to move: `move` is a world
    /// direction `[x, z]` (at most 1 long), `jump` whether jump is held,
    /// `seq` the input's number, echoed in an `ack` after each tick. The
    /// server's Humanoid walks the character, as Player:Move and the jump
    /// key do on a Roblox client: Rook Play can't simulate physics, so it
    /// predicts and the server decides.
    fn input(&mut self, conn: &str, msg: &Json) {
        let Some(index) = self.index(conn) else {
            return;
        };
        if !self.clients[index].input {
            return;
        }
        if let Some(seq) = msg["seq"].as_u64() {
            self.clients[index].seq = self.clients[index].seq.max(seq);
        }
        let mv = msg["move"].as_array();
        let at = |i: usize| {
            mv.and_then(|a| a.get(i))
                .and_then(Json::as_f64)
                .filter(|f| f.is_finite())
                .unwrap_or(0.0) as f32
        };
        let direction = Vec3::new(at(0), 0.0, at(1)).clamp_length_max(1.0);
        let jump = msg["jump"].as_bool().unwrap_or(false);
        let player = self.clients[index].player;
        let mut w = self.host.server().runtime().world_mut();
        let Some(humanoid) = w
            .dom
            .ref_property(player, "Character")
            .and_then(|c| w.dom.find_first_child_of_class(c, "Humanoid"))
        else {
            return;
        };
        let _ = w.dom.set_property_by_name(
            humanoid,
            "MoveDirection",
            rook_types::Value::Vector3(rook_types::Vector3(direction)),
        );
        if jump {
            let _ = w
                .dom
                .set_property_by_name(humanoid, "Jump", rook_types::Value::Bool(true));
        }
    }

    /// Input viewers' characters are the server's to simulate: set again
    /// whenever the character is new or a joint change made it automatic.
    fn own_input_characters(&self) {
        let players: Vec<InstanceId> = (self.clients.iter())
            .filter(|c| c.input)
            .map(|c| c.player)
            .collect();
        if players.is_empty() {
            return;
        }
        let mut w = self.host.server().runtime().world_mut();
        for player in players {
            let root = w.dom.ref_property(player, "Character").and_then(|c| {
                w.dom
                    .find_first_child(c, "HumanoidRootPart", false)
                    .or_else(|| w.dom.ref_property(c, "PrimaryPart"))
            });
            if let Some(root) = root
                && rook_lua::network_owner(&mut w, root).is_some()
            {
                let w = &mut *w;
                w.physics.set_network_owner(&w.dom, root, Some(None));
            }
        }
    }

    /// Where the viewer's own simulation put its character.
    fn pose(&mut self, conn: &str, msg: &Json) {
        let Some(index) = self.index(conn) else {
            return;
        };
        let Some(cframe) = cframe_of(&msg["cf"]) else {
            return;
        };
        let linear = vec3_of(&msg["lv"]).unwrap_or(Vec3::ZERO);
        let angular = vec3_of(&msg["av"]).unwrap_or(Vec3::ZERO);
        let player = self.clients[index].player;
        let root = {
            let dom = &self.host.server().runtime().world().dom;
            dom.ref_property(player, "Character").and_then(|character| {
                dom.find_first_child(character, "HumanoidRootPart", false)
                    .or_else(|| dom.ref_property(character, "PrimaryPart"))
            })
        };
        if let Some(part) = root {
            self.clients[index].pose = Some(Pose {
                part,
                cframe,
                linear,
                angular,
            });
        }
    }

    /// A binary message from a connection: a full client's [`ToServer`]
    /// messages (`wire::encode_to_server`). Anything else is ignored; a
    /// frame that doesn't decode is answered with an error and dropped.
    pub fn binary(&mut self, conn: &str, bytes: &[u8]) -> Vec<Out> {
        let Some(index) = self.index(conn) else {
            return Vec::new();
        };
        if !self.clients[index].full {
            return Vec::new();
        }
        let decoded = if bytes.len() > MAX_CLIENT_FRAME {
            Err(format!("a frame of {} bytes is too large", bytes.len()))
        } else {
            wire::decode_to_server(bytes).map_err(|e| e.to_string())
        };
        let messages = match decoded {
            Ok(messages) => messages,
            Err(e) => {
                self.logs.push(Log {
                    level: "warn",
                    text: format!("{}'s frame dropped: {e}", self.clients[index].name),
                });
                let err = json!({"t":"error","message":format!("bad frame: {e}")});
                return vec![Out {
                    conn: conn.to_owned(),
                    frame: Frame::Text(err.to_string()),
                }];
            }
        };
        for msg in messages {
            match self.vet(index, msg) {
                // Walked to over the tick's steps, as a viewer's pose is.
                Some(ToServer::Pose {
                    part,
                    cframe,
                    linear,
                    angular,
                }) => {
                    let pending = self.clients[index].pose.take();
                    if let Some(earlier) = pending.filter(|p| p.part != part) {
                        self.deliver_pose(index, earlier);
                    }
                    self.clients[index].pose = Some(Pose {
                        part,
                        cframe,
                        linear,
                        angular,
                    });
                }
                Some(msg) => self.host.deliver(index, msg),
                None => {}
            }
        }
        self.collect_logs();
        Vec::new()
    }

    fn deliver_pose(&mut self, index: usize, pose: Pose) {
        self.clients[index].shown = Some((pose.part, pose.cframe));
        self.host.deliver(
            index,
            ToServer::Pose {
                part: pose.part,
                cframe: pose.cframe,
                linear: pose.linear,
                angular: pose.angular,
            },
        );
    }

    /// What a full client sent, if the server takes it: a client in a
    /// browser may send anything, so every instance it names must be one
    /// it can see (others in remote arguments become nil, as Roblox
    /// delivers an instance the receiver can't see), a click must be on a
    /// ClickDetector, and a pose must be finite and within reach.
    fn vet(&self, index: usize, msg: ToServer) -> Option<ToServer> {
        let sees = |id: InstanceId| self.host.sees(index, id);
        match msg {
            ToServer::Remote(mut m) => {
                if m.remote.is_some_and(|r| !sees(r)) {
                    return None;
                }
                for arg in &mut m.args {
                    arg.map_instances(&|id| sees(id).then_some(id));
                }
                Some(ToServer::Remote(m))
            }
            ToServer::Click { detector, event } => {
                let dom = &self.host.server().runtime().world().dom;
                (sees(detector) && dom.is_a(detector, "ClickDetector"))
                    .then_some(ToServer::Click { detector, event })
            }
            ToServer::MoveTool { tool, parent, grip } => {
                (sees(tool) && sees(parent)).then_some(ToServer::MoveTool { tool, parent, grip })
            }
            ToServer::ActivateTool(a) => sees(a.tool).then_some(ToServer::ActivateTool(a)),
            ToServer::Prompt(p) => sees(p.prompt).then_some(ToServer::Prompt(p)),
            ToServer::Pose {
                part,
                cframe,
                linear,
                angular,
            } => {
                let r = cframe.rotation;
                let sane = cframe.position.is_finite()
                    && cframe.position.abs().max_element() < MAX_POSE_DISTANCE
                    && [r.x_axis, r.y_axis, r.z_axis]
                        .iter()
                        .all(|c| c.is_finite() && (c.length() - 1.0).abs() < 1e-2)
                    && [linear, angular]
                        .iter()
                        .all(|v| v.is_finite() && v.length() < MAX_POSE_SPEED);
                (sane && sees(part)).then_some(ToServer::Pose {
                    part,
                    cframe,
                    linear,
                    angular,
                })
            }
        }
    }

    fn chat(&self, conn: &str, msg: &Json) -> Vec<Out> {
        let Some(index) = self.index(conn) else {
            return Vec::new();
        };
        let text: String = msg["text"]
            .as_str()
            .unwrap_or("")
            .chars()
            .take(MAX_CHAT)
            .collect();
        let text = text.trim();
        if text.is_empty() {
            return Vec::new();
        }
        let line = json!({"t":"chat","from":self.clients[index].name,"text":text}).to_string();
        self.broadcast(&line)
    }

    /// Advance the world by `dt` seconds of real time and say what each
    /// viewer should hear.
    pub fn tick(&mut self, dt: f64) -> Vec<Out> {
        self.behind = (self.behind + dt.clamp(0.0, 1.0)).min(STEP * f64::from(MAX_STEPS));
        let steps = (self.behind / STEP + 1e-9).floor() as u32;
        self.behind -= f64::from(steps) * STEP;
        if steps > 0 {
            self.own_input_characters();
        }
        for step in 1..=steps {
            self.walk(step as f32 / steps as f32);
            self.host.step();
        }
        let stepped = steps > 0;
        // Remote calls, effects and ownership go to full clients, as a
        // Rook server sends them; they aren't for a viewer, but the host
        // keeps them until taken.
        let mut batches: Vec<Vec<ToClient>> = vec![Vec::new(); self.clients.len()];
        for (index, m) in self.host.outgoing() {
            if let Some(batch) = batches.get_mut(index)
                && self.clients[index].full
            {
                batch.push(m);
            }
        }
        let updates = self.host.updates();
        self.collect_logs();
        if !stepped && updates.is_empty() {
            return Vec::new();
        }
        let dom = &self.host.server().runtime().world().dom;
        let mut out = Vec::new();
        let mut destroyed = Vec::new();
        for ((client, update), mut full) in self.clients.iter().zip(updates).zip(batches) {
            if client.full {
                // Everything for the tick in one frame, the replicated
                // changes last (as `server_thread` hands a client its
                // frame): the client applies them in order.
                if let ToClient::Updates { updates, .. } = &update
                    && (stepped || !updates.is_empty())
                {
                    full.push(update);
                }
                if !full.is_empty() {
                    out.push(Out {
                        conn: client.conn.clone(),
                        frame: Frame::Binary(wire::encode_to_client(&full)),
                    });
                }
                continue;
            }
            let ToClient::Updates { updates, .. } = update else {
                continue;
            };
            let mut batch = Batch::default();
            destroyed.extend(self.view.encode(dom, &updates, &mut batch));
            if batch.is_empty() {
                continue;
            }
            for m in &batch.messages {
                out.push(Out {
                    conn: client.conn.clone(),
                    frame: Frame::Text(m.to_string()),
                });
            }
            if client.binary {
                if let Some(bytes) = batch.cframe_frame() {
                    out.push(Out {
                        conn: client.conn.clone(),
                        frame: Frame::Binary(bytes),
                    });
                }
            } else if let Some(m) = batch.cframe_json() {
                out.push(Out {
                    conn: client.conn.clone(),
                    frame: Frame::Text(m.to_string()),
                });
            }
        }
        self.view.forget(&destroyed);
        // After the tick's changes, which the viewer applies first: the
        // newest input this state has seen, for its prediction.
        if stepped {
            for client in self.clients.iter().filter(|c| c.input) {
                out.push(Out {
                    conn: client.conn.clone(),
                    frame: Frame::Text(json!({"t":"ack","seq":client.seq}).to_string()),
                });
            }
        }
        out
    }

    fn collect_logs(&mut self) {
        for entry in self.host.server().take_log() {
            let level = match entry.kind {
                MessageType::Error => "error",
                MessageType::Warning => "warn",
                _ => "info",
            };
            self.logs.push(Log {
                level,
                text: entry.message,
            });
        }
    }
}

/// The reflection database's fingerprint as the handshake carries it.
fn db_hex() -> String {
    format!("{:016x}", wire::database_fingerprint())
}

/// A full client's join must speak this server's wire version, and if it
/// says which reflection database it has, the same one (`Joined` checks
/// too, but failing here says why before any binary frame).
fn check_wire(msg: &Json) -> Result<(), String> {
    let version = msg["wire"].as_u64();
    if version != Some(u64::from(wire::VERSION)) {
        return Err(format!(
            "this server speaks wire protocol version {}, the client {}",
            wire::VERSION,
            version.map_or("none".to_owned(), |v| v.to_string())
        ));
    }
    if let Some(db) = msg["db"].as_str()
        && db != db_hex()
    {
        return Err(format!(
            "the client's reflection database ({db}) differs from the server's ({})",
            db_hex()
        ));
    }
    Ok(())
}

fn clean_name(name: &str, n: i64) -> String {
    let name: String = name
        .chars()
        .filter(|c| c.is_alphanumeric() || *c == '_')
        .take(MAX_NAME)
        .collect();
    if name.is_empty() {
        format!("Player{n}")
    } else {
        name
    }
}

fn vec3_of(v: &Json) -> Option<Vec3> {
    let a = v.as_array()?;
    if a.len() != 3 {
        return None;
    }
    let f = |i: usize| a[i].as_f64().filter(|x| x.is_finite()).map(|x| x as f32);
    Some(Vec3::new(f(0)?, f(1)?, f(2)?))
}

/// 12 numbers: position, then the rotation's X, Y and Z axes.
fn cframe_of(v: &Json) -> Option<CFrame> {
    let a = v.as_array()?;
    if a.len() != 12 {
        return None;
    }
    let mut n = [0f32; 12];
    for (i, x) in a.iter().enumerate() {
        n[i] = x.as_f64().filter(|x| x.is_finite() && x.abs() < 1e6)? as f32;
    }
    let rotation = Mat3::from_cols(
        Vec3::new(n[3], n[4], n[5]).normalize_or_zero(),
        Vec3::new(n[6], n[7], n[8]).normalize_or_zero(),
        Vec3::new(n[9], n[10], n[11]).normalize_or_zero(),
    );
    Some(CFrame {
        position: Vec3::new(n[0], n[1], n[2]),
        rotation,
    })
}

#[cfg(test)]
mod tests;
