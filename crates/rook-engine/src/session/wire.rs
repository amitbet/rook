//! The session's messages ([`Joined`], [`ToClient`], [`ToServer`]) as
//! bytes, for a server and client in different processes: a browser
//! client talking to a hosted server over a WebSocket
//! (`apps/rook-dynapp/README.md#full-clients`).
//!
//! # Frames
//!
//! Every frame starts with two bytes: [`VERSION`], then its kind
//! (`1` [`Joined`], `2` a batch of [`ToClient`], `3` a batch of
//! [`ToServer`]). A `Joined` frame then holds the sender's
//! [`database_fingerprint`] (8 bytes, little endian) and the message; a
//! batch a count and that many messages. A peer built with another version
//! or another reflection database fails with [`WireError::Version`] or
//! [`WireError::Database`] rather than misreading what follows.
//!
//! # Encoding
//!
//! Hand-written and compact, since replicated property changes of moving
//! parts arrive every tick: unsigned integers are LEB128 varints, signed
//! ones zigzag varints, floats little-endian `f32`/`f64` exactly as the
//! engine stores them, strings and byte strings a varint length and the
//! bytes. An instance id is its slot index and version as two varints
//! (three bytes for most). A CFrame is its position and, when its rotation
//! is one of the 24 axis-aligned ones (bit for bit), one byte for it, else
//! the nine floats. Every value round-trips bit for bit, with two
//! exceptions that change nothing a reader sees: a MaterialColors goes as
//! Roblox's 69 bytes (every material's color, so one that states only some
//! arrives with the defaults filled in), and an `rbx_types::Attributes`
//! value map carries no instance references (Roblox allows none there).
//!
//! [`ClassId`], [`PropertyId`] and [`EnumId`] go as their numbers: they
//! index Rook's compiled-in reflection database, sorted by name
//! (`rook_reflection::Database::build`), so two builds with the same
//! database agree on them. The `Joined` frame's fingerprint checks that.
//!
//! # Untrusted input
//!
//! The server decodes [`ToServer`] from anyone who connects, so decoding
//! never panics, and returns a [`WireError`] instead of reading what it
//! can't trust. Every count is checked against the bytes left (an item
//! takes at least so many), and what decoding reserves for it is charged
//! to a budget of [`BUDGET_PER_BYTE`] times the frame's size: an honest
//! frame's items each own bytes of their own, so they always fit, while
//! nested counts that claim the same bytes again run out of it. Instance
//! trees decode without recursion; remote-call tables nest at most
//! [`MAX_NET_DEPTH`] deep, as deep as a script's copy of a table goes, so
//! whatever encodes also decodes. Class, property and enum ids must be the
//! database's, and so must the enum items of remote-call values (property
//! values may carry a place's unknown enums as they are).
//!
//! Terrain voxels (in server-to-client frames only) are exempt from the
//! budget: a chunk of one material takes a few bytes and decodes to 32768
//! voxels, and a client holds whatever terrain its server has anyway.
//!
//! # Large frames
//!
//! A WebSocket message may be capped below a frame's size (the DynApp
//! agent's at 1 MiB). [`split`] cuts a frame into pieces of at most
//! [`MAX_PIECE`] bytes, each `[VERSION, 4, last]` and a slice, and a
//! [`Reassembler`] joins them. Pieces carry no sequence numbers: the
//! transport must deliver them in order with nothing between them, as
//! one WebSocket does.

use std::sync::OnceLock;

use glam::{IVec3, Mat3, Vec3};
use rook_dom::{Attributes, InstanceId};
use rook_lua::{
    EffectCall, NetValue, OwnedHere, PromptAction, PromptActionKind, RemoteKind, RemoteMessage,
    SignalBehavior, ToolActivation,
};
use rook_net::{Node, NodeClass, Snapshot, Update};
use rook_reflection::{ClassId, EnumId, PropertyId};
use rook_terrain::grid::edit::Bounds;
use rook_terrain::{CHUNK_LEN, Grid, StoredChunk, TerrainMaterial, Voxel};
use rook_types::{CFrame, Color3, InstanceRef, UDim, UDim2, Value, Vector2, Vector3};

use crate::bridges::input::ClickKind;
use crate::session::host::{Joined, ToClient, ToServer};

/// The protocol's version: the first byte of every frame. Bump it with any
/// change to the encoding.
pub const VERSION: u8 = 1;

const KIND_JOINED: u8 = 1;
const KIND_TO_CLIENT: u8 = 2;
const KIND_TO_SERVER: u8 = 3;
const KIND_PIECE: u8 = 4;

/// Deepest nesting of remote-call tables (and attribute maps in values),
/// as deep as `rook_lua` copies a Luau table.
pub const MAX_NET_DEPTH: u32 = 64;
/// What decoding may reserve, per byte of the frame (plus
/// [`BUDGET_BASE`]). No item in memory is more than this many times its
/// smallest encoding, which `budget_covers_every_item` checks.
pub const BUDGET_PER_BYTE: usize = 128;
pub const BUDGET_BASE: usize = 1 << 20;
/// The largest piece [`split`] makes: under the DynApp agent's 1 MiB
/// WebSocket message limit, with room to spare.
pub const MAX_PIECE: usize = 900 << 10;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum WireError {
    #[error("the peer speaks wire protocol version {got}, this build {want}")]
    Version { got: u8, want: u8 },
    #[error(
        "the peer was built with another reflection database (fingerprint {got:016x}, ours {want:016x})"
    )]
    Database { got: u64, want: u64 },
    #[error("expected a {want} frame, got frame kind {got}")]
    Kind { got: u8, want: &'static str },
    #[error("the frame ends early")]
    Truncated,
    #[error("invalid {0}")]
    Invalid(&'static str),
    #[error("nested too deeply")]
    TooDeep,
    #[error("{0} bytes left over after the frame")]
    Trailing(usize),
}

type Result<T> = std::result::Result<T, WireError>;

/// A hash of the reflection database's classes, properties and enums in id
/// order: two builds agree on every id exactly when theirs match.
pub fn database_fingerprint() -> u64 {
    static FINGERPRINT: OnceLock<u64> = OnceLock::new();
    *FINGERPRINT.get_or_init(|| {
        let db = rook_reflection::database();
        let mut h = Fnv::default();
        for class in db.classes() {
            h.str(class.name);
            h.u64(class.superclass.map_or(u64::MAX, |c| u64::from(c.0)));
        }
        for i in 0..db.property_count() {
            let p = db.property(PropertyId(i as u32));
            h.str(p.name);
            h.u64(u64::from(p.owner.0));
        }
        for e in db.enums() {
            h.str(e.name);
            for &(name, value) in &e.items {
                h.str(name);
                h.u64(u64::from(value));
            }
        }
        h.0
    })
}

/// FNV-1a: tiny, and the same on every target.
struct Fnv(u64);

impl Default for Fnv {
    fn default() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }
}

impl Fnv {
    fn bytes(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = (self.0 ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
        }
    }

    fn str(&mut self, s: &str) {
        self.u64(s.len() as u64);
        self.bytes(s.as_bytes());
    }

    fn u64(&mut self, v: u64) {
        self.bytes(&v.to_le_bytes());
    }
}

// --- Frames ---------------------------------------------------------------

/// The frame a joining client starts from.
pub fn encode_joined(joined: &Joined) -> Vec<u8> {
    let mut w = Vec::with_capacity(64 << 10);
    w.extend_from_slice(&[VERSION, KIND_JOINED]);
    w.extend_from_slice(&database_fingerprint().to_le_bytes());
    put_node(&mut w, &joined.snapshot.root);
    put_var(&mut w, joined.snapshot.services.len() as u64);
    for (name, node) in &joined.snapshot.services {
        put_str(&mut w, name);
        put_node(&mut w, node);
    }
    put_id(&mut w, joined.player);
    w.push(match joined.signal_behavior {
        SignalBehavior::Immediate => 0,
        SignalBehavior::Deferred => 1,
    });
    w
}

