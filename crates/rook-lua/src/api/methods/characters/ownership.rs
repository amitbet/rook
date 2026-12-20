//! Network ownership: which machine simulates each unanchored assembly
//! (creator-docs "Network ownership"; docs/behavior/physics/ownership.md).
//! A player's client simulates its own character, what a server script
//! made it the owner of (`SetNetworkOwner`, kept by physics), and loose
//! assemblies the engine gave it because its character is near them
//! ([`assign_automatic`]); the server simulates the rest.

use mlua::Lua;
use rook_dom::InstanceId;
use rook_physics::Authority;
use rook_physics::assembly::Assembly;
use rustc_hash::{FxHashMap, FxHashSet};

use crate::api::methods::ret_instance;
use crate::ctx::args::Args;
use crate::ctx::{ApiResult, Outcome, ScriptError, with_world};
use crate::runtime::world::World;

/// What a client's server made it the owner of, by the client's own ids,
/// which its host keeps up to date.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnedHere {
    /// Parts of the assemblies a script set this client as the owner of.
    pub parts: Vec<InstanceId>,
    /// Whether this client simulates its character: false once a script
    /// gave it to the server or another player.
    pub character: bool,
}

impl Default for OwnedHere {
    fn default() -> Self {
        Self {
            parts: Vec::new(),
            character: true,
        }
    }
}

/// The characters of players whose clients simulate them.
fn client_characters(w: &World) -> Vec<(InstanceId, InstanceId)> {
    w.client_players
        .iter()
        .filter_map(|&p| Some((p, w.dom.ref_property(p, "Character")?)))
        .collect()
}

/// How near a player's character must come to a loose assembly, in studs,
/// for the engine to give it to that player. Roblox gives one to the
/// player whose simulation radius holds it (up to 1000 studs, shrinking
/// with load); Rook gives it to the nearest character within this much,
/// which covers what a character can reach and push in a moment, keeps a
/// client from simulating (and sending poses for) a whole map, and in
/// Studio's measurement gives a part 6 studs away to the player while one
/// 400 studs away stays the server's.
pub const AUTO_OWNERSHIP_RADIUS: f32 = 60.0;
/// How far its owner's character may go before the server takes an
/// assembly back: farther than [`AUTO_OWNERSHIP_RADIUS`], so one at the
/// edge doesn't change hands every frame.
pub const AUTO_RELEASE_RADIUS: f32 = 80.0;
/// How much nearer another character must be to take an assembly from its
/// owner.
pub const AUTO_SWITCH_MARGIN: f32 = 10.0;
/// How long an owner keeps an assembly before it may go to another player
/// or back to the server, in seconds (Studio handed a part over within
/// half a second).
pub const AUTO_MIN_HOLD: f64 = 0.5;

/// A loose assembly the engine gave a player.
#[derive(Debug, Clone, PartialEq)]
pub struct AutoOwner {
    pub player: InstanceId,
    /// When it became that player's, in the scheduler's time.
    pub since: f64,
    pub parts: Vec<InstanceId>,
}

