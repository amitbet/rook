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
use rook_lua::{MessageType, NetValue, RemoteKind};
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
/// Parts besides its character one client's poses move at once (what
/// scripts made it the owner of), each walked to over a tick's steps.
const MAX_WALKS: usize = 256;

/// How far from where the walk of a client's poses last put an assembly
/// the server must have it for the server to have moved it (a script's
/// teleport), in studs.
const SERVER_MOVE: f32 = 1.0;

/// How much farther than a ClickDetector's or ProximityPrompt's
/// `MaxActivationDistance` a full client may reach: where the server has
/// its character trails the client by the network's delay.
const REACH_SLACK: f32 = 8.0;
/// How much sooner than its `HoldDuration` a held prompt may trigger, for
/// the same delay: at most this, and at most a quarter of the duration.
const HOLD_SLACK: f64 = 0.25;
/// How long a completed hold waits for its trigger, in seconds.
const HOLD_COMPLETE_WAIT: f64 = 1.0;
/// Prompts one client may hold or have triggered at once, and
/// ClickDetectors it may hover at once.
const MAX_PROMPTS: usize = 32;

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
    /// The parts the client's poses move, each walked to over a tick's
    /// steps.
    walks: Vec<Walk>,
    /// A full client's ProximityPrompts held, completed or triggered, so
    /// their releases are taken and a held one triggers only once held
    /// long enough.
    prompts: Vec<PromptHold>,
    /// The ClickDetectors a full client's mouse is over (their hover began
    /// here), so only those may end.
    hovered: Vec<InstanceId>,
    /// The viewer sends input and the server walks its character (it
    /// joined with `"input": true`), rather than sending poses.
    input: bool,
    /// The newest input applied.
    seq: u64,
    /// Poses of assemblies the client simulates the server refused.
    refused_poses: u64,
    /// A Rook client (`rook_engine`'s `ClientHost`, in a browser) speaking
    /// the binary session protocol (`rook_engine::session::wire`): it gets
    /// Rook's replication stream instead of the view, and simulates its
    /// own character.
    full: bool,
}

/// An assembly a client moves (by its root): its newest pose not yet
/// walked to, where the walk to it started, and where the walk last put
/// it.
#[derive(Debug, Clone, Copy)]
struct Walk {
    part: InstanceId,
    pending: Option<Pose>,
    from: Option<CFrame>,
    shown: Option<CFrame>,
    /// The last pose taken, to judge the next by.
    motion: Option<Motion>,
}

/// Where a client's last accepted pose put an assembly, when (server
/// time), and how fast it said it moved; and how much more time than has
/// passed since its moves may take (`spare`, a token bucket of seconds:
/// poses arriving bunched up spend it, only server time refills it, up to
/// [`PoseLimits::latency`]).
#[derive(Debug, Clone, Copy)]
struct Motion {
    at: Vec3,
    time: f64,
    linear: Vec3,
    spare: f32,
    /// `at` and `linear` are where the server put it (a script's move),
    /// which the client's copy may trail by the slack.
    moved: bool,
}

/// How a client's poses may move what it simulates, in the server's time.
/// A pose past these is dropped; one of a part the engine gave the client
/// (automatic ownership) also takes the part back for the server.
#[derive(Debug, Clone, Copy)]
pub struct PoseLimits {
    /// How much earlier or bunched up than the server's clock poses may
    /// arrive (network jitter), in seconds: moves may take that much more
    /// time than has passed, once, until time gives it back.
    pub latency: f64,
    /// Most server time since the last pose taken a pose's move may use,
    /// in seconds: a client silent longer can't then jump as far as it
    /// could have walked meanwhile (a teleport); an honest one that
    /// stalled is sent back where the server has it and walks on.
    pub max_gap: f64,
    /// How far past what its speed allows a part may go from where the
    /// server has it (not from a pose taken), in studs.
    pub displacement_slack: f32,
    /// Fastest a loose part the client was given may move, in studs/s,
    /// and spin, in radians/s.
    pub auto_max_speed: f32,
    pub auto_max_angular: f32,
    /// How far past `rook_lua::AUTO_RELEASE_RADIUS` from its owner's
    /// character such a part may go, in studs.
    pub reach_slack: f32,
    /// How much faster than its Humanoid's WalkSpeed and jump a character
    /// may move (times [`Self::character_factor`], plus this), in studs/s,
    /// and how fast it may spin, in radians/s.
    pub character_factor: f32,
    pub character_slack: f32,
    pub character_max_angular: f32,
    /// How fast a character's speed across past its WalkSpeed limit
    /// (thrown, or jumped off a moving seat) falls off, in studs/s²: less
    /// than a Humanoid's air control slows it (143), so an honest coast
    /// fits.
    pub coast_decay: f32,
}