pub fn decode_joined(bytes: &[u8]) -> Result<Joined> {
    let mut r = Reader::frame(bytes, KIND_JOINED, "Joined")?;
    let got = u64::from_le_bytes(r.array()?);
    let want = database_fingerprint();
    if got != want {
        return Err(WireError::Database { got, want });
    }
    let root = r.node()?;
    let (n, mut services) = r.vec::<(String, Node)>(9)?;
    for _ in 0..n {
        services.push((r.string()?, r.node()?));
    }
    let player = r.id()?;
    let signal_behavior = match r.u8()? {
        0 => SignalBehavior::Immediate,
        1 => SignalBehavior::Deferred,
        _ => return Err(WireError::Invalid("signal behavior")),
    };
    r.end()?;
    Ok(Joined {
        snapshot: Snapshot { root, services },
        player,
        signal_behavior,
    })
}

/// One frame holding `messages` in order: what a server sends a client
/// each tick.
pub fn encode_to_client(messages: &[ToClient]) -> Vec<u8> {
    let mut w = Vec::with_capacity(256);
    w.extend_from_slice(&[VERSION, KIND_TO_CLIENT]);
    put_var(&mut w, messages.len() as u64);
    for m in messages {
        put_to_client(&mut w, m);
    }
    w
}

pub fn decode_to_client(bytes: &[u8]) -> Result<Vec<ToClient>> {
    let mut r = Reader::frame(bytes, KIND_TO_CLIENT, "ToClient")?;
    let (n, mut out) = r.vec::<ToClient>(2)?;
    for _ in 0..n {
        out.push(r.client_message()?);
    }
    r.end()?;
    Ok(out)
}

/// One frame holding `messages` in order: what a client sends the server.
pub fn encode_to_server(messages: &[ToServer]) -> Vec<u8> {
    let mut w = Vec::with_capacity(128);
    w.extend_from_slice(&[VERSION, KIND_TO_SERVER]);
    put_var(&mut w, messages.len() as u64);
    for m in messages {
        put_to_server(&mut w, m);
    }
    w
}

/// Safe on untrusted input (the module documentation says how).
pub fn decode_to_server(bytes: &[u8]) -> Result<Vec<ToServer>> {
    let mut r = Reader::frame(bytes, KIND_TO_SERVER, "ToServer")?;
    let (n, mut out) = r.vec::<ToServer>(4)?;
    for _ in 0..n {
        out.push(r.server_message()?);
    }
    r.end()?;
    Ok(out)
}

/// `frame` as the messages to send: itself if it's at most [`MAX_PIECE`]
/// bytes, else pieces a [`Reassembler`] joins.
pub fn split(frame: Vec<u8>) -> Vec<Vec<u8>> {
    if frame.len() <= MAX_PIECE {
        return vec![frame];
    }
    let body = MAX_PIECE - 3;
    let n = frame.len().div_ceil(body);
    (frame.chunks(body).enumerate())
        .map(|(i, slice)| {
            let mut piece = Vec::with_capacity(slice.len() + 3);
            piece.extend_from_slice(&[VERSION, KIND_PIECE, u8::from(i + 1 == n)]);
            piece.extend_from_slice(slice);
            piece
        })
        .collect()
}

/// Joins the pieces [`split`] made back into frames, up to a limit.
///
/// Pieces carry no sequence numbers: they must arrive in order, with
/// nothing between them, as they do over one WebSocket (ordered and
/// reliable). Anything else is an error, which drops the frame being
/// joined.
#[derive(Debug)]
pub struct Reassembler {
    buf: Vec<u8>,
    limit: usize,
}

impl Reassembler {
    /// Frames of at most `limit` bytes.
    pub fn new(limit: usize) -> Self {
        Self {
            buf: Vec::new(),
            limit,
        }
    }

    /// Forget a frame half joined (a new connection starts clean).
    pub fn reset(&mut self) {
        self.buf = Vec::new();
    }

    /// The frame `message` completes, if it does: a whole frame is itself,
    /// a piece waits for the last of its frame. An empty or oversized
    /// piece, a whole frame between pieces, or a frame over the limit
    /// fails, and drops the frame being joined.
    pub fn push<'a>(&'a mut self, message: &'a [u8]) -> Result<Option<std::borrow::Cow<'a, [u8]>>> {
        let result = self.join(message);
        if result.is_err() {
            self.reset();
        }
        result
    }

    fn join<'a>(&mut self, message: &'a [u8]) -> Result<Option<std::borrow::Cow<'a, [u8]>>> {
        let (last, body) = match message {
            [VERSION, KIND_PIECE, last @ (0 | 1), body @ ..] => (*last == 1, body),
            [VERSION, KIND_PIECE, ..] => return Err(WireError::Invalid("piece")),
            _ if !self.buf.is_empty() => return Err(WireError::Invalid("frame between pieces")),
            _ if message.len() > self.limit => return Err(WireError::Invalid("frame size")),
            _ => return Ok(Some(std::borrow::Cow::Borrowed(message))),
        };
        if body.is_empty() || message.len() > MAX_PIECE {
            return Err(WireError::Invalid("piece size"));
        }
        if self.buf.len() + body.len() > self.limit {
            return Err(WireError::Invalid("frame size"));
        }
        self.buf.extend_from_slice(body);
        if !last {
            return Ok(None);
        }
        Ok(Some(std::borrow::Cow::Owned(std::mem::take(&mut self.buf))))
    }
}

// --- Writing --------------------------------------------------------------

fn put_var(w: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        w.push(v as u8 | 0x80);
        v >>= 7;
    }
    w.push(v as u8);
}

fn put_zig(w: &mut Vec<u8>, v: i64) {
    put_var(w, ((v << 1) ^ (v >> 63)) as u64);
}

fn put_f32(w: &mut Vec<u8>, v: f32) {
    w.extend_from_slice(&v.to_le_bytes());
}

fn put_f64(w: &mut Vec<u8>, v: f64) {
    w.extend_from_slice(&v.to_le_bytes());
}

fn put_bool(w: &mut Vec<u8>, v: bool) {
    w.push(u8::from(v));
}

fn put_bytes(w: &mut Vec<u8>, b: &[u8]) {
    put_var(w, b.len() as u64);
    w.extend_from_slice(b);
}

fn put_str(w: &mut Vec<u8>, s: &str) {
    put_bytes(w, s.as_bytes());
}

fn put_vec3(w: &mut Vec<u8>, v: Vec3) {
    for c in v.to_array() {
        put_f32(w, c);
    }
}

fn put_i16(w: &mut Vec<u8>, v: i16) {
    w.extend_from_slice(&v.to_le_bytes());
}

/// Slot index, then version: both small for live instances.
fn put_id(w: &mut Vec<u8>, id: InstanceId) {
    put_ref(w, id.to_ref());
}

fn put_ref(w: &mut Vec<u8>, r: InstanceRef) {
    put_var(w, r.0 & 0xffff_ffff);
    put_var(w, r.0 >> 32);
}

/// `None` is a lone 0; otherwise the index goes up by one.
fn put_opt_ref(w: &mut Vec<u8>, r: Option<InstanceRef>) {
    match r {
        None => w.push(0),
        Some(r) => {
            put_var(w, (r.0 & 0xffff_ffff) + 1);
            put_var(w, r.0 >> 32);
        }
    }
}

fn put_opt_id(w: &mut Vec<u8>, id: Option<InstanceId>) {
    put_opt_ref(w, id.map(InstanceId::to_ref));
}

/// A rotation column that is exactly a signed axis (zeros +0.0): its axis
/// times two, plus one if negative.
fn axis_code(v: Vec3) -> Option<u8> {
    let c = v.to_array();
    let mut code = None;
    for (i, x) in c.iter().enumerate() {
        match x.to_bits() {
            0 => {}
            b if b == 1f32.to_bits() && code.is_none() => code = Some(i as u8 * 2),
            b if b == (-1f32).to_bits() && code.is_none() => code = Some(i as u8 * 2 + 1),
            _ => return None,
        }
    }
    code
}

fn axis_of(code: u8) -> Vec3 {
    let mut c = [0.0; 3];
    c[usize::from(code / 2)] = if code.is_multiple_of(2) { 1.0 } else { -1.0 };
    Vec3::from_array(c)
}

