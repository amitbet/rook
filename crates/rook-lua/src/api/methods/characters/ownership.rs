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
use rook_types::CFrame;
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

/// The most assemblies the engine gives one player at once: a client sends
/// a pose for each it moves, and a host may cap how many it takes (the
/// hosted server takes 256 besides the character), so this leaves room
/// for those a script sets. The nearest go first; the rest stay the
/// server's.
pub const AUTO_MAX_ASSEMBLIES: usize = 192;
/// How long the server keeps an assembly it took back from a client that
/// moved it implausibly ([`revoke_automatic`]), in seconds.
pub const AUTO_REVOKE_TIME: f64 = 3.0;

/// Buffers [`assign_automatic`] reuses from step to step.
#[derive(Debug, Default)]
pub struct AutoScratch {
    owners: FxHashMap<InstanceId, AutoOwner>,
    picks: Vec<Pick>,
    counts: Vec<(InstanceId, usize)>,
}

/// An assembly's next owner, before each player's budget.
#[derive(Debug)]
struct Pick {
    root: InstanceId,
    player: InstanceId,
    since: f64,
    /// Kept by its owner (these go first), and how far it is from them.
    kept: bool,
    distance: f32,
}

/// Give each loose assembly to the player whose character is nearest,
/// within [`AUTO_OWNERSHIP_RADIUS`], and take it back for the server when
/// nobody is near: Roblox's automatic ownership, for assemblies no script
/// set an owner of. Not characters (their players own them), and not
/// one with a part in another model with a Humanoid (an NPC, or anything
/// welded to a character: a Humanoid is driven where it's simulated, so
/// the server keeps it; Approximation, Roblox hands NPCs over too). At
/// most [`AUTO_MAX_ASSEMBLIES`] per player. A server runs it before each
/// physics step.
pub fn assign_automatic(w: &mut World) {
    if w.is_client {
        return;
    }
    let now = w.scheduler.now();
    w.auto_revoked.retain(|_, until| *until > now);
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
    let mut scratch = std::mem::take(&mut w.auto_scratch);
    let mut old = std::mem::replace(&mut w.auto_owners, std::mem::take(&mut scratch.owners));
    w.auto_by_part.clear();
    scratch.picks.clear();
    if !candidates.is_empty() {
        for asm in w.physics.loose_assemblies() {
            if let Some(pick) = pick(w, asm, &candidates, &manual, &old, now) {
                scratch.picks.push(pick);
            }
        }
    }
    // Each player's budget: what they keep first, then the nearest.
    scratch
        .picks
        .sort_unstable_by(|a, b| b.kept.cmp(&a.kept).then(a.distance.total_cmp(&b.distance)));
    scratch.counts.clear();
    for pick in scratch.picks.drain(..) {
        let count = match scratch.counts.iter_mut().find(|(p, _)| *p == pick.player) {
            Some((_, n)) => n,
            None => {
                scratch.counts.push((pick.player, 0));
                &mut scratch.counts.last_mut().expect("pushed").1
            }
        };
        if *count >= AUTO_MAX_ASSEMBLIES {
            continue;
        }
        *count += 1;
        let Some(asm) = w.physics.loose_assembly(pick.root) else {
            continue;
        };
        let mut parts = old.remove(&pick.root).map(|o| o.parts).unwrap_or_default();
        parts.clear();
        parts.extend(asm.members.iter().map(|m| m.part));
        for &p in &parts {
            w.auto_by_part.insert(p, pick.player);
        }
        w.auto_owners.insert(
            pick.root,
            AutoOwner {
                player: pick.player,
                since: pick.since,
                parts,
            },
        );
    }
    old.clear();
    scratch.owners = old;
    w.auto_scratch = scratch;
}

