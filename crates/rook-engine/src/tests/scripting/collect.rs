//! Destroyed instances leave the arena once nothing holds them, with every
//! reader done with them first: debug builds fail any read of a freed one.

use crate::tests::*;

/// Parts a script destroyed are freed within a few frames, and every
/// system that saw them (physics, rendering, GUI, sounds) runs on without
/// reading them again; one a script still holds stays readable until let go.
#[test]
fn destroyed_parts_are_freed_once_nothing_holds_them() {
    let mut s = Server::new(&Options::default()).unwrap();
    add_script(
        &s,
        "ServerScriptService",
        "Script",
        r#"
        task.wait(0.2)
        for i = 1, 20 do
            local p = Instance.new("Part")
            p.Parent = workspace
            p:Destroy()
        end
        local held = Instance.new("Part")
        held.Name = "Held"
        held.Parent = workspace
        task.wait(0.3)
        held:Destroy()
        _G.held = held
        "#,
    );
    s.start();
    s.run_for(0.1);
    let before = s.runtime.world().dom.len();
    s.run_for(0.15);
    let held = {
        let w = s.runtime.world();
        let ws = w.dom.find_service("Workspace").unwrap();
        w.dom.find_first_child(ws, "Held", false).unwrap()
    };
    s.run_for(0.35);
    let collect = |s: &mut Server| {
        s.runtime.lua().gc_collect().unwrap();
        s.run_for(0.1);
    };
    collect(&mut s);
    assert_eq!(s.runtime.world().dom.len(), before + 1);
    assert!(s.runtime.world().dom.is_destroyed(held));

    s.runtime
        .run_source("Release", "_G.held = nil", None)
        .unwrap();
    collect(&mut s);
    assert_eq!(s.runtime.world().dom.len(), before);
}