/// The axis-aligned rotation with these first two columns, its zeros +0.0
/// (`+ 0.0` turns a cross product's -0.0 into +0.0).
fn axis_rotation(x: u8, y: u8) -> Mat3 {
    let (x, y) = (axis_of(x), axis_of(y));
    Mat3::from_cols(x, y, x.cross(y) + Vec3::splat(0.0))
}

/// 1 to 36 for the 24 axis-aligned rotations, bit for bit.
fn rotation_id(m: &Mat3) -> Option<u8> {
    let x = axis_code(m.x_axis)?;
    let y = axis_code(m.y_axis)?;
    if x / 2 == y / 2 {
        return None;
    }
    let canonical = axis_rotation(x, y);
    let same = (canonical.z_axis.to_array().iter())
        .zip(m.z_axis.to_array())
        .all(|(a, b)| a.to_bits() == b.to_bits());
    same.then_some(1 + x * 6 + y)
}

fn put_cframe(w: &mut Vec<u8>, cf: &CFrame) {
    put_vec3(w, cf.position);
    match rotation_id(&cf.rotation) {
        Some(id) => w.push(id),
        None => {
            w.push(0);
            for col in [cf.rotation.x_axis, cf.rotation.y_axis, cf.rotation.z_axis] {
                put_vec3(w, col);
            }
        }
    }
}

fn put_rbx_vec3(w: &mut Vec<u8>, v: rbx_types::Vector3) {
    put_vec3(w, Vec3::new(v.x, v.y, v.z));
}

fn put_rbx_vec2(w: &mut Vec<u8>, v: rbx_types::Vector2) {
    put_f32(w, v.x);
    put_f32(w, v.y);
}

fn put_udim(w: &mut Vec<u8>, u: UDim) {
    put_f32(w, u.scale);
    put_zig(w, i64::from(u.offset));
}

fn rbx_ref_bits(r: rbx_types::Ref) -> u128 {
    // `Ref` shows its number only as hex.
    u128::from_str_radix(&r.to_string(), 16).unwrap_or(0)
}

mod tag {
    //! Value kinds, in `rook_types::Value`'s order.
    pub(super) const AXES: u8 = 0;
    pub(super) const BINARY_STRING: u8 = 1;
    pub(super) const BOOL: u8 = 2;
    pub(super) const BRICK_COLOR: u8 = 3;
    pub(super) const CFRAME: u8 = 4;
    pub(super) const COLOR3: u8 = 5;
    pub(super) const COLOR3_UINT8: u8 = 6;
    pub(super) const COLOR_SEQUENCE: u8 = 7;
    pub(super) const CONTENT: u8 = 8;
    pub(super) const CONTENT_ID: u8 = 9;
    pub(super) const ENUM: u8 = 10;
    pub(super) const ENUM_ITEM: u8 = 11;
    pub(super) const FACES: u8 = 12;
    pub(super) const FLOAT32: u8 = 13;
    pub(super) const FLOAT64: u8 = 14;
    pub(super) const FONT: u8 = 15;
    pub(super) const INT32: u8 = 16;
    pub(super) const INT64: u8 = 17;
    pub(super) const MATERIAL_COLORS: u8 = 18;
    pub(super) const NET_ASSET_REF: u8 = 19;
    pub(super) const NUMBER_RANGE: u8 = 20;
    pub(super) const NUMBER_SEQUENCE: u8 = 21;
    pub(super) const OPTIONAL_CFRAME: u8 = 22;
    pub(super) const PHYSICAL_PROPERTIES: u8 = 23;
    pub(super) const RAY: u8 = 24;
    pub(super) const RECT: u8 = 25;
    pub(super) const REF: u8 = 26;
    pub(super) const REGION3: u8 = 27;
    pub(super) const REGION3_INT16: u8 = 28;
    pub(super) const SECURITY_CAPABILITIES: u8 = 29;
    pub(super) const SHARED_STRING: u8 = 30;
    pub(super) const STRING: u8 = 31;
    pub(super) const TAGS: u8 = 32;
    pub(super) const UDIM: u8 = 33;
    pub(super) const UDIM2: u8 = 34;
    pub(super) const UNIQUE_ID: u8 = 35;
    pub(super) const VECTOR2: u8 = 36;
    pub(super) const VECTOR2_INT16: u8 = 37;
    pub(super) const VECTOR3: u8 = 38;
    pub(super) const VECTOR3_INT16: u8 = 39;
    pub(super) const ATTRIBUTES: u8 = 40;
}