/// Who `asm` goes to next, if anyone: the nearest character within reach,
/// unless its owner keeps it (see the constants).
fn pick(
    w: &World,
    asm: &Assembly,
    candidates: &[(InstanceId, glam::Vec3)],
    manual: &FxHashSet<InstanceId>,
    old: &FxHashMap<InstanceId, AutoOwner>,
    now: f64,
) -> Option<Pick> {
    let root = asm.root();
    let root_cf = w.dom.cframe_property(root, "CFrame")?;
    // A sphere around the members' places: most assemblies are far from
    // every character, and that's all they cost.
    let reach = (asm.members.iter())
        .map(|m| m.offset.position.length())
        .fold(0.0, f32::max);
    let within = AUTO_RELEASE_RADIUS + reach;
    let near = |at: glam::Vec3| root_cf.position.distance_squared(at) <= within * within;
    if !candidates.iter().any(|&(_, at)| near(at)) || w.auto_revoked.contains_key(&root) {
        return None;
    }
    if (asm.members.iter()).any(|m| manual.contains(&m.part) || in_humanoid_model(w, m.part)) {
        return None;
    }
    let distance = |at: glam::Vec3| nearest_member(asm, root_cf, at);
    let (p, d) = (candidates.iter())
        .filter(|&&(_, at)| near(at))
        .map(|&(p, at)| (p, distance(at)))
        .min_by(|a, b| a.1.total_cmp(&b.1))?;
    let previous = old
        .get(&root)
        .and_then(|o| Some((o, candidates.iter().find(|(p, _)| *p == o.player)?.1)));
    let (player, since, kept, distance) = match previous {
        Some((o, at)) => {
            let held = now - o.since >= AUTO_MIN_HOLD;
            let theirs = distance(at);
            if !held || (theirs <= AUTO_RELEASE_RADIUS && d + AUTO_SWITCH_MARGIN >= theirs) {
                (o.player, o.since, true, theirs)
            } else if d <= AUTO_OWNERSHIP_RADIUS && p != o.player {
                (p, now, false, d)
            } else if theirs <= AUTO_RELEASE_RADIUS {
                (o.player, o.since, true, theirs)
            } else {
                return None;
            }
        }
        None if d <= AUTO_OWNERSHIP_RADIUS => (p, now, false, d),
        None => return None,
    };
    Some(Pick {
        root,
        player,
        since,
        kept,
        distance,
    })
}

/// How far `at` is from the nearest member of `asm`, its root at
/// `root_cf`: the distance automatic ownership goes by.
fn nearest_member(asm: &Assembly, root_cf: CFrame, at: glam::Vec3) -> f32 {
    (asm.members.iter())
        .map(|m| (root_cf * m.offset).position.distance_squared(at))
        .fold(f32::INFINITY, f32::min)
        .sqrt()
}

/// How far `at` is from the assembly whose root is `root`, were the root
/// at `root_cf`, as automatic ownership measures it (to the nearest
/// member); `None` when `root` roots no loose assembly.
pub fn assembly_distance(
    w: &World,
    root: InstanceId,
    root_cf: CFrame,
    at: glam::Vec3,
) -> Option<f32> {
    Some(nearest_member(w.physics.loose_assembly(root)?, root_cf, at))
}

/// Take `part`'s assembly back from the player the engine gave it to, for
/// [`AUTO_REVOKE_TIME`]: its client moved it in a way the host doesn't
/// believe. Returns whether it was automatically owned.
pub fn revoke_automatic(w: &mut World, part: InstanceId) -> bool {
    if w.auto_by_part.remove(&part).is_none() {
        return false;
    }
    let root = (w.auto_owners.iter())
        .find(|(_, o)| o.parts.contains(&part))
        .map(|(&r, _)| r);
    if let Some(root) = root
        && let Some(owner) = w.auto_owners.remove(&root)
    {
        for p in &owner.parts {
            w.auto_by_part.remove(p);
        }
        let until = w.scheduler.now() + AUTO_REVOKE_TIME;
        w.auto_revoked.insert(root, until);
    }
    true
}

/// The player the engine gave `part`'s assembly to, if it did (and no
/// script has set its owner since).
pub fn automatic_owner(w: &mut World, part: InstanceId) -> Option<InstanceId> {
    let owner = *w.auto_by_part.get(&part)?;
    (w.client_players.contains(&owner) && w.physics.network_setting(&w.dom, part).is_none())
        .then_some(owner)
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
