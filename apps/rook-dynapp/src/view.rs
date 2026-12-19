//! What a browser viewer is told: the parts it draws and what changes them.
//!
//! The viewer mirrors part of the server's DataModel: Workspace and Players,
//! and in them only what it draws or needs to find (parts, models, meshes,
//! humanoids, players). Instances get small numeric handles instead of
//! Rook's ids, which don't fit a JSON number. Structure, names and most
//! properties go as JSON messages; CFrames, which change every frame for
//! everything that moves, go as one binary frame per tick (or a compact
//! JSON array for viewers that asked for text only).
//!
//! JSON messages (`t` is the type):
//! - `{"t":"add","parent":h,"node":N}`: put node `N` (and its subtree) under
//!   `parent` (0 = the top). A node already known moves and is refreshed.
//!   `N` is `{"h","c":class,"n":name,"p":{prop:value},"ch":[N...]}`.
//! - `{"t":"rm","h"}`: the instance left the world.
//! - `{"t":"name","h","n"}`, `{"t":"p","h","k":prop,"v":value}`.
//! - `{"t":"cf","d":[h, 12 numbers, h, ...]}`: CFrames, as in the binary
//!   frame.
//!
//! The welcome (`{"t":"welcome","you","name","step","input":true}`) and,
//! for viewers that send input, the per-tick `{"t":"ack","seq"}` come from
//! the game (`game.rs`).
//!
//! Binary CFrame frame, little-endian: `u8 1`, three zero bytes, `u32 count`,
//! then per entry `u32 handle` and 12 `f32`: position, then the rotation's
//! X, Y and Z axes (its columns).
//!
//! Values: numbers, booleans and strings as they are; Vector3 `[x,y,z]`;
//! colors `[r,g,b]` from 0 to 1; CFrame the 12 numbers above; enums their
//! number; references the target's handle (0 for none).

use rustc_hash::FxHashMap;
use serde_json::{Value as Json, json};

use rook_dom::{Dom, InstanceId};
use rook_net::Update;
use rook_types::{CFrame, Value};

/// Classes the viewer mirrors; everything else (and what's under it) stays
/// on the server.
const MIRRORED: &[&str] = &[
    "BasePart",
    "Model",
    "Folder",
    "Humanoid",
    "DataModelMesh",
    "Accessory",
    "Tool",
    "Player",
    "Decal",
];

/// Properties the viewer uses, by class. A property a class doesn't have
/// is skipped.
const PROPERTIES: &[(&str, &[&str])] = &[
    (
        "BasePart",
        &[
            "CFrame",
            "Size",
            "Color",
            "Transparency",
            "Material",
            "CanCollide",
            "Anchored",
            "Shape",
        ],
    ),
    ("DataModelMesh", &["MeshType", "Scale", "Offset"]),
    ("Humanoid", &["Health", "MaxHealth", "DisplayName"]),
    ("Player", &["Character", "DisplayName", "UserId"]),
    ("Decal", &["Face", "Color3", "Transparency"]),
];

/// One viewer's share of a tick.
#[derive(Debug, Default)]
pub struct Batch {
    pub messages: Vec<Json>,
    pub cframes: Vec<(u32, CFrame)>,
}

impl Batch {
    pub fn is_empty(&self) -> bool {
        self.messages.is_empty() && self.cframes.is_empty()
    }

    /// The binary CFrame frame, if any moved.
    pub fn cframe_frame(&self) -> Option<Vec<u8>> {
        if self.cframes.is_empty() {
            return None;
        }
        let mut out = Vec::with_capacity(8 + self.cframes.len() * 52);
        out.extend_from_slice(&[1, 0, 0, 0]);
        out.extend_from_slice(&(self.cframes.len() as u32).to_le_bytes());
        for (h, cf) in &self.cframes {
            out.extend_from_slice(&h.to_le_bytes());
            for f in cframe_numbers(cf) {
                out.extend_from_slice(&f.to_le_bytes());
            }
        }
        Some(out)
    }

    /// The same CFrames as a JSON message, for text-only viewers.
    pub fn cframe_json(&self) -> Option<Json> {
        if self.cframes.is_empty() {
            return None;
        }
        let mut d = Vec::with_capacity(self.cframes.len() * 13);
        for (h, cf) in &self.cframes {
            d.push(json!(h));
            d.extend(cframe_numbers(cf).map(|f| json!(round(f))));
        }
        Some(json!({"t":"cf","d":d}))
    }
}

fn cframe_numbers(cf: &CFrame) -> [f32; 12] {
    let p = cf.position;
    let (x, y, z) = (cf.rotation.x_axis, cf.rotation.y_axis, cf.rotation.z_axis);
    [p.x, p.y, p.z, x.x, x.y, x.z, y.x, y.y, y.z, z.x, z.y, z.z]
}

/// Five significant decimals is plenty on screen and keeps text small.
fn round(f: f32) -> f64 {
    (f64::from(f) * 1e5).round() / 1e5
}

/// Handles for the server's instances, shared by every viewer.
#[derive(Debug, Default)]
pub struct View {
    handles: FxHashMap<InstanceId, u32>,
    next: u32,
}

impl View {
    pub fn handle(&mut self, id: InstanceId) -> u32 {
        *self.handles.entry(id).or_insert_with(|| {
            self.next += 1;
            self.next
        })
    }

    pub fn known(&self, id: InstanceId) -> Option<u32> {
        self.handles.get(&id).copied()
    }