fn put_value(w: &mut Vec<u8>, v: &Value) {
    match v {
        Value::Axes(a) => {
            w.push(tag::AXES);
            w.push(a.bits());
        }
        Value::BinaryString(b) => {
            w.push(tag::BINARY_STRING);
            put_bytes(w, b.as_ref());
        }
        &Value::Bool(b) => {
            w.push(tag::BOOL);
            put_bool(w, b);
        }
        &Value::BrickColor(b) => {
            w.push(tag::BRICK_COLOR);
            put_var(w, u64::from(b as u16));
        }
        Value::CFrame(cf) => {
            w.push(tag::CFRAME);
            put_cframe(w, cf);
        }
        Value::Color3(c) => {
            w.push(tag::COLOR3);
            put_vec3(w, Vec3::from_array(c.to_array()));
        }
        Value::Color3uint8(c) => {
            w.push(tag::COLOR3_UINT8);
            w.extend_from_slice(&[c.r, c.g, c.b]);
        }
        Value::ColorSequence(s) => {
            w.push(tag::COLOR_SEQUENCE);
            put_var(w, s.keypoints.len() as u64);
            for k in &s.keypoints {
                put_f32(w, k.time);
                put_vec3(w, Vec3::new(k.color.r, k.color.g, k.color.b));
            }
        }
        Value::Content(c) => {
            w.push(tag::CONTENT);
            match c.value() {
                rbx_types::ContentType::Uri(uri) => {
                    w.push(1);
                    put_str(w, uri);
                }
                rbx_types::ContentType::Object(r) => {
                    w.push(2);
                    w.extend_from_slice(&rbx_ref_bits(*r).to_le_bytes());
                }
                // None, and kinds rbx_types adds later (which Rook doesn't
                // read).
                _ => w.push(0),
            }
        }
        Value::ContentId(c) => {
            w.push(tag::CONTENT_ID);
            put_str(w, c.as_str());
        }
        &Value::Enum(e) => {
            w.push(tag::ENUM);
            put_var(w, u64::from(e));
        }
        Value::EnumItem { enum_type, value } => {
            w.push(tag::ENUM_ITEM);
            put_str(w, enum_type);
            put_var(w, u64::from(*value));
        }
        Value::Faces(f) => {
            w.push(tag::FACES);
            w.push(f.bits());
        }
        &Value::Float32(f) => {
            w.push(tag::FLOAT32);
            put_f32(w, f);
        }
        &Value::Float64(f) => {
            w.push(tag::FLOAT64);
            put_f64(w, f);
        }
        Value::Font(f) => {
            w.push(tag::FONT);
            put_str(w, &f.family);
            put_var(w, u64::from(f.weight.as_u16()));
            w.push(f.style.as_u8());
            match &f.cached_face_id {
                None => w.push(0),
                Some(id) => {
                    w.push(1);
                    put_str(w, id);
                }
            }
        }
        &Value::Int32(i) => {
            w.push(tag::INT32);
            put_zig(w, i64::from(i));
        }
        &Value::Int64(i) => {
            w.push(tag::INT64);
            put_zig(w, i);
        }
        Value::MaterialColors(m) => {
            w.push(tag::MATERIAL_COLORS);
            w.extend_from_slice(&m.encode());
        }
        Value::NetAssetRef(a) => {
            w.push(tag::NET_ASSET_REF);
            put_bytes(w, a.data());
        }
        Value::NumberRange(r) => {
            w.push(tag::NUMBER_RANGE);
            put_f32(w, r.min);
            put_f32(w, r.max);
        }
        Value::NumberSequence(s) => {
            w.push(tag::NUMBER_SEQUENCE);
            put_var(w, s.keypoints.len() as u64);
            for k in &s.keypoints {
                put_vec3(w, Vec3::new(k.time, k.value, k.envelope));
            }
        }
        Value::OptionalCFrame(cf) => {
            w.push(tag::OPTIONAL_CFRAME);
            match cf {
                None => w.push(0),
                Some(cf) => {
                    w.push(1);
                    put_cframe(w, cf);
                }
            }
        }
        Value::PhysicalProperties(p) => {
            w.push(tag::PHYSICAL_PROPERTIES);
            match p {
                rook_types::PhysicalProperties::Default => w.push(0),
                rook_types::PhysicalProperties::Custom(c) => {
                    w.push(1);
                    for f in [
                        c.density(),
                        c.friction(),
                        c.elasticity(),
                        c.friction_weight(),
                        c.elasticity_weight(),
                        c.acoustic_absorption(),
                    ] {
                        put_f32(w, f);
                    }
                }
            }
        }
        Value::Ray(r) => {
            w.push(tag::RAY);
            put_rbx_vec3(w, r.origin);
            put_rbx_vec3(w, r.direction);
        }
        Value::Rect(r) => {
            w.push(tag::RECT);
            put_rbx_vec2(w, r.min);
            put_rbx_vec2(w, r.max);
        }
        &Value::Ref(r) => {
            w.push(tag::REF);
            put_opt_ref(w, r);
        }
        Value::Region3(r) => {
            w.push(tag::REGION3);
            put_rbx_vec3(w, r.min);
            put_rbx_vec3(w, r.max);
        }
        Value::Region3int16(r) => {
            w.push(tag::REGION3_INT16);
            for v in [r.min, r.max] {
                put_i16(w, v.x);
                put_i16(w, v.y);
                put_i16(w, v.z);
            }
        }
        Value::SecurityCapabilities(s) => {
            w.push(tag::SECURITY_CAPABILITIES);
            put_var(w, s.bits());
        }
        Value::SharedString(s) => {
            w.push(tag::SHARED_STRING);
            put_bytes(w, s.data());
        }
        Value::String(s) => {
            w.push(tag::STRING);
            put_str(w, s);
        }
        Value::Tags(t) => {
            w.push(tag::TAGS);
            put_var(w, t.len() as u64);
            for s in t.iter() {
                put_str(w, s);
            }
        }
        &Value::UDim(u) => {
            w.push(tag::UDIM);
            put_udim(w, u);
        }
        &Value::UDim2(u) => {
            w.push(tag::UDIM2);
            put_udim(w, u.x);
            put_udim(w, u.y);
        }
        Value::UniqueId(u) => {
            w.push(tag::UNIQUE_ID);
            put_var(w, u64::from(u.index()));
            put_var(w, u64::from(u.time()));
            w.extend_from_slice(&u.random().to_le_bytes());
        }
        Value::Vector2(v) => {
            w.push(tag::VECTOR2);
            put_f32(w, v.0.x);
            put_f32(w, v.0.y);
        }
        Value::Vector2int16(v) => {
            w.push(tag::VECTOR2_INT16);
            put_i16(w, v.x);
            put_i16(w, v.y);
        }
        Value::Vector3(v) => {
            w.push(tag::VECTOR3);
            put_vec3(w, v.0);
        }
        Value::Vector3int16(v) => {
            w.push(tag::VECTOR3_INT16);
            put_i16(w, v.x);
            put_i16(w, v.y);
            put_i16(w, v.z);
        }
        Value::Attributes(a) => {
            w.push(tag::ATTRIBUTES);
            // Attribute maps hold attribute types, which all have a Value
            // (references, which Roblox doesn't allow in attributes, go as
            // nil).
            let entries: Vec<(&String, Value)> = (a.iter())
                .filter_map(|(k, v)| Some((k, Value::from_variant(v.clone(), |_| None).ok()?)))
                .collect();
            put_var(w, entries.len() as u64);
            for (k, v) in &entries {
                put_str(w, k);
                put_value(w, v);
            }
        }
    }
}

fn put_attributes(w: &mut Vec<u8>, a: &Attributes) {
    let n = a.iter().count();
    put_var(w, n as u64);
    for (k, v) in a.iter() {
        put_str(w, k);
        put_value(w, v);
    }
}

/// An instance tree, depth first, without recursion (however deep it is).
fn put_node(w: &mut Vec<u8>, node: &Node) {
    let mut stack = vec![node];
    while let Some(node) = stack.pop() {
        put_node_head(w, node);
        stack.extend(node.children.iter().rev());
    }
}

/// A node but its children, then how many follow it.
fn put_node_head(w: &mut Vec<u8>, node: &Node) {
    put_id(w, node.id);
    match &node.class {
        NodeClass::Known(c) => put_var(w, u64::from(c.0) + 1),
        NodeClass::Unknown(name) => {
            w.push(0);
            put_str(w, name);
        }
    }
    put_str(w, &node.name);
    put_var(w, node.properties.len() as u64);
    for (p, v) in &node.properties {
        put_var(w, u64::from(p.0));
        put_value(w, v);
    }
    put_attributes(w, &node.attributes);
    put_var(w, node.tags.len() as u64);
    for t in &node.tags {
        put_str(w, t);
    }
    put_var(w, node.children.len() as u64);
}

fn put_voxel(w: &mut Vec<u8>, v: Voxel) {
    w.extend_from_slice(&[v.material as u8, v.occupancy, v.water]);
}

fn put_ivec3(w: &mut Vec<u8>, v: IVec3) {
    for c in v.to_array() {
        put_zig(w, i64::from(c));
    }
}

/// Each stored chunk: uniform as one voxel, dense as runs of equal voxels.
fn put_grid(w: &mut Vec<u8>, grid: &Grid) {
    let chunks = grid.stored_chunks();
    put_var(w, chunks.len() as u64);
    for (at, chunk) in chunks {
        put_ivec3(w, at);
        match chunk {
            StoredChunk::Uniform(v) => {
                w.push(0);
                put_voxel(w, v);
            }
            StoredChunk::Dense(voxels) => {
                w.push(1);
                let mut rest = voxels;
                while let Some(&first) = rest.first() {
                    let run = rest.iter().take_while(|&&v| v == first).count();
                    put_var(w, run as u64);
                    put_voxel(w, first);
                    rest = &rest[run..];
                }
            }
        }
    }
}

mod update {
    pub(super) const PLACE: u8 = 0;
    pub(super) const ADOPT: u8 = 1;
    pub(super) const HIDE: u8 = 2;
    pub(super) const DESTROYING: u8 = 3;
    pub(super) const NAME: u8 = 4;
    pub(super) const PROPERTY: u8 = 5;
    pub(super) const ATTRIBUTE: u8 = 6;
    pub(super) const VOXELS: u8 = 7;
    pub(super) const TAG_ADDED: u8 = 8;
    pub(super) const TAG_REMOVED: u8 = 9;
}

fn put_update(w: &mut Vec<u8>, u: &Update) {
    match u {
        Update::Place { parent, tree } => {
            w.push(update::PLACE);
            put_id(w, *parent);
            put_node(w, tree);
        }
        &Update::Adopt { server, client } => {
            w.push(update::ADOPT);
            put_id(w, server);
            put_id(w, client);
        }
        &Update::Hide(id) => {
            w.push(update::HIDE);
            put_id(w, id);
        }
        &Update::Destroying(id) => {
            w.push(update::DESTROYING);
            put_id(w, id);
        }
        Update::Name { id, name } => {
            w.push(update::NAME);
            put_id(w, *id);
            put_str(w, name);
        }
        Update::Property {
            id,
            property,
            value,
        } => {
            w.push(update::PROPERTY);
            put_id(w, *id);
            put_var(w, u64::from(property.0));
            put_value(w, value);
        }
        Update::Attribute { id, name, value } => {
            w.push(update::ATTRIBUTE);
            put_id(w, *id);
            put_str(w, name);
            match value {
                None => w.push(0),
                Some(v) => {
                    w.push(1);
                    put_value(w, v);
                }
            }
        }
        Update::Voxels { id, bounds, voxels } => {
            w.push(update::VOXELS);
            put_id(w, *id);
            put_ivec3(w, bounds.min);
            put_ivec3(w, bounds.max);
            put_grid(w, voxels);
        }
        Update::TagAdded { id, tag } => {
            w.push(update::TAG_ADDED);
            put_id(w, *id);
            put_str(w, tag);
        }
        Update::TagRemoved { id, tag } => {
            w.push(update::TAG_REMOVED);
            put_id(w, *id);
            put_str(w, tag);
        }
    }
}

