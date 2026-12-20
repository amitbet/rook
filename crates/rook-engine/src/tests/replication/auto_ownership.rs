//! Automatic network ownership: a loose assembly goes to the player whose
//! character comes near it, who simulates it (and so pushes it), and back
//! to the server when nobody is near (docs/behavior/physics/ownership.md).

use crate::tests::*;

/// A floor and a loose block 12 studs in front (-Z) of where players
/// spawn.
const SETUP: &str = r#"
    local floor = Instance.new("Part")
    floor.Name = "Floor"
    floor.Anchored = true
    floor.Size = Vector3.new(400, 1, 400)
    floor.Position = Vector3.new(0, -0.5, 0)
    floor.Parent = workspace
    local block = Instance.new("Part")
    block.Name = "Block"
    block.Size = Vector3.new(4, 4, 4)
    block.Position = Vector3.new(0, 2, -12)
    block.Parent = workspace
"#;

fn block(dm: &DataModel) -> InstanceId {
    let w = dm.runtime.world();
    let ws = w.dom.find_service("Workspace").unwrap();
    w.dom.find_first_child(ws, "Block", false).unwrap()
}

/// The block's owner as the server's scripts see it.
fn owner(s: &Session) -> String {
    s.server()
        .run_extra_script("print('owner', tostring(workspace.Block:GetNetworkOwner()))")
        .unwrap();
    let lines = lines(s.server());
    let line = lines.iter().rev().find(|l| l.starts_with("owner")).unwrap();
    line["owner ".len()..].to_owned()
}

/// Walk client `index`'s character along `direction` (its Humanoid's
/// Move, as the control scripts do).
fn walk(s: &Session, index: usize, direction: [f32; 3]) {
    let [x, y, z] = direction;
    s.client(index)
        .unwrap()
        .run_extra_script(&format!(
            "game.Players.LocalPlayer.Character.Humanoid:Move(Vector3.new({x}, {y}, {z}))"
        ))
        .unwrap();
}

/// Where the character of client `index`'s player stands, on the server.
fn character_at(s: &Session, index: usize) -> glam::Vec3 {
    let w = s.server().runtime().world();
    let players = w.dom.find_service("Players").unwrap();
    let player = w.dom.children(players)[index];
    let root = rook_lua::character_root(&w.dom, player).unwrap();
    w.dom.cframe_property(root, "CFrame").unwrap().position
}

#[test]
fn a_character_pushes_a_loose_block_and_gives_it_back() {
    let mut s = session_with(SETUP, &["A"], 1.0, &Options::default());
    assert_eq!(owner(&s), "A", "the block is near A's character");
    let start = position(s.server(), block(s.server()));
    walk(&s, 0, [0.0, 0.0, -1.0]);
    s.run_for(3.0);
    let pushed = position(s.server(), block(s.server()));
    assert!(
        start.z - pushed.z > 5.0,
        "pushed from {start} to {pushed}, character at {}",
        character_at(&s, 0)
    );
    let client = s.client(0).unwrap();
    let seen = position(client, block(client));
    assert!(seen.distance(pushed) < 1.0, "server {pushed}, owner {seen}");

    // Walking away, the server takes it back where it was left.
    walk(&s, 0, [0.0, 0.0, 1.0]);
    s.run_for(7.0);
    walk(&s, 0, [0.0, 0.0, 0.0]);
    s.run_for(0.5);
    assert!(
        character_at(&s, 0).distance(pushed) > rook_lua::AUTO_RELEASE_RADIUS,
        "walked away"
    );
    assert_eq!(owner(&s), "nil");
    let left = position(s.server(), block(s.server()));
    s.run_for(1.0);
    let still = position(s.server(), block(s.server()));
    // (It slid on a little as the character turned back.)
    assert!(left.distance(pushed) < 3.0, "{pushed} then {left}");
    assert!(still.distance(left) < 0.05, "it rests: {left} then {still}");
}

#[test]
fn two_players_near_one_block_dont_trade_it_back_and_forth() {
    let mut s = session_with(SETUP, &["A", "B"], 1.0, &Options::default());
    let mut owners = vec![owner(&s)];
    for _ in 0..120 {
        s.step();
        let now = owner(&s);
        if owners.last() != Some(&now) {
            owners.push(now);
        }
    }
    assert_eq!(owners.len(), 1, "one owner throughout: {owners:?}");
    assert!(["A", "B"].contains(&owners[0].as_str()), "{owners:?}");
}

#[test]
fn a_script_setting_the_owner_turns_automatic_ownership_off() {
    let mut s = session_with(SETUP, &["A"], 1.0, &Options::default());
    s.server()
        .run_extra_script(
            "workspace.Block:SetNetworkOwner(nil) \
             print('auto', workspace.Block:GetNetworkOwnershipAuto())",
        )
        .unwrap();
    assert!(lines(s.server()).iter().any(|l| l == "auto false"));
    walk(&s, 0, [0.0, 0.0, -1.0]);
    s.run_for(1.0);
    assert_eq!(owner(&s), "nil", "the server keeps it");
    s.server()
        .run_extra_script("workspace.Block:SetNetworkOwnershipAuto()")
        .unwrap();
    s.run_for(0.2);
    assert_eq!(owner(&s), "A", "automatic again");
}

/// A falling block comes into reach and changes hands mid-fall: its new
/// owner picks it up at the speed the server had it falling, so it falls
/// on without a stall.
#[test]
fn a_block_changing_hands_keeps_its_speed() {
    let setup = format!(
        "{SETUP} workspace.Block.Anchored = true workspace.Block.Position = Vector3.new(0, 200, -6)"
    );
    // Once the character has landed, the block drops.
    let mut s = session_with(&setup, &["A"], 2.0, &Options::default());
    s.server()
        .run_extra_script("workspace.Block.Anchored = false")
        .unwrap();
    s.step();
    assert_eq!(owner(&s), "nil", "out of reach");
    let mut heights = Vec::new();
    let mut handed = None;
    for frame in 0..180usize {
        s.step();
        let y = position(s.server(), block(s.server())).y;
        heights.push(y);
        if handed.is_none() && owner(&s) == "A" {
            handed = Some(frame);
        }
        if y < 20.0 {
            break;
        }
    }
    let handed = handed.expect("it came into A's reach");
    let speeds: Vec<f32> = heights.windows(2).map(|w| (w[0] - w[1]) * 60.0).collect();
    for (i, pair) in speeds.windows(2).enumerate().skip(handed.saturating_sub(3)) {
        assert!(
            pair[1] > pair[0] - 2.0,
            "slowed from {} to {} studs/s at frame {i} (handed over at {handed}): {speeds:?}",
            pair[0],
            pair[1]
        );
    }
}