/// What `GetChildren` keeps for a parent never holds a child it lost: a
/// part destroyed after its folder (still held) was listed, and never
/// listed again, is freed like any other.
#[test]
fn kept_children_do_not_hold_what_left() {
    let mut s = Server::new(&Options::default()).unwrap();
    add_script(
        &s,
        "ServerScriptService",
        "Script",
        r#"
        local folder = Instance.new("Folder")
        folder.Parent = workspace
        _G.folder = folder
        task.wait(0.2)
        Instance.new("Part").Parent = folder
        local children = folder:GetChildren()
        print(#children)
        children[1]:Destroy()
        children = nil
        "#,
    );
    s.start();
    s.run_for(0.1);
    let before = s.runtime.world().dom.len();
    s.run_for(0.3);
    for _ in 0..2 {
        s.runtime.lua().gc_collect().unwrap();
        s.run_for(0.1);
    }
    assert_eq!(lines(&s), ["1"]);
    assert_eq!(s.runtime.world().dom.len(), before);
}

/// Instances made in the slots of freed ones are a script's to use. Where
/// an instance's Luau key holds only its slot (wasm32), the key used to
/// lose the version, so the new instance read as stale: every input after
/// a while in the browser ("KeyCode is not a valid member of <stale>").
/// The engine's tests use those keys (rook-lua `narrow-keys`).
#[test]
fn instances_in_reused_slots_read_as_themselves() {
    let mut s = Server::new(&Options::default()).unwrap();
    s.start();
    s.runtime
        .run_source(
            "Churn",
            r#"
            for i = 1, 50 do
                local p = Instance.new("Part")
                p.Parent = workspace
                p:Destroy()
            end
            "#,
            None,
        )
        .unwrap();
    let before = s.runtime.world().dom.len();
    for _ in 0..3 {
        s.runtime.lua().gc_collect().unwrap();
        s.run_for(0.1);
    }
    assert!(s.runtime.world().dom.len() < before, "the parts were freed");
    s.runtime
        .run_source(
            "Reuse",
            r#"
            local made = {}
            for i = 1, 50 do
                local p = Instance.new("Part")
                p.Name = "Again" .. i
                p.Parent = workspace
                made[i] = p
            end
            for i, p in made do
                assert(p.Name == "Again" .. i, p.Name)
                assert(p.Parent == workspace)
                assert(workspace:FindFirstChild("Again" .. i) == p)
            end
            print("reused slots read as themselves")
            "#,
            None,
        )
        .unwrap();
    s.run_for(0.1);
    assert_ran_cleanly(&s, "reused slots read as themselves");
}

/// A script's error or warning fails the test, and the last line it
/// printed must be `marker`: a script that stopped at a failed `assert`
/// never prints it.
fn assert_ran_cleanly(s: &Server, marker: &str) {
    let log = s.take_log();
    let failed: Vec<&str> = (log.iter())
        .filter(|e| matches!(e.kind, MessageType::Error | MessageType::Warning))
        .map(|e| e.message.as_str())
        .collect();
    assert!(failed.is_empty(), "the script failed: {failed:?}");
    assert_eq!(log.last().map(|e| e.message.as_str()), Some(marker));
}

/// Values a script keeps that name instances (RaycastParams' and
/// OverlapParams' filters, a RaycastResult) hold them as a handle does:
/// destroyed, with every other handle gone, they stay until the values
/// go, rather than being collected and the values naming whatever was
/// made in their slots next (wasm32's keys are slots alone).
#[test]
fn query_values_hold_their_instances() {
    let mut s = Server::new(&Options::default()).unwrap();
    s.start();
    let before = s.runtime.world().dom.len();
    s.runtime
        .run_source(
            "Make",
            r#"
            local filtered = Instance.new("Part")
            filtered.Name = "Filtered"
            filtered.Parent = workspace
            local hit = Instance.new("Part")
            hit.Name = "Hit"
            hit.Anchored = true
            hit.Size = Vector3.new(8, 2, 8)
            hit.Position = Vector3.new(0, 200, 0)
            hit.Parent = workspace
            "#,
            None,
        )
        .unwrap();
    s.run_for(0.1);
    s.runtime
        .run_source(
            "Keep",
            r#"
            local filtered = workspace.Filtered
            local hit = workspace.Hit
            local raycast = RaycastParams.new()
            raycast.FilterDescendantsInstances = { filtered }
            local overlap = OverlapParams.new()
            overlap:AddToFilter(filtered)
            local exclude = RaycastParams.new()
            exclude.ExcludeInstances = { filtered }
            local result = workspace:Raycast(Vector3.new(0, 210, 0), Vector3.new(0, -20, 0))
            assert(result and result.Instance == hit, "the ray hits")
            _G.kept = { raycast = raycast, overlap = overlap, exclude = exclude, result = result }
            filtered:Destroy()
            hit:Destroy()
            "#,
            None,
        )
        .unwrap();
    for _ in 0..3 {
        s.runtime.lua().gc_collect().unwrap();
        s.run_for(0.1);
    }
    s.runtime
        .run_source(
            "Reuse",
            r#"
            for i = 1, 50 do
                local p = Instance.new("Part")
                p.Name = "Replacement"
                p.Parent = workspace
            end
            local kept = _G.kept
            local function check(what, instance, name)
                assert(instance.Name == name, what .. " names " .. instance.Name)
                assert(instance.Parent == nil, what .. " is in the world")
            end
            check("the raycast filter", kept.raycast.FilterDescendantsInstances[1], "Filtered")
            check("the overlap filter", kept.overlap.FilterDescendantsInstances[1], "Filtered")
            check("the exclude list", kept.exclude.ExcludeInstances[1], "Filtered")
            check("the result", kept.result.Instance, "Hit")
            print("query values hold their instances")
            "#,
            None,
        )
        .unwrap();
    s.run_for(0.1);
    assert_ran_cleanly(&s, "query values hold their instances");

    // Once the values go, so do the instances.
    s.runtime
        .run_source(
            "Release",
            r#"
            _G.kept = nil
            for _, p in workspace:GetChildren() do
                if p.Name == "Replacement" then p:Destroy() end
            end
            "#,
            None,
        )
        .unwrap();
    for _ in 0..3 {
        s.runtime.lua().gc_collect().unwrap();
        s.run_for(0.1);
    }
    assert_eq!(s.runtime.world().dom.len(), before);
}