mod net {
    pub(super) const NIL: u8 = 0;
    pub(super) const FALSE: u8 = 1;
    pub(super) const TRUE: u8 = 2;
    pub(super) const NUMBER: u8 = 3;
    /// A number that is a whole number below 2^53 (not -0): zigzag.
    pub(super) const INTEGER: u8 = 4;
    pub(super) const STRING: u8 = 5;
    pub(super) const BUFFER: u8 = 6;
    pub(super) const VECTOR3: u8 = 7;
    pub(super) const INSTANCE: u8 = 8;
    pub(super) const ENUM_ITEM: u8 = 9;
    pub(super) const DATA: u8 = 10;
    pub(super) const TABLE: u8 = 11;
}

/// Whole numbers every f64 holds exactly.
const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_992.0;

fn put_net(w: &mut Vec<u8>, v: &NetValue) {
    match v {
        NetValue::Nil => w.push(net::NIL),
        NetValue::Bool(false) => w.push(net::FALSE),
        NetValue::Bool(true) => w.push(net::TRUE),
        &NetValue::Number(n) => {
            let whole = n.fract() == 0.0 && n.abs() < MAX_SAFE_INTEGER;
            if whole && !(n == 0.0 && n.is_sign_negative()) {
                w.push(net::INTEGER);
                put_zig(w, n as i64);
            } else {
                w.push(net::NUMBER);
                put_f64(w, n);
            }
        }
        NetValue::String(s) => {
            w.push(net::STRING);
            put_bytes(w, s);
        }
        NetValue::Buffer(b) => {
            w.push(net::BUFFER);
            put_bytes(w, b);
        }
        &NetValue::Vector3(v) => {
            w.push(net::VECTOR3);
            put_vec3(w, Vec3::from_array(v));
        }
        &NetValue::Instance(id) => {
            w.push(net::INSTANCE);
            put_id(w, id);
        }
        &NetValue::EnumItem(e, value) => {
            w.push(net::ENUM_ITEM);
            put_var(w, u64::from(e.0));
            put_var(w, u64::from(value));
        }
        NetValue::Data(v) => {
            w.push(net::DATA);
            put_value(w, v);
        }
        NetValue::Table(entries) => {
            w.push(net::TABLE);
            put_var(w, entries.len() as u64);
            for (k, v) in entries {
                put_net(w, k);
                put_net(w, v);
            }
        }
    }
}

fn put_remote(w: &mut Vec<u8>, m: &RemoteMessage) {
    put_opt_id(w, m.remote);
    match m.kind {
        RemoteKind::FireServer => w.push(0),
        RemoteKind::FireClient { player } => {
            w.push(1);
            put_id(w, player);
        }
        RemoteKind::FireAllClients => w.push(2),
        RemoteKind::InvokeServer { call } => {
            w.push(3);
            put_var(w, call);
        }
        RemoteKind::InvokeClient { player, call } => {
            w.push(4);
            put_id(w, player);
            put_var(w, call);
        }
        RemoteKind::Reply { call, ok } => {
            w.push(5);
            put_var(w, call);
            put_bool(w, ok);
        }
    }
    put_var(w, m.args.len() as u64);
    for a in &m.args {
        put_net(w, a);
    }
}

fn put_activation(w: &mut Vec<u8>, a: ToolActivation) {
    put_id(w, a.tool);
    put_bool(w, a.activated);
}

fn put_to_client(w: &mut Vec<u8>, m: &ToClient) {
    match m {
        ToClient::Remote(r) => {
            w.push(0);
            put_remote(w, r);
        }
        ToClient::Updates { time, updates } => {
            w.push(1);
            put_f64(w, *time);
            put_var(w, updates.len() as u64);
            for u in updates {
                put_update(w, u);
            }
        }
        ToClient::Effects(calls) => {
            w.push(2);
            put_var(w, calls.len() as u64);
            for &(id, call) in calls {
                put_id(w, id);
                match call {
                    EffectCall::Emit(n) => {
                        w.push(0);
                        put_var(w, u64::from(n));
                    }
                    EffectCall::Clear => w.push(1),
                    EffectCall::TextureOffset(f) => {
                        w.push(2);
                        put_f32(w, f);
                    }
                    EffectCall::Line(a, b) => {
                        w.push(3);
                        put_vec3(w, a);
                        put_vec3(w, b);
                    }
                }
            }
        }
        &ToClient::ActivateTool(a) => {
            w.push(3);
            put_activation(w, a);
        }
        ToClient::Owned(owned) => {
            w.push(4);
            put_var(w, owned.parts.len() as u64);
            for &p in &owned.parts {
                put_id(w, p);
            }
            put_bool(w, owned.character);
        }
    }
}

fn put_to_server(w: &mut Vec<u8>, m: &ToServer) {
    match m {
        ToServer::Remote(r) => {
            w.push(0);
            put_remote(w, r);
        }
        &ToServer::Click { detector, event } => {
            w.push(1);
            put_id(w, detector);
            // An event no ClickKind has can't be read back: 255 fails the
            // decode rather than firing something else.
            let kind = ClickKind::ALL.iter().position(|k| k.event() == event);
            w.push(kind.map_or(u8::MAX, |k| k as u8));
        }
        &ToServer::MoveTool { tool, parent, grip } => {
            w.push(2);
            put_id(w, tool);
            put_id(w, parent);
            put_opt_id(w, grip);
        }
        &ToServer::ActivateTool(a) => {
            w.push(3);
            put_activation(w, a);
        }
        &ToServer::Prompt(PromptAction { prompt, kind }) => {
            w.push(4);
            put_id(w, prompt);
            w.push(match kind {
                PromptActionKind::HoldBegan => 0,
                PromptActionKind::HoldEnded => 1,
                PromptActionKind::Triggered => 2,
                PromptActionKind::TriggerEnded => 3,
            });
        }
        ToServer::Pose {
            part,
            cframe,
            linear,
            angular,
        } => {
            w.push(5);
            put_id(w, *part);
            put_cframe(w, cframe);
            put_vec3(w, *linear);
            put_vec3(w, *angular);
        }
    }
}

// --- Reading --------------------------------------------------------------

/// What decoding a frame of `len` bytes may reserve (saturating: on a
/// 32-bit target a large frame's budget is all memory, and reserving
/// fails rather than overflowing).
fn budget(len: usize) -> usize {
    len.saturating_mul(BUDGET_PER_BYTE)
        .saturating_add(BUDGET_BASE)
}

struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
    /// Remote-call table and attribute-map nesting.
    net_depth: u32,
    /// Bytes decoding may still reserve.
    budget: usize,
}

impl<'a> Reader<'a> {
    /// After checking the version and kind.
    fn frame(buf: &'a [u8], kind: u8, want: &'static str) -> Result<Self> {
        let (&version, &got) = match buf {
            [v, k, ..] => (v, k),
            [v] => (v, &0),
            [] => return Err(WireError::Truncated),
        };
        if version != VERSION {
            return Err(WireError::Version {
                got: version,
                want: VERSION,
            });
        }
        if buf.len() < 2 {
            return Err(WireError::Truncated);
        }
        if got != kind {
            return Err(WireError::Kind { got, want });
        }
        Ok(Self {
            buf,
            pos: 2,
            net_depth: 0,
            budget: budget(buf.len()),
        })
    }

    fn end(&self) -> Result<()> {
        match self.buf.len() - self.pos {
            0 => Ok(()),
            n => Err(WireError::Trailing(n)),
        }
    }