impl Motion {
    /// The server put it at `at`, moving at `linear`: judged from there
    /// on, with the time it had.
    fn moved(&mut self, at: Vec3, linear: Vec3) {
        self.at = at;
        self.linear = linear;
        self.moved = true;
    }
}

impl Default for PoseLimits {
    fn default() -> Self {
        Self {
            latency: 0.5,
            max_gap: 2.0,
            displacement_slack: 4.0,
            auto_max_speed: 500.0,
            auto_max_angular: 60.0,
            reach_slack: 20.0,
            character_factor: 1.5,
            character_slack: 16.0,
            character_max_angular: 60.0,
            coast_decay: 50.0,
        }
    }
}

/// What a pose moves, as its plausibility goes.
#[derive(Debug, Clone, Copy)]
enum Posed {
    /// The client's character, moving as its Humanoid allows (`walk` and
    /// `jump` the speeds it may reach on its own), or joined to something
    /// that moves it, a seat's vehicle (`None`, limited as a loose part).
    Character(Option<(f32, f32)>),
    /// A loose assembly the engine gave the client (or a loose piece of
    /// its character), whose character is at `owner`.
    Given { owner: Vec3 },
    /// What a script made the client the owner of with SetNetworkOwner:
    /// the script trusts it.
    Set,
}

#[derive(Debug, Clone, Copy)]
struct PromptHold {
    prompt: InstanceId,
    state: HoldState,
}