/// Give each loose assembly to the player whose character is nearest,
/// within [`AUTO_OWNERSHIP_RADIUS`], and take it back for the server when
/// nobody is near: Roblox's automatic ownership, for assemblies no script
/// set an owner of. Not characters (their players own them), and not
/// another model with a Humanoid (an NPC: its Humanoid is driven where it's
/// simulated, so the server keeps it; Approximation, Roblox hands those
/// over too). A server runs it before each physics step.
pub fn assign_automatic(w: &mut World) {
    if w.is_client {
        return;
    }
    let now = w.scheduler.now();
    let manual: FxHashSet<InstanceId> = (w.physics.network_settings(&w.dom).into_iter())
        .map(|(p, _)| p)
        .collect();
    // Players near whose characters parts go: those whose clients simulate
    // their characters and may simulate more.
    let candidates: Vec<(InstanceId, glam::Vec3)> = client_characters(w)
        .into_iter()
        .filter(|(p, _)| !w.no_auto_ownership.contains(p))
        .filter_map(|(p, _)| {
            let root = crate::api::methods::characters::character_root(&w.dom, p)?;
            if manual.contains(&root) {
                return None;
            }
            Some((p, w.dom.cframe_property(root, "CFrame")?.position))
        })
        .collect();
    let old = std::mem::take(&mut w.auto_owners);
    w.auto_by_part.clear();
    if candidates.is_empty() {
        return;
    }
    let mut owners = FxHashMap::default();
    for parts in w.physics.loose_assemblies() {
        let root = parts[0];
        if parts.iter().any(|p| manual.contains(p)) || in_humanoid_model(w, root) {
            continue;
        }
        let positions: Vec<glam::Vec3> = (parts.iter())
            .filter_map(|&p| Some(w.dom.cframe_property(p, "CFrame")?.position))
            .collect();
        let distance = |at: glam::Vec3| {
            (positions.iter())
                .map(|p| p.distance(at))
                .fold(f32::INFINITY, f32::min)
        };
        let nearest = (candidates.iter())
            .map(|&(p, at)| (p, distance(at)))
            .min_by(|a, b| a.1.total_cmp(&b.1));
        let previous = old
            .get(&root)
            .and_then(|o| Some((o, candidates.iter().find(|(p, _)| *p == o.player)?.1)));
        let owner = match (previous, nearest) {
            (Some((o, at)), Some((p, d))) => {
                let held = now - o.since >= AUTO_MIN_HOLD;
                let theirs = distance(at);
                if !held || (theirs <= AUTO_RELEASE_RADIUS && d + AUTO_SWITCH_MARGIN >= theirs) {
                    Some((o.player, o.since))
                } else if d <= AUTO_OWNERSHIP_RADIUS && p != o.player {
                    Some((p, now))
                } else if theirs <= AUTO_RELEASE_RADIUS {
                    Some((o.player, o.since))
                } else {
                    None
                }
            }
            (None, Some((p, d))) if d <= AUTO_OWNERSHIP_RADIUS => Some((p, now)),
            _ => None,
        };
        if let Some((player, since)) = owner {
            for &p in &parts {
                w.auto_by_part.insert(p, player);
            }
            owners.insert(
                root,
                AutoOwner {
                    player,
                    since,
                    parts,
                },
            );
        }
    }
    w.auto_owners = owners;
}

/// Whether `part` is in a model with a Humanoid (a character or an NPC).
fn in_humanoid_model(w: &World, part: InstanceId) -> bool {
    let mut at = w.dom.parent(part);
    while let Some(m) = at {
        if w.dom.is_a(m, "Model") && w.dom.find_first_child_of_class(m, "Humanoid").is_some() {
            return true;
        }
        at = w.dom.parent(m);
    }
    false
}

/// The parts the engine gave players (no script's setting since), with
/// their owners.
fn auto_owned(w: &World, manual: &FxHashSet<InstanceId>) -> Vec<(InstanceId, InstanceId)> {
    (w.auto_by_part.iter())
        .filter(|(p, owner)| !manual.contains(*p) && w.client_players.contains(*owner))
        .map(|(&p, &o)| (p, o))
        .collect()
}

/// What this DataModel's physics simulates: a server everything but what
/// its clients own, a client only what it owns.
pub fn authority(w: &mut World) -> Authority {
    if w.is_client {
        let own = w
            .dom
            .local_player()
            .and_then(|p| w.dom.ref_property(p, "Character"))
            .filter(|_| w.owned_here.character);
        let mut owned: Vec<InstanceId> = own.into_iter().collect();
        owned.extend(&w.owned_here.parts);
        owned.sort_unstable();
        owned.dedup();
        return Authority::Only(owned);
    }
    let settings = w.physics.network_settings(&w.dom);
    let set: rustc_hash::FxHashSet<InstanceId> = settings.iter().map(|&(p, _)| p).collect();
    let mut owned: Vec<InstanceId> = client_characters(w)
        .into_iter()
        .filter(|&(p, _)| {
            crate::api::methods::characters::character_root(&w.dom, p)
                .is_none_or(|root| !set.contains(&root))
        })
        .map(|(_, c)| c)
        .collect();
    owned.extend(
        (settings.iter())
            .filter(|(_, owner)| owner.is_some_and(|p| w.client_players.contains(&p)))
            .map(|&(part, _)| part),
    );
    owned.extend(auto_owned(w, &set).into_iter().map(|(p, _)| p));
    owned.sort_unstable();
    owned.dedup();
    Authority::Except(owned)
}

/// What a client was made the owner of, by the server's ids, for its
/// host to send: the parts a script set `player` as the owner of, sorted,
/// and whether its character is still its own.
pub fn owned_by(w: &mut World, player: InstanceId) -> OwnedHere {
    let settings = w.physics.network_settings(&w.dom);
    let root = crate::api::methods::characters::character_root(&w.dom, player);
    let character = root.is_none_or(|root| {
        settings
            .iter()
            .find(|&&(p, _)| p == root)
            .is_none_or(|&(_, owner)| owner == Some(player))
    });
    let mut parts: Vec<InstanceId> = (settings.iter())
        .filter(|&&(_, owner)| owner == Some(player))
        .map(|&(p, _)| p)
        .collect();
    let manual: FxHashSet<InstanceId> = settings.iter().map(|&(p, _)| p).collect();
    parts.extend(
        (auto_owned(w, &manual).into_iter())
            .filter(|&(_, o)| o == player)
            .map(|(p, _)| p),
    );
    parts.sort_unstable();
    OwnedHere { parts, character }
}