    fn remaining(&self) -> usize {
        self.buf.len() - self.pos
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        if n > self.remaining() {
            return Err(WireError::Truncated);
        }
        let s = &self.buf[self.pos..self.pos + n];
        self.pos += n;
        Ok(s)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        let s = self.take(N)?;
        let mut a = [0; N];
        a.copy_from_slice(s);
        Ok(a)
    }

    fn u8(&mut self) -> Result<u8> {
        let &b = self.buf.get(self.pos).ok_or(WireError::Truncated)?;
        self.pos += 1;
        Ok(b)
    }

    fn bool(&mut self) -> Result<bool> {
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(WireError::Invalid("bool")),
        }
    }

    fn var(&mut self) -> Result<u64> {
        let mut v = 0u64;
        for shift in (0..64).step_by(7) {
            let b = self.u8()?;
            let bits = u64::from(b & 0x7f);
            if shift == 63 && bits > 1 {
                return Err(WireError::Invalid("varint"));
            }
            v |= bits << shift;
            if b & 0x80 == 0 {
                return Ok(v);
            }
        }
        Err(WireError::Invalid("varint"))
    }

    fn var_u32(&mut self) -> Result<u32> {
        u32::try_from(self.var()?).map_err(|_| WireError::Invalid("number"))
    }

    fn zig(&mut self) -> Result<i64> {
        let v = self.var()?;
        Ok((v >> 1) as i64 ^ -((v & 1) as i64))
    }

    fn zig_i32(&mut self) -> Result<i32> {
        i32::try_from(self.zig()?).map_err(|_| WireError::Invalid("number"))
    }

    /// A count of items each at least `min` bytes long, and room for them,
    /// charged to the budget.
    fn vec<T>(&mut self, min: usize) -> Result<(usize, Vec<T>)> {
        debug_assert!(
            size_of::<T>() <= BUDGET_PER_BYTE * min,
            "{} is too big for its {min}-byte encoding",
            std::any::type_name::<T>()
        );
        let n = self.count(min)?;
        let bytes = n.saturating_mul(size_of::<T>());
        if bytes > self.budget {
            return Err(WireError::Invalid(
                "frame contents (more than its size allows)",
            ));
        }
        self.budget -= bytes;
        // What a 32-bit address space can't hold fails here, not in an
        // abort.
        let mut v = Vec::new();
        v.try_reserve_exact(n)
            .map_err(|_| WireError::Invalid("frame contents (out of memory)"))?;
        Ok((n, v))
    }

    fn count(&mut self, min: usize) -> Result<usize> {
        let n = self.var()?;
        if n > (self.remaining() / min.max(1)) as u64 {
            return Err(WireError::Truncated);
        }
        Ok(n as usize)
    }

    fn f32(&mut self) -> Result<f32> {
        Ok(f32::from_le_bytes(self.array()?))
    }

    fn f64(&mut self) -> Result<f64> {
        Ok(f64::from_le_bytes(self.array()?))
    }

    fn i16(&mut self) -> Result<i16> {
        Ok(i16::from_le_bytes(self.array()?))
    }

    fn bytes(&mut self) -> Result<&'a [u8]> {
        let n = self.count(1)?;
        self.take(n)
    }

    fn string(&mut self) -> Result<String> {
        let b = self.bytes()?;
        std::str::from_utf8(b)
            .map(str::to_owned)
            .map_err(|_| WireError::Invalid("UTF-8 string"))
    }

    fn vec3(&mut self) -> Result<Vec3> {
        Ok(Vec3::new(self.f32()?, self.f32()?, self.f32()?))
    }

    fn rbx_vec3(&mut self) -> Result<rbx_types::Vector3> {
        let v = self.vec3()?;
        Ok(rbx_types::Vector3::new(v.x, v.y, v.z))
    }

    fn rbx_vec2(&mut self) -> Result<rbx_types::Vector2> {
        Ok(rbx_types::Vector2::new(self.f32()?, self.f32()?))
    }

    fn ivec3(&mut self) -> Result<IVec3> {
        Ok(IVec3::new(
            self.zig_i32()?,
            self.zig_i32()?,
            self.zig_i32()?,
        ))
    }

    fn instance_ref(&mut self) -> Result<InstanceRef> {
        let index = self.var_u32()?;
        let version = self.var_u32()?;
        Ok(InstanceRef(u64::from(version) << 32 | u64::from(index)))
    }

    fn id(&mut self) -> Result<InstanceId> {
        Ok(InstanceId::from_ref(self.instance_ref()?))
    }

    fn opt_ref(&mut self) -> Result<Option<InstanceRef>> {
        let index = self.var()?;
        if index == 0 {
            return Ok(None);
        }
        let index = u32::try_from(index - 1).map_err(|_| WireError::Invalid("instance"))?;
        let version = self.var_u32()?;
        Ok(Some(InstanceRef(
            u64::from(version) << 32 | u64::from(index),
        )))
    }

    fn opt_id(&mut self) -> Result<Option<InstanceId>> {
        Ok(self.opt_ref()?.map(InstanceId::from_ref))
    }

    fn cframe(&mut self) -> Result<CFrame> {
        let position = self.vec3()?;
        let rotation = match self.u8()? {
            0 => Mat3::from_cols(self.vec3()?, self.vec3()?, self.vec3()?),
            id @ 1..=36 => {
                let (x, y) = ((id - 1) / 6, (id - 1) % 6);
                if x / 2 == y / 2 {
                    return Err(WireError::Invalid("rotation"));
                }
                axis_rotation(x, y)
            }
            _ => return Err(WireError::Invalid("rotation")),
        };
        Ok(CFrame { position, rotation })
    }

    fn udim(&mut self) -> Result<UDim> {
        Ok(UDim::new(self.f32()?, self.zig_i32()?))
    }

    fn enter_net(&mut self) -> Result<()> {
        self.net_depth += 1;
        if self.net_depth > MAX_NET_DEPTH {
            return Err(WireError::TooDeep);
        }
        Ok(())
    }

    fn value(&mut self) -> Result<Value> {
        Ok(match self.u8()? {
            tag::AXES => Value::Axes(
                rook_types::Axes::from_bits(self.u8()?).ok_or(WireError::Invalid("Axes"))?,
            ),
            tag::BINARY_STRING => Value::BinaryString(self.bytes()?.into()),
            tag::BOOL => Value::Bool(self.bool()?),
            tag::BRICK_COLOR => {
                let n = u16::try_from(self.var()?).map_err(|_| WireError::Invalid("BrickColor"))?;
                Value::BrickColor(
                    rook_types::BrickColor::from_number(n)
                        .ok_or(WireError::Invalid("BrickColor"))?,
                )
            }
            tag::CFRAME => Value::CFrame(self.cframe()?),
            tag::COLOR3 => Value::Color3(Color3::new(self.f32()?, self.f32()?, self.f32()?)),
            tag::COLOR3_UINT8 => {
                let [r, g, b] = self.array()?;
                Value::Color3uint8(rook_types::Color3uint8::new(r, g, b))
            }
            tag::COLOR_SEQUENCE => {
                let (n, mut keypoints) = self.vec::<rook_types::ColorSequenceKeypoint>(16)?;
                for _ in 0..n {
                    let time = self.f32()?;
                    let c = self.vec3()?;
                    keypoints.push(rook_types::ColorSequenceKeypoint::new(
                        time,
                        rbx_types::Color3::new(c.x, c.y, c.z),
                    ));
                }
                Value::ColorSequence(rook_types::ColorSequence { keypoints })
            }
            tag::CONTENT => Value::Content(match self.u8()? {
                0 => rook_types::Content::none(),
                1 => rook_types::Content::from_uri(self.string()?),
                2 => {
                    let bits = u128::from_le_bytes(self.array()?);
                    rook_types::Content::from_referent(if bits == 0 {
                        rbx_types::Ref::none()
                    } else {
                        rbx_types::Ref::some(bits)
                    })
                }
                _ => return Err(WireError::Invalid("Content")),
            }),
            tag::CONTENT_ID => Value::ContentId(self.string()?.into()),
            tag::ENUM => Value::Enum(self.var_u32()?),
            tag::ENUM_ITEM => Value::EnumItem {
                enum_type: self.string()?,
                value: self.var_u32()?,
            },
            tag::FACES => Value::Faces(
                rook_types::Faces::from_bits(self.u8()?).ok_or(WireError::Invalid("Faces"))?,
            ),
            tag::FLOAT32 => Value::Float32(self.f32()?),
            tag::FLOAT64 => Value::Float64(self.f64()?),
            tag::FONT => {
                let family = self.string()?;
                let weight = u16::try_from(self.var()?)
                    .ok()
                    .and_then(rook_types::FontWeight::from_u16)
                    .ok_or(WireError::Invalid("font weight"))?;
                let style = rook_types::FontStyle::from_u8(self.u8()?)
                    .ok_or(WireError::Invalid("font style"))?;
                let cached_face_id = match self.u8()? {
                    0 => None,
                    1 => Some(self.string()?),
                    _ => return Err(WireError::Invalid("font")),
                };
                Value::Font(rook_types::Font {
                    family,
                    weight,
                    style,
                    cached_face_id,
                })
            }
            tag::INT32 => Value::Int32(self.zig_i32()?),
            tag::INT64 => Value::Int64(self.zig()?),
            tag::MATERIAL_COLORS => {
                let b = self.take(69)?;
                Value::MaterialColors(
                    rook_types::MaterialColors::decode(b)
                        .map_err(|_| WireError::Invalid("MaterialColors"))?,
                )
            }
            tag::NET_ASSET_REF => {
                Value::NetAssetRef(rook_types::NetAssetRef::new(self.bytes()?.to_vec()))
            }
            tag::NUMBER_RANGE => {
                Value::NumberRange(rook_types::NumberRange::new(self.f32()?, self.f32()?))
            }
            tag::NUMBER_SEQUENCE => {
                let (n, mut keypoints) = self.vec::<rook_types::NumberSequenceKeypoint>(12)?;
                for _ in 0..n {
                    let v = self.vec3()?;
                    keypoints.push(rook_types::NumberSequenceKeypoint::new(v.x, v.y, v.z));
                }
                Value::NumberSequence(rook_types::NumberSequence { keypoints })
            }
            tag::OPTIONAL_CFRAME => Value::OptionalCFrame(match self.u8()? {
                0 => None,
                1 => Some(self.cframe()?),
                _ => return Err(WireError::Invalid("OptionalCFrame")),
            }),
            tag::PHYSICAL_PROPERTIES => Value::PhysicalProperties(match self.u8()? {
                0 => rook_types::PhysicalProperties::Default,
                1 => rook_types::PhysicalProperties::Custom(
                    rook_types::CustomPhysicalProperties::new(
                        self.f32()?,
                        self.f32()?,
                        self.f32()?,
                        self.f32()?,
                        self.f32()?,
                        self.f32()?,
                    ),
                ),
                _ => return Err(WireError::Invalid("PhysicalProperties")),
            }),
            tag::RAY => Value::Ray(rook_types::Ray::new(self.rbx_vec3()?, self.rbx_vec3()?)),
            tag::RECT => Value::Rect(rook_types::Rect::new(self.rbx_vec2()?, self.rbx_vec2()?)),
            tag::REF => Value::Ref(self.opt_ref()?),
            tag::REGION3 => {
                Value::Region3(rook_types::Region3::new(self.rbx_vec3()?, self.rbx_vec3()?))
            }
            tag::REGION3_INT16 => {
                let mut v = || -> Result<rook_types::Vector3int16> {
                    Ok(rook_types::Vector3int16::new(
                        self.i16()?,
                        self.i16()?,
                        self.i16()?,
                    ))
                };
                let min = v()?;
                let max = v()?;
                Value::Region3int16(rook_types::Region3int16::new(min, max))
            }
            tag::SECURITY_CAPABILITIES => Value::SecurityCapabilities(
                rook_types::SecurityCapabilities::from_bits(self.var()?),
            ),
            tag::SHARED_STRING => {
                Value::SharedString(rook_types::SharedString::new(self.bytes()?.to_vec()))
            }
            tag::STRING => Value::String(self.string()?),
            tag::TAGS => {
                let (n, mut tags) = self.vec::<String>(1)?;
                for _ in 0..n {
                    tags.push(self.string()?);
                }
                Value::Tags(tags.into())
            }
            tag::UDIM => Value::UDim(self.udim()?),
            tag::UDIM2 => Value::UDim2(UDim2 {
                x: self.udim()?,
                y: self.udim()?,
            }),
            tag::UNIQUE_ID => {
                let index = self.var_u32()?;
                let time = self.var_u32()?;
                let random = i64::from_le_bytes(self.array()?);
                Value::UniqueId(rook_types::UniqueId::new(index, time, random))
            }
            tag::VECTOR2 => Value::Vector2(Vector2(glam::Vec2::new(self.f32()?, self.f32()?))),
            tag::VECTOR2_INT16 => {
                Value::Vector2int16(rook_types::Vector2int16::new(self.i16()?, self.i16()?))
            }
            tag::VECTOR3 => Value::Vector3(Vector3(self.vec3()?)),
            tag::VECTOR3_INT16 => Value::Vector3int16(rook_types::Vector3int16::new(
                self.i16()?,
                self.i16()?,
                self.i16()?,
            )),
            tag::ATTRIBUTES => {
                self.enter_net()?;
                let n = self.count(2)?;
                let mut a = rook_types::Attributes::default();
                for _ in 0..n {
                    let k = self.string()?;
                    let v = self.value()?;
                    a.insert(k, v.to_variant(|_| rbx_types::Ref::none()));
                }
                self.net_depth -= 1;
                Value::Attributes(a)
            }
            _ => return Err(WireError::Invalid("value kind")),
        })
    }

    fn attributes(&mut self) -> Result<Attributes> {
        let (n, mut entries) = self.vec::<(String, Value)>(2)?;
        for _ in 0..n {
            entries.push((self.string()?, self.value()?));
        }
        Ok(Attributes::from_vec(entries))
    }

    fn property(&mut self) -> Result<PropertyId> {
        let p = self.var()?;
        if p >= rook_reflection::database().property_count() as u64 {
            return Err(WireError::Invalid("property"));
        }
        Ok(PropertyId(p as u32))
    }

    /// An instance tree, without recursion (however deep the server's
    /// is): each node waiting for its children on a stack of its own.
    fn node(&mut self) -> Result<Node> {
        let mut stack: Vec<(Node, usize)> = Vec::new();
        let (mut node, mut left) = self.node_head()?;
        loop {
            if left > 0 {
                stack.push((node, left - 1));
                (node, left) = self.node_head()?;
                continue;
            }
            match stack.pop() {
                None => return Ok(node),
                Some((mut parent, rest)) => {
                    parent.children.push(node);
                    (node, left) = (parent, rest);
                }
            }
        }
    }

    /// A node but its children, and how many follow it.
    fn node_head(&mut self) -> Result<(Node, usize)> {
        let id = self.id()?;
        let class = match self.var()? {
            0 => NodeClass::Unknown(self.string()?),
            c => {
                let classes = rook_reflection::database().classes().len() as u64;
                if c > classes {
                    return Err(WireError::Invalid("class"));
                }
                NodeClass::Known(ClassId((c - 1) as u16))
            }
        };
        let name = self.string()?;
        let (n, mut properties) = self.vec::<(PropertyId, Value)>(2)?;
        for _ in 0..n {
            properties.push((self.property()?, self.value()?));
        }
        let attributes = self.attributes()?;
        let (n, mut tags) = self.vec::<String>(1)?;
        for _ in 0..n {
            tags.push(self.string()?);
        }
        // A node takes at least 8 bytes.
        let (n, children) = self.vec::<Node>(8)?;
        Ok((
            Node {
                id,
                class,
                name,
                properties,
                attributes,
                tags,
                children,
            },
            n,
        ))
    }

    fn voxel(&mut self) -> Result<Voxel> {
        let [m, occupancy, water] = self.array()?;
        Ok(Voxel {
            material: TerrainMaterial::from_index(m).ok_or(WireError::Invalid("material"))?,
            occupancy,
            water,
        })
    }

    fn grid(&mut self) -> Result<Grid> {
        let n = self.count(5)?;
        let mut grid = Grid::new();
        let mut dense = Vec::new();
        for _ in 0..n {
            let at = self.ivec3()?;
            match self.u8()? {
                0 => {
                    grid.put_stored_chunk(at, StoredChunk::Uniform(self.voxel()?));
                }
                1 => {
                    dense.clear();
                    while dense.len() < CHUNK_LEN {
                        let run = self.var()?;
                        let voxel = self.voxel()?;
                        if run == 0 || run > (CHUNK_LEN - dense.len()) as u64 {
                            return Err(WireError::Invalid("terrain run"));
                        }
                        dense.resize(dense.len() + run as usize, voxel);
                    }
                    grid.put_stored_chunk(at, StoredChunk::Dense(&dense));
                }
                _ => return Err(WireError::Invalid("terrain chunk")),
            }
        }
        Ok(grid)
    }

    fn update(&mut self) -> Result<Update> {
        Ok(match self.u8()? {
            update::PLACE => Update::Place {
                parent: self.id()?,
                tree: self.node()?,
            },
            update::ADOPT => Update::Adopt {
                server: self.id()?,
                client: self.id()?,
            },
            update::HIDE => Update::Hide(self.id()?),
            update::DESTROYING => Update::Destroying(self.id()?),
            update::NAME => Update::Name {
                id: self.id()?,
                name: self.string()?,
            },
            update::PROPERTY => Update::Property {
                id: self.id()?,
                property: self.property()?,
                value: self.value()?,
            },
            update::ATTRIBUTE => Update::Attribute {
                id: self.id()?,
                name: self.string()?,
                value: match self.u8()? {
                    0 => None,
                    1 => Some(self.value()?),
                    _ => return Err(WireError::Invalid("attribute")),
                },
            },
            update::VOXELS => Update::Voxels {
                id: self.id()?,
                bounds: Bounds {
                    min: self.ivec3()?,
                    max: self.ivec3()?,
                },
                voxels: self.grid()?,
            },
            update::TAG_ADDED => Update::TagAdded {
                id: self.id()?,
                tag: self.string()?,
            },
            update::TAG_REMOVED => Update::TagRemoved {
                id: self.id()?,
                tag: self.string()?,
            },
            _ => return Err(WireError::Invalid("update kind")),
        })
    }

    fn net(&mut self) -> Result<NetValue> {
        Ok(match self.u8()? {
            net::NIL => NetValue::Nil,
            net::FALSE => NetValue::Bool(false),
            net::TRUE => NetValue::Bool(true),
            net::NUMBER => NetValue::Number(self.f64()?),
            net::INTEGER => {
                let i = self.zig()?;
                if (i as f64).abs() >= MAX_SAFE_INTEGER {
                    return Err(WireError::Invalid("integer"));
                }
                NetValue::Number(i as f64)
            }
            net::STRING => NetValue::String(self.bytes()?.to_vec()),
            net::BUFFER => NetValue::Buffer(self.bytes()?.to_vec()),
            net::VECTOR3 => NetValue::Vector3(self.vec3()?.to_array()),
            net::INSTANCE => NetValue::Instance(self.id()?),
            net::ENUM_ITEM => {
                let e = self.var()?;
                let db = rook_reflection::database();
                if e >= db.enums().len() as u64 {
                    return Err(WireError::Invalid("enum"));
                }
                let (e, value) = (EnumId(e as u16), self.var_u32()?);
                if db.enum_info(e).item_name(value).is_none() {
                    return Err(WireError::Invalid("enum item"));
                }
                NetValue::EnumItem(e, value)
            }
            net::DATA => match self.value()? {
                Value::EnumItem { enum_type, value } => {
                    let known = (rook_reflection::database().enum_by_name(&enum_type))
                        .is_some_and(|e| e.item_name(value).is_some());
                    if !known {
                        return Err(WireError::Invalid("enum item"));
                    }
                    NetValue::Data(Value::EnumItem { enum_type, value })
                }
                v => NetValue::Data(v),
            },
            net::TABLE => {
                self.enter_net()?;
                let (n, mut entries) = self.vec::<(NetValue, NetValue)>(2)?;
                for _ in 0..n {
                    entries.push((self.net()?, self.net()?));
                }
                self.net_depth -= 1;
                NetValue::Table(entries)
            }
            _ => return Err(WireError::Invalid("remote value kind")),
        })
    }

    fn remote(&mut self) -> Result<RemoteMessage> {
        let remote = self.opt_id()?;
        let kind = match self.u8()? {
            0 => RemoteKind::FireServer,
            1 => RemoteKind::FireClient { player: self.id()? },
            2 => RemoteKind::FireAllClients,
            3 => RemoteKind::InvokeServer { call: self.var()? },
            4 => RemoteKind::InvokeClient {
                player: self.id()?,
                call: self.var()?,
            },
            5 => RemoteKind::Reply {
                call: self.var()?,
                ok: self.bool()?,
            },
            _ => return Err(WireError::Invalid("remote kind")),
        };
        let (n, mut args) = self.vec::<NetValue>(1)?;
        for _ in 0..n {
            args.push(self.net()?);
        }
        Ok(RemoteMessage { remote, kind, args })
    }

    fn activation(&mut self) -> Result<ToolActivation> {
        Ok(ToolActivation {
            tool: self.id()?,
            activated: self.bool()?,
        })
    }

    fn client_message(&mut self) -> Result<ToClient> {
        Ok(match self.u8()? {
            0 => ToClient::Remote(self.remote()?),
            1 => {
                let time = self.f64()?;
                let (n, mut updates) = self.vec::<Update>(3)?;
                for _ in 0..n {
                    updates.push(self.update()?);
                }
                ToClient::Updates { time, updates }
            }
            2 => {
                let (n, mut calls) = self.vec::<(InstanceId, EffectCall)>(3)?;
                for _ in 0..n {
                    let id = self.id()?;
                    let call = match self.u8()? {
                        0 => EffectCall::Emit(self.var_u32()?),
                        1 => EffectCall::Clear,
                        2 => EffectCall::TextureOffset(self.f32()?),
                        3 => EffectCall::Line(self.vec3()?, self.vec3()?),
                        _ => return Err(WireError::Invalid("effect")),
                    };
                    calls.push((id, call));
                }
                ToClient::Effects(calls)
            }
            3 => ToClient::ActivateTool(self.activation()?),
            4 => {
                let (n, mut parts) = self.vec::<InstanceId>(2)?;
                for _ in 0..n {
                    parts.push(self.id()?);
                }
                ToClient::Owned(OwnedHere {
                    parts,
                    character: self.bool()?,
                })
            }
            _ => return Err(WireError::Invalid("message kind")),
        })
    }

    fn server_message(&mut self) -> Result<ToServer> {
        Ok(match self.u8()? {
            0 => ToServer::Remote(self.remote()?),
            1 => {
                let detector = self.id()?;
                let kind = ClickKind::ALL
                    .get(usize::from(self.u8()?))
                    .ok_or(WireError::Invalid("click"))?;
                ToServer::Click {
                    detector,
                    event: kind.event(),
                }
            }
            2 => ToServer::MoveTool {
                tool: self.id()?,
                parent: self.id()?,
                grip: self.opt_id()?,
            },
            3 => ToServer::ActivateTool(self.activation()?),
            4 => ToServer::Prompt(PromptAction {
                prompt: self.id()?,
                kind: match self.u8()? {
                    0 => PromptActionKind::HoldBegan,
                    1 => PromptActionKind::HoldEnded,
                    2 => PromptActionKind::Triggered,
                    3 => PromptActionKind::TriggerEnded,
                    _ => return Err(WireError::Invalid("prompt action")),
                },
            }),
            5 => ToServer::Pose {
                part: self.id()?,
                cframe: self.cframe()?,
                linear: self.vec3()?,
                angular: self.vec3()?,
            },
            _ => return Err(WireError::Invalid("message kind")),
        })
    }
}

#[cfg(test)]
mod tests;