/// Where a client's press of a prompt is, in server time.
#[derive(Debug, Clone, Copy, PartialEq)]
enum HoldState {
    /// Held since then, while the prompt stays pressable.
    Holding(f64),
    /// Held long enough and let go then: its trigger is due.
    Completed(f64),
    /// Triggered: it must be released before it triggers again.
    Triggered,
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
    /// How full clients' and viewers' poses may move what they simulate.
    pub pose_limits: PoseLimits,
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
            pose_limits: PoseLimits::default(),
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
            walks: Vec::new(),
            prompts: Vec::new(),
            hovered: Vec::new(),
            input: !full && msg["input"].as_bool().unwrap_or(false),
            seq: 0,
            refused_poses: 0,
            full,
        });
        // Only a full client simulates loose parts near its character; a
        // viewer simulates its character at most.
        self.host.set_takes_parts(self.clients.len() - 1, full);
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
            let mut sends = vec![Out {
                conn: conn.to_owned(),
                frame: Frame::Text(welcome.to_string()),
            }];
            let frame = wire::encode_joined(&joined);
            debug_assert!(wire::decode_joined(&frame).is_ok(), "what encodes decodes");
            sends.extend(binary(conn, frame));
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
    /// viewer's pace instead of jumping once a tick. One the server moved
    /// since the walk last did (a script's teleport) stays there: the
    /// pose was sent before the client heard.
    fn walk(&mut self, alpha: f32) {
        for index in 0..self.clients.len() {
            for w in 0..self.clients[index].walks.len() {
                let Walk {
                    part,
                    pending: Some(pose),
                    from,
                    shown,
                    ..
                } = self.clients[index].walks[w]
                else {
                    continue;
                };
                if let Some(shown) = shown
                    && self.server_moved(part, shown)
                {
                    let server = self.server_pose(part);
                    let walk = &mut self.clients[index].walks[w];
                    walk.pending = None;
                    walk.shown = server.map(|(cf, _)| cf);
                    if let (Some(m), Some((cf, v))) = (&mut walk.motion, server) {
                        m.moved(cf.position, v);
                    }
                    continue;
                }
                let cframe = match from {
                    Some(from) if alpha < 1.0 => from.lerp(pose.cframe, alpha),
                    _ => pose.cframe,
                };
                let walk = &mut self.clients[index].walks[w];
                walk.shown = Some(cframe);
                if alpha >= 1.0 {
                    walk.pending = None;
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
    }

    /// Where the server has `part` and how fast it moves.
    fn server_pose(&self, part: InstanceId) -> Option<(CFrame, Vec3)> {
        let dom = &self.host.server().runtime().world().dom;
        let cf = dom.cframe_property(part, "CFrame")?;
        let v = (dom.vector3_property(part, "AssemblyLinearVelocity")).unwrap_or_default();
        Some((cf, v))
    }

    /// Whether the server has `part` somewhere other than `shown`, where a
    /// walk last put it.
    fn server_moved(&self, part: InstanceId, shown: CFrame) -> bool {
        let dom = &self.host.server().runtime().world().dom;
        (dom.cframe_property(part, "CFrame"))
            .is_none_or(|cf| cf.position.distance(shown.position) >= SERVER_MOVE)
    }

    /// Take a client's newest pose of an assembly, to walk to over the
    /// next tick's steps: one per assembly, however many came since the
    /// last. Its character always has room; other assemblies take what's
    /// left, a new one in place of one it no longer moves. A pose the
    /// server doesn't believe is dropped, and the client is sent where
    /// the server keeps the assembly, to simulate on from there.
    fn take_pose(&mut self, index: usize, pose: Pose) {
        let (character, root) = {
            let w = self.host.server().runtime().world();
            let character = rook_lua::character_root(&w.dom, self.clients[index].player)
                .and_then(|c| rook_physics::assembly::Assembly::of(&w.dom, c))
                .map(|a| a.root());
            let root = rook_physics::assembly::Assembly::of(&w.dom, pose.part).map(|a| a.root());
            (character, root)
        };
        let at = self.clients[index]
            .walks
            .iter()
            .position(|w| w.part == pose.part);
        let walk = at.map(|i| self.clients[index].walks[i]);
        let Some(motion) = self.plausible(index, &pose, walk.as_ref()) else {
            // Nothing about the walk changes: the client is put back
            // where the last pose taken puts it (the correction goes
            // after the tick's walk), and goes on from there with the
            // time it has left.
            // A part the engine gave the client goes back to the server.
            let mut w = self.host.server().runtime().world_mut();
            if rook_lua::revoke_automatic(&mut w, pose.part)
                && let Some(i) = at
            {
                self.clients[index].walks.remove(i);
            }
            drop(w);
            // One of what's no longer a root (sent as the client sat down
            // or stood up, before it heard) is just dropped.
            if root == Some(pose.part) {
                self.clients[index].refused_poses += 1;
                self.host.resend_pose(index, pose.part);
            }
            return;
        };
        // A new walk starts where the server has the assembly now.
        let here = {
            let dom = &self.host.server().runtime().world().dom;
            dom.cframe_property(pose.part, "CFrame")
        };
        let walks = &mut self.clients[index].walks;
        if let Some(i) = at {
            let walk = &mut walks[i];
            if walk.pending.is_none() {
                walk.from = here;
                walk.shown = here;
            }
            walk.pending = Some(pose);
            walk.motion = Some(motion);
            return;
        }
        // What's no longer an assembly's root (a seat it left) walks no
        // more; past the cap, an idle walk makes room.
        {
            let w = self.host.server().runtime().world();
            walks.retain(|walk| {
                walk.pending.is_some() || w.physics.root_of(walk.part) == Some(walk.part)
            });
        }
        let others = walks.iter().filter(|w| Some(w.part) != character).count();
        let room = if Some(pose.part) == character {
            MAX_WALKS
        } else {
            MAX_WALKS - 1
        };
        for _ in room..others {
            let idle = walks
                .iter()
                .position(|w| w.pending.is_none() && Some(w.part) != character);
            // The character always has room, if not an idle walk's then
            // a busy one's.
            let busy = || walks.iter().position(|w| Some(w.part) != character);
            let Some(gone) = idle.or_else(|| busy().filter(|_| Some(pose.part) == character))
            else {
                return;
            };
            walks.remove(gone);
        }
        walks.push(Walk {
            part: pose.part,
            pending: Some(pose),
            from: here,
            shown: here,
            motion: Some(motion),
        });
    }

    /// What client `index`'s pose of an assembly becomes, if the server
    /// believes it: within the speeds it may move at ([`Posed`],
    /// [`PoseLimits`]), no farther from where the last pose (or the
    /// server) put it than those speeds go in the time since, and one the
    /// engine gave the client near its character.
    ///
    /// The time a pose's move takes at those speeds (each axis of a
    /// character's on its own: walking, jumping, falling from the speed it
    /// fell at under gravity) comes out of the server time since the last
    /// pose taken (at most [`PoseLimits::max_gap`]), plus what's spare of
    /// [`PoseLimits::latency`]: early or bunched-up poses spend that once,
    /// and only time gives it back.
    fn plausible(&self, index: usize, pose: &Pose, walk: Option<&Walk>) -> Option<Motion> {
        let limits = self.pose_limits;
        let latency = limits.latency as f32;
        let now = self.host.server().now();
        let posed = self.posed(index, pose.part)?;
        let (v, spin) = (pose.linear, pose.angular.length());
        let to = pose.cframe.position;
        let (here, moving, gravity) = {
            let dom = &self.host.server().runtime().world().dom;
            let gravity = (dom.find_service("Workspace"))
                .and_then(|ws| dom.float_property(ws, "Gravity"))
                .unwrap_or(196.2);
            (
                dom.cframe_property(pose.part, "CFrame")?.position,
                dom.vector3_property(pose.part, "AssemblyLinearVelocity")
                    .unwrap_or_default(),
                gravity.max(0.0),
            )
        };
        // Judged from the last pose taken, unless the server has put the
        // part somewhere else since the walk to it did (a script's move):
        // then from there, but with no more time than it had. Only what
        // the client hasn't moved before starts afresh.
        let last = match walk.and_then(|w| Some((w, w.motion?))) {
            Some((w, mut m)) => {
                let idle = w.pending.is_none();
                if idle
                    && w.shown
                        .is_none_or(|s| s.position.distance(here) >= SERVER_MOVE)
                {
                    m.moved(here, moving);
                }
                m
            }
            None => Motion {
                at: here,
                time: now,
                linear: moving,
                spare: latency,
                moved: true,
            },
        };
        // A move from where the server put it may be off by the slack
        // (the client's copy trailing the server's); one from the last
        // pose taken, by nothing: each pose would otherwise go that much
        // farther.
        let slack = if last.moved {
            limits.displacement_slack
        } else {
            0.0
        };
        let gap = (now - last.time).clamp(0.0, limits.max_gap.max(0.0)) as f32;
        let time = gap + last.spare.min(latency);
        // How long going `distance` (less the slack) takes at `speed`.
        let over = |distance: f32, speed: f32| {
            let distance = (distance - slack).max(0.0);
            if distance == 0.0 {
                0.0
            } else if speed > 0.0 {
                distance / speed
            } else {
                f32::INFINITY
            }
        };
        let needed = match posed {
            Posed::Character(Some((walk_speed, jump))) => {
                let k = limits.character_factor;
                let flat = |v: Vec3| Vec3::new(v.x, 0.0, v.z).length();
                // Gravity too slight to speed a fall within the time a
                // pose has (under 1e-3 studs/s²) is none.
                let pull = gravity * k;
                let pull = if pull < 1e-3 { 0.0 } else { pull };
                // Its own speeds, or faster ones it had (thrown, or off a
                // moving seat) as they fall off with the server's time
                // since: friction across, gravity up. Moves go at most as
                // fast as they were at the start.
                let elapsed = (now - last.time).max(0.0) as f32;
                let walking = walk_speed * k + limits.character_slack;
                let jumping = jump * k + limits.character_slack;
                let across = walking.max(flat(last.linear) - limits.coast_decay * elapsed);
                let up = jumping.max(last.linear.y - gravity / k * elapsed);
                if flat(v) > across || v.y > up || spin > limits.character_max_angular {
                    return None;
                }
                let (across, up) = (walking.max(flat(last.linear)), jumping.max(last.linear.y));
                // Going down as fast as it last went (either way: a hit
                // ceiling may stop or turn it back at once), or as fast
                // as it walks (down a slope or a step, as its Humanoid
                // keeps to the floor), is free; gravity gives it more no
                // faster: the time that takes, and to drop that far. From
                // where the server had it, by the slack more.
                let fresh_slack = if slack > 0.0 {
                    limits.character_slack
                } else {
                    0.0
                };
                let falling = last.linear.y.abs().max(walking) + fresh_slack;
                let gained = (-v.y - falling).max(0.0);
                let speeding = if gained == 0.0 {
                    0.0
                } else if pull > 0.0 {
                    gained / pull
                } else {
                    f32::INFINITY
                };
                let d = to - last.at;
                let drop = (-d.y - slack).max(0.0);
                // t = 2d / (v0 + √(v0² + 2gd)): no cancellation as g → 0,
                // where it's d / v0.
                let dropping = if drop == 0.0 {
                    0.0
                } else {
                    let reach = (falling * falling + 2.0 * pull * drop).sqrt() + falling;
                    if reach > 0.0 {
                        2.0 * drop / reach
                    } else {
                        f32::INFINITY
                    }
                };
                over(flat(d), across)
                    .max(over(d.y.max(0.0), up))
                    .max(dropping)
                    .max(speeding)
            }
            Posed::Character(None) | Posed::Given { .. } => {
                if v.length() > limits.auto_max_speed || spin > limits.auto_max_angular {
                    return None;
                }
                if let Posed::Given { owner } = posed {
                    let w = self.host.server().runtime().world();
                    let reach = rook_lua::assembly_distance(&w, pose.part, pose.cframe, owner)
                        .unwrap_or_else(|| to.distance(owner));
                    if reach > rook_lua::AUTO_RELEASE_RADIUS + limits.reach_slack {
                        return None;
                    }
                }
                over(to.distance(last.at), limits.auto_max_speed)
            }
            Posed::Set => 0.0,
        };
        (needed <= time).then_some(Motion {
            at: to,
            time: now,
            linear: v,
            spare: (time - needed).min(latency),
            moved: false,
        })
    }

    /// What client `index`'s pose of `part` moves, as its poses go; `None`
    /// for what it doesn't simulate. A client poses an assembly by its
    /// root: a pose of another member is refused, as it would move the
    /// root by that member's offset.
    fn posed(&self, index: usize, part: InstanceId) -> Option<Posed> {
        let player = self.clients[index].player;
        let mut guard = self.host.server().runtime().world_mut();
        let w = &mut *guard;
        let asm = rook_physics::assembly::Assembly::of(&w.dom, part)?;
        if asm.root() != part || asm.anchored {
            return None;
        }
        let dom = &w.dom;
        let character = dom.ref_property(player, "Character");
        let root = rook_lua::character_root(dom, player);
        if let Some(character) = character
            && let Some(root) = root
            && asm.members.iter().any(|m| m.part == root)
        {
            let humanoid = dom.find_first_child_of_class(character, "Humanoid");
            let seated = humanoid.is_some_and(|h| {
                dom.bool_property(h, "Sit") == Some(true)
                    || dom.ref_property(h, "SeatPart").is_some()
            });
            // Joined to what carries it (a seat's vehicle), or without a
            // Humanoid to say how it moves: limited as a loose part.
            let Some(humanoid) = humanoid.filter(|_| !seated && root == part) else {
                return Some(Posed::Character(None));
            };
            let walk = dom.float_property(humanoid, "WalkSpeed").unwrap_or(16.0);
            let gravity = (dom.find_service("Workspace"))
                .and_then(|ws| dom.float_property(ws, "Gravity"))
                .unwrap_or(196.2);
            let jump = if dom.bool_property(humanoid, "UseJumpPower") == Some(false) {
                let h = dom.float_property(humanoid, "JumpHeight").unwrap_or(7.2);
                (2.0 * gravity * h.max(0.0)).sqrt()
            } else {
                dom.float_property(humanoid, "JumpPower").unwrap_or(50.0)
            };
            return Some(Posed::Character(Some((walk.max(0.0), jump.max(0.0)))));
        }
        // Only a script's SetNetworkOwner is trusted outright.
        if w.physics.network_setting(&w.dom, part) == Some(Some(player)) {
            return Some(Posed::Set);
        }
        let given = rook_lua::automatic_owner(w, part) == Some(player)
            || rook_lua::network_owner(w, part) == Some(player);
        drop(guard);
        if !given {
            return None;
        }
        let owner = self.character_position(index)?;
        Some(Posed::Given { owner })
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
    /// Only for a viewer that sends poses (not an input viewer, and not a
    /// full client, which sends them in its binary frames).
    fn pose(&mut self, conn: &str, msg: &Json) {
        let Some(index) = self.index(conn) else {
            return;
        };
        if self.clients[index].full || self.clients[index].input {
            return;
        }
        let Some(cframe) = cframe_of(&msg["cf"]) else {
            return;
        };
        let linear = vec3_of(&msg["lv"]).unwrap_or(Vec3::ZERO);
        let angular = vec3_of(&msg["av"]).unwrap_or(Vec3::ZERO);
        if !sane_pose(&cframe, linear, angular) {
            return;
        }
        let player = self.clients[index].player;
        let root = {
            let dom = &self.host.server().runtime().world().dom;
            dom.ref_property(player, "Character").and_then(|character| {
                dom.find_first_child(character, "HumanoidRootPart", false)
                    .or_else(|| dom.ref_property(character, "PrimaryPart"))
            })
        };
        if let Some(part) = root {
            self.take_pose(
                index,
                Pose {
                    part,
                    cframe,
                    linear,
                    angular,
                },
            );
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
                }) => self.take_pose(
                    index,
                    Pose {
                        part,
                        cframe,
                        linear,
                        angular,
                    },
                ),
                Some(msg) => self.host.deliver(index, msg),
                None => {}
            }
        }
        self.collect_logs();
        Vec::new()
    }

    /// What a full client sent, if the server takes it: a client in a
    /// browser may send anything. Every instance it names must be one it
    /// can see (others in remote arguments become nil, as Roblox delivers
    /// an instance the receiver can't see), and remote arguments only what
    /// a script can send. A click or prompt must be one its character
    /// could reach, of a prompt that's enabled and held long enough; a
    /// pose must be a rigid one, finite and within reach.
    fn vet(&mut self, index: usize, msg: ToServer) -> Option<ToServer> {
        let sees = |id: InstanceId| self.host.sees(index, id);
        match msg {
            ToServer::Remote(mut m) => {
                let to_server = matches!(
                    m.kind,
                    RemoteKind::FireServer
                        | RemoteKind::InvokeServer { .. }
                        | RemoteKind::Reply { .. }
                );
                if !to_server {
                    return None;
                }
                if m.remote.is_some_and(|r| !sees(r)) {
                    // An invoke is answered (with an error) all the same,
                    // or its caller would wait for good.
                    if !matches!(m.kind, RemoteKind::InvokeServer { .. }) {
                        return None;
                    }
                    m.remote = None;
                }
                for arg in &mut m.args {
                    // References first: a raw one becomes the instance.
                    arg.map_instances(&|id| sees(id).then_some(id));
                    scriptable(arg);
                }
                Some(ToServer::Remote(m))
            }
            ToServer::Click { detector, event } => {
                let ok = sees(detector) && self.click_allowed(index, detector, event);
                ok.then_some(ToServer::Click { detector, event })
            }
            ToServer::MoveTool { tool, parent, grip } => {
                (sees(tool) && sees(parent)).then_some(ToServer::MoveTool { tool, parent, grip })
            }
            ToServer::ActivateTool(a) => sees(a.tool).then_some(ToServer::ActivateTool(a)),
            ToServer::Prompt(p) => {
                (sees(p.prompt) && self.prompt_allowed(index, p)).then_some(ToServer::Prompt(p))
            }
            ToServer::Pose {
                part,
                cframe,
                linear,
                angular,
            } => (sane_pose(&cframe, linear, angular) && sees(part) && self.owns(index, part))
                .then_some(ToServer::Pose {
                    part,
                    cframe,
                    linear,
                    angular,
                }),
        }
    }

    /// Where client `index`'s character is on the server.
    fn character_position(&self, index: usize) -> Option<Vec3> {
        let dom = &self.host.server().runtime().world().dom;
        let root = rook_lua::character_root(dom, self.clients[index].player)?;
        Some(dom.cframe_property(root, "CFrame")?.position)
    }

    /// Whether client `index`'s character is within the detector's
    /// `MaxActivationDistance` (and the slack) of the part it's in, or of
    /// a part of the Model it's in.
    fn reaches_detector(&self, index: usize, detector: InstanceId) -> bool {
        let Some(from) = self.character_position(index) else {
            return false;
        };
        let dom = &self.host.server().runtime().world().dom;
        let max = dom
            .float_property(detector, "MaxActivationDistance")
            .unwrap_or(32.0)
            + REACH_SLACK;
        let Some(owner) = dom.parent(detector) else {
            return false;
        };
        let near = |part: InstanceId| {
            dom.is_a(part, "BasePart") && box_distance(dom, part, from).is_some_and(|d| d <= max)
        };
        if dom.is_a(owner, "BasePart") {
            return near(owner);
        }
        dom.is_a(owner, "Model") && dom.descendants(owner).into_iter().any(near)
    }

    /// Whether client `index`'s player owns `part`'s assembly, so its pose
    /// counts (the engine checks again as it applies it).
    fn owns(&self, index: usize, part: InstanceId) -> bool {
        let mut w = self.host.server().runtime().world_mut();
        rook_lua::network_owner(&mut w, part) == Some(self.clients[index].player)
    }

    /// A ClickDetector event from client `index`: the detector must be in
    /// Workspace, and a click or the start of a hover within its reach; a
    /// hover ends only after it began.
    fn click_allowed(&mut self, index: usize, detector: InstanceId, event: &str) -> bool {
        let in_workspace = {
            let dom = &self.host.server().runtime().world().dom;
            let workspace = dom.find_service("Workspace");
            dom.is_a(detector, "ClickDetector")
                && workspace.is_some_and(|ws| dom.is_ancestor_of(ws, detector))
        };
        if !in_workspace {
            return false;
        }
        let hovered = &mut self.clients[index].hovered;
        if event == "MouseHoverLeave" {
            let Some(at) = hovered.iter().position(|&d| d == detector) else {
                return false;
            };
            hovered.remove(at);
            return true;
        }
        if !self.reaches_detector(index, detector) {
            return false;
        }
        if event == "MouseHoverEnter" {
            let hovered = &mut self.clients[index].hovered;
            if hovered.contains(&detector) {
                return false;
            }
            if hovered.len() >= MAX_PROMPTS {
                hovered.remove(0);
            }
            hovered.push(detector);
        }
        true
    }

    /// Whether client `index` may press `prompt` now: an enabled
    /// ProximityPrompt in Workspace its character reaches.
    fn pressable(&self, index: usize, prompt: InstanceId) -> bool {
        let dom = &self.host.server().runtime().world().dom;
        if !dom.is_live(prompt) {
            return false;
        }
        let workspace = dom.find_service("Workspace");
        let max = dom
            .float_property(prompt, "MaxActivationDistance")
            .unwrap_or(10.0)
            + REACH_SLACK;
        dom.is_a(prompt, "ProximityPrompt")
            && dom.bool_property(prompt, "Enabled") != Some(false)
            && workspace.is_some_and(|ws| dom.is_ancestor_of(ws, prompt))
            && self.character_position(index).is_some_and(|from| {
                rook_lua::prompt_position(dom, prompt).is_some_and(|at| at.distance(from) <= max)
            })
    }

    /// How long `prompt` must be held, less the network's slack.
    fn hold_needed(&self, prompt: InstanceId) -> f64 {
        let dom = &self.host.server().runtime().world().dom;
        let hold = dom.number_property(prompt, "HoldDuration").unwrap_or(0.0);
        hold - HOLD_SLACK.min(hold / 4.0)
    }

    /// A prompt action from client `index`. A hold begins on a pressable
    /// prompt with a `HoldDuration`, and counts only while the prompt stays
    /// pressable (`expire_holds`); a release ends it, complete once held
    /// long enough. A trigger needs a pressable prompt that's instant or
    /// whose hold completed, and the trigger's release before another.
    fn prompt_allowed(&mut self, index: usize, action: rook_lua::PromptAction) -> bool {
        use rook_lua::PromptActionKind as Kind;
        let now = self.host.server().now();
        let prompt = action.prompt;
        let pressable = self.pressable(index, prompt);
        let instant = {
            let dom = &self.host.server().runtime().world().dom;
            dom.number_property(prompt, "HoldDuration").unwrap_or(0.0) <= 0.0
        };
        let needed = self.hold_needed(prompt);
        let prompts = &mut self.clients[index].prompts;
        let at = prompts.iter().position(|h| h.prompt == prompt);
        let state = at.map(|i| prompts[i].state);
        let next = match (action.kind, state) {
            (Kind::HoldBegan, None) if pressable && !instant => Some(HoldState::Holding(now)),
            (Kind::HoldEnded, Some(HoldState::Holding(since))) => {
                // Let go: complete if held long enough, else forgotten.
                (now - since >= needed).then_some(HoldState::Completed(now))
            }
            (Kind::Triggered, None) if pressable && instant => Some(HoldState::Triggered),
            (Kind::Triggered, Some(HoldState::Completed(_))) if pressable => {
                Some(HoldState::Triggered)
            }
            (Kind::Triggered, Some(HoldState::Holding(since)))
                if pressable && now - since >= needed =>
            {
                Some(HoldState::Triggered)
            }
            (Kind::TriggerEnded, Some(HoldState::Triggered)) => None,
            _ => return false,
        };
        match (at, next) {
            (Some(i), Some(state)) => prompts[i].state = state,
            (Some(i), None) => {
                prompts.remove(i);
            }
            (None, Some(state)) => {
                if prompts.len() >= MAX_PROMPTS {
                    return false;
                }
                prompts.push(PromptHold { prompt, state });
            }
            (None, None) => {}
        }
        true
    }

    /// Forget holds of prompts no longer pressable (time while one isn't
    /// doesn't count), completed holds whose trigger didn't come, and
    /// anything of a prompt destroyed.
    fn expire_holds(&mut self) {
        let now = self.host.server().now();
        for index in 0..self.clients.len() {
            let prompts = std::mem::take(&mut self.clients[index].prompts);
            let kept = (prompts.into_iter())
                .filter(|h| match h.state {
                    HoldState::Holding(_) => self.pressable(index, h.prompt),
                    HoldState::Completed(at) => {
                        now - at <= HOLD_COMPLETE_WAIT && self.pressable(index, h.prompt)
                    }
                    HoldState::Triggered => {
                        self.host.server().runtime().world().dom.is_live(h.prompt)
                    }
                })
                .collect();
            self.clients[index].prompts = kept;
            let hovered = std::mem::take(&mut self.clients[index].hovered);
            let dom = &self.host.server().runtime().world().dom;
            self.clients[index].hovered = hovered.into_iter().filter(|&d| dom.is_live(d)).collect();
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
        if stepped {
            self.expire_holds();
        }
        // Remote calls, effects and ownership go to full clients, as a
        // Rook server sends them; they aren't for a viewer, but the host
        // keeps them until taken.
        let mut batches: Vec<Vec<ToClient>> = vec![Vec::new(); self.clients.len()];
        for (index, m) in self.host.outgoing() {
            match batches.get_mut(index) {
                Some(batch) if self.clients[index].full => batch.push(m),
                // A viewer can't answer an invoke: it fails now.
                _ => self.host.refuse(&m),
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
                    out.extend(binary(&client.conn, wire::encode_to_client(&full)));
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

/// A binary frame as the WebSocket messages that carry it (`wire::split`:
/// the agent takes messages up to 1 MiB).
fn binary(conn: &str, frame: Vec<u8>) -> impl Iterator<Item = Out> + '_ {
    wire::split(frame).into_iter().map(move |piece| Out {
        conn: conn.to_owned(),
        frame: Frame::Binary(piece),
    })
}

/// Only what a script can send in a remote call: datatypes it has (not
/// raw references, enums or attribute maps, which become nil), in tables
/// whose nil keys go.
fn scriptable(v: &mut NetValue) {
    match v {
        NetValue::Data(d) if !rook_lua::is_net_datatype(d) => *v = NetValue::Nil,
        NetValue::Table(entries) => {
            for (k, v) in entries.iter_mut() {
                scriptable(k);
                scriptable(v);
            }
            entries.retain(|(k, _)| *k != NetValue::Nil);
        }
        _ => {}
    }
}

/// How far `from` is from `part`'s box (0 inside it).
fn box_distance(dom: &rook_dom::Dom, part: InstanceId, from: Vec3) -> Option<f32> {
    let cf = dom.cframe_property(part, "CFrame")?;
    let half = dom.vector3_property(part, "Size")? * 0.5;
    let local = cf.rotation.transpose() * (from - cf.position);
    Some((local.abs() - half).max(Vec3::ZERO).length())
}

/// A pose the server may take: finite, within reach of the origin and of a
/// sane speed, its rotation a rotation (orthonormal, not a reflection).
fn sane_pose(cframe: &CFrame, linear: Vec3, angular: Vec3) -> bool {
    let r = cframe.rotation;
    let [x, y, z] = [r.x_axis, r.y_axis, r.z_axis];
    let unit = |c: Vec3| c.is_finite() && (c.length() - 1.0).abs() < 1e-2;
    cframe.position.is_finite()
        && cframe.position.abs().max_element() < MAX_POSE_DISTANCE
        && unit(x)
        && unit(y)
        && unit(z)
        && x.dot(y).abs() < 1e-2
        && y.dot(z).abs() < 1e-2
        && z.dot(x).abs() < 1e-2
        && r.determinant() > 0.0
        && [linear, angular]
            .iter()
            .all(|v| v.is_finite() && v.length() < MAX_POSE_SPEED)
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