    /// Everything a new viewer starts with: Workspace and Players.
    pub fn snapshot(&mut self, dom: &Dom) -> Vec<Json> {
        ["Workspace", "Players"]
            .into_iter()
            .filter_map(|s| dom.find_service(s))
            .filter_map(|id| self.node(dom, id, true))
            .map(|node| json!({"t":"add","parent":0,"node":node}))
            .collect()
    }

    /// The node for `id` and its mirrored subtree, or `None` when it isn't
    /// mirrored. `top` mirrors the services themselves.
    fn node(&mut self, dom: &Dom, id: InstanceId, top: bool) -> Option<Json> {
        dom.get(id)?;
        if !top && !mirrored(dom, id) {
            return None;
        }
        let h = self.handle(id);
        let mut props = serde_json::Map::new();
        for (class, names) in PROPERTIES {
            if dom.is_a(id, class) {
                for name in *names {
                    #[expect(
                        clippy::disallowed_methods,
                        reason = "any type: the viewer gets each value as JSON"
                    )]
                    let value = dom.property_by_name(id, name);
                    if let Some(v) = value.and_then(|v| self.value(&v)) {
                        props.insert((*name).to_owned(), v);
                    }
                }
            }
        }
        let children: Vec<Json> = dom
            .children(id)
            .to_vec()
            .into_iter()
            .filter_map(|c| self.node(dom, c, false))
            .collect();
        Some(json!({
            "h": h,
            "c": dom.class_name(id),
            "n": dom.name(id),
            "p": props,
            "ch": children,
        }))
    }

    fn value(&mut self, v: &Value) -> Option<Json> {
        Some(match v {
            Value::Bool(b) => json!(b),
            Value::Float32(f) => json!(round(*f)),
            Value::Float64(f) => json!(f),
            Value::Int32(i) => json!(i),
            Value::Int64(i) => json!(i),
            Value::Enum(e) => json!(e),
            Value::EnumItem { value, .. } => json!(value),
            Value::String(s) => json!(s),
            Value::Vector3(v) => json!([round(v.0.x), round(v.0.y), round(v.0.z)]),
            Value::Color3(c) => json!([round(c.r), round(c.g), round(c.b)]),
            Value::Color3uint8(c) => json!([
                f64::from(c.r) / 255.0,
                f64::from(c.g) / 255.0,
                f64::from(c.b) / 255.0
            ]),
            Value::BrickColor(b) => {
                let c = b.to_color3uint8();
                json!([
                    f64::from(c.r) / 255.0,
                    f64::from(c.g) / 255.0,
                    f64::from(c.b) / 255.0
                ])
            }
            Value::CFrame(cf) => json!(cframe_numbers(cf).map(round)),
            Value::Ref(r) => json!(r.map_or(0, |r| self.handle(InstanceId::from_ref(r)))),
            _ => return None,
        })
    }

    /// Turn one viewer's replicated changes into its batch. `dom` is the
    /// server's, read after the frame: a tree that arrives is described as
    /// it is now. Returns the instances destroyed, whose handles
    /// [`View::forget`] drops once every viewer had its batch.
    pub fn encode(&mut self, dom: &Dom, updates: &[Update], batch: &mut Batch) -> Vec<InstanceId> {
        let mut destroyed = Vec::new();
        for update in updates {
            match update {
                Update::Place { parent, tree } => {
                    let parent_handle = if is_top(dom, *parent) || mirrored(dom, *parent) {
                        self.known(*parent)
                    } else {
                        None
                    };
                    let Some(parent_handle) = parent_handle else {
                        // Its parent isn't drawn: if it was, it left.
                        if let Some(h) = self.known(tree.id) {
                            batch.messages.push(json!({"t":"rm","h":h}));
                        }
                        continue;
                    };
                    if let Some(node) = self.node(dom, tree.id, false) {
                        batch
                            .messages
                            .push(json!({"t":"add","parent":parent_handle,"node":node}));
                    }
                }
                Update::Hide(id) => {
                    if let Some(h) = self.known(*id) {
                        batch.messages.push(json!({"t":"rm","h":h}));
                    }
                }
                Update::Destroying(id) => {
                    if let Some(h) = self.known(*id) {
                        batch.messages.push(json!({"t":"rm","h":h}));
                        destroyed.push(*id);
                    }
                }
                Update::Name { id, name } => {
                    if let Some(h) = self.known(*id) {
                        batch.messages.push(json!({"t":"name","h":h,"n":name}));
                    }
                }
                Update::Property {
                    id,
                    property,
                    value,
                } => {
                    let Some(h) = self.known(*id) else { continue };
                    let name = rook_reflection::database().property(*property).name;
                    if !wanted(dom, *id, name) {
                        continue;
                    }
                    if let Value::CFrame(cf) = value {
                        batch.cframes.retain(|(other, _)| *other != h);
                        batch.cframes.push((h, *cf));
                    } else if let Some(v) = self.value(value) {
                        batch.messages.push(json!({"t":"p","h":h,"k":name,"v":v}));
                    }
                }
                _ => {}
            }
        }
        destroyed
    }

    pub fn forget(&mut self, destroyed: &[InstanceId]) {
        for id in destroyed {
            self.handles.remove(id);
        }
    }
}

fn is_top(dom: &Dom, id: InstanceId) -> bool {
    dom.get(id).is_some() && matches!(dom.class_name(id), "Workspace" | "Players")
}

fn mirrored(dom: &Dom, id: InstanceId) -> bool {
    dom.get(id).is_some() && MIRRORED.iter().any(|c| dom.is_a(id, c))
}

fn wanted(dom: &Dom, id: InstanceId, property: &str) -> bool {
    dom.get(id).is_some()
        && PROPERTIES
            .iter()
            .any(|(class, names)| names.contains(&property) && dom.is_a(id, class))
}