/// The player whose client simulates `part`'s assembly, if any: none for
/// an anchored one, which the server keeps. A script's setting wins;
/// otherwise a character's assembly is its player's.
pub fn network_owner(w: &mut World, part: InstanceId) -> Option<InstanceId> {
    let asm = Assembly::of(&w.dom, part)?;
    if asm.anchored {
        return None;
    }
    if let Some(owner) = w.physics.network_setting(&w.dom, part) {
        return owner;
    }
    let characters = client_characters(w);
    let character = asm.members.iter().find_map(|m| {
        characters
            .iter()
            .find(|(_, c)| w.dom.is_ancestor_of(*c, m.part))
            .map(|(p, _)| *p)
    });
    // Else whoever the engine gave it to.
    character
        .or_else(|| (w.auto_by_part.get(&part).copied()).filter(|p| w.client_players.contains(p)))
}

/// The errors Roblox raises for the ownership API, in its order
/// (measured): only on the server, only in Workspace, never for an
/// anchored assembly.
fn check(w: &World, part: InstanceId) -> Result<(), String> {
    if w.is_client {
        return Err("Network Ownership API can only be called from the Server.".into());
    }
    let in_workspace = w
        .dom
        .find_service("Workspace")
        .is_some_and(|ws| w.dom.is_ancestor_of(ws, part));
    if !in_workspace {
        return Err(
            "Can only call Network Ownership API on a part that is descendent of Workspace".into(),
        );
    }
    if Assembly::of(&w.dom, part).is_some_and(|a| a.anchored) {
        return Err("Network Ownership API cannot be called on Anchored parts or parts welded to Anchored parts.".into());
    }
    Ok(())
}

fn checked(lua: &Lua, part: InstanceId) -> ApiResult<()> {
    with_world(lua, |w| check(w, part)).map_err(ScriptError)
}

/// `BasePart:GetNetworkOwner()`: the player whose client simulates the
/// part, or nil for the server (measured: a character's parts answer its
/// player).
pub(super) fn get_network_owner(lua: &Lua, this: InstanceId, _: &Args) -> ApiResult<Outcome> {
    checked(lua, this)?;
    let owner = with_world(lua, |w| network_owner(w, this));
    ret_instance(lua, owner)
}

/// `BasePart:GetNetworkOwnershipAuto()`: whether the engine picks the
/// owner, true until a script sets one (measured).
pub(super) fn get_network_ownership_auto(
    lua: &Lua,
    this: InstanceId,
    _: &Args,
) -> ApiResult<Outcome> {
    checked(lua, this)?;
    let auto = with_world(lua, |w| w.physics.network_setting(&w.dom, this).is_none());
    Outcome::ret(lua, auto)
}

/// `BasePart:SetNetworkOwner(player)`: that player's client simulates the
/// part's whole assembly. Nil, a missing argument or any other Instance
/// gives it to the server (measured).
pub(super) fn set_network_owner(lua: &Lua, this: InstanceId, a: &Args) -> ApiResult<Outcome> {
    let player = a.opt_instance(0)?;
    checked(lua, this)?;
    with_world(lua, |w| {
        let owner = player.filter(|&p| w.dom.is_a(p, "Player"));
        w.physics.set_network_owner(&w.dom, this, Some(owner));
    });
    Outcome::ret(lua, ())
}

/// `BasePart:SetNetworkOwnershipAuto()`: the engine picks the owner again.
pub(super) fn set_network_ownership_auto(
    lua: &Lua,
    this: InstanceId,
    _: &Args,
) -> ApiResult<Outcome> {
    checked(lua, this)?;
    with_world(lua, |w| w.physics.set_network_owner(&w.dom, this, None));
    Outcome::ret(lua, ())
}

/// `BasePart:CanSetNetworkOwnership()`: true, or false and the message
/// the other methods would raise (measured).
pub(super) fn can_set_network_ownership(
    lua: &Lua,
    this: InstanceId,
    _: &Args,
) -> ApiResult<Outcome> {
    match with_world(lua, |w| check(w, this)) {
        Ok(()) => Outcome::ret(lua, true),
        Err(message) => Outcome::ret(lua, (false, message)),
    }
}
