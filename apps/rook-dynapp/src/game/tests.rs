use super::*;

fn texts(out: &[Out], conn: &str) -> Vec<Json> {
    out.iter()
        .filter(|o| o.conn == conn)
        .filter_map(|o| match &o.frame {
            Frame::Text(t) => serde_json::from_str(t).ok(),
            Frame::Binary(_) => None,
        })
        .collect()
}

fn find<'a>(node: &'a Json, name: &str) -> Option<&'a Json> {
    if node["n"] == name {
        return Some(node);
    }
    node["ch"].as_array()?.iter().find_map(|c| find(c, name))
}

#[test]
fn sample_world_joins_moves_and_leaves() {
    let mut game = Game::new(None).expect("sample loads");
    assert!(
        game.logs
            .iter()
            .any(|l| l.text.contains("sample world ready")),
        "{:?}",
        game.logs
    );
    game.open("a");
    let out = game.message("a", r#"{"t":"join","name":"Alice","binary":true}"#);
    let msgs = texts(&out, "a");
    assert_eq!(msgs[0]["t"], "welcome");
    let workspace = msgs
        .iter()
        .find(|m| m["node"]["c"] == "Workspace")
        .expect("workspace");
    let ground = find(&workspace["node"], "Ground").expect("ground part");
    assert_eq!(ground["p"]["Size"], json!([256.0, 4.0, 256.0]));
    assert!(find(&workspace["node"], "Spinner").is_some());

    // A second passes: the spinner and falling balls move, the character spawns.
    let mut moved = 0;
    let mut character = false;
    for _ in 0..60 {
        let out = game.tick(1.0 / 60.0);
        moved += out
            .iter()
            .filter(|o| matches!(o.frame, Frame::Binary(_)))
            .count();
        for m in texts(&out, "a") {
            if m["t"] == "add" && find(&m["node"], "HumanoidRootPart").is_some() {
                character = true;
            }
        }
    }
    assert!(moved > 30, "cframe frames: {moved}");
    assert!(character, "character never arrived");

    // A pose moves the character on the server.
    let out = game.message(
        "a",
        r#"{"t":"pose","cf":[10,5,10,1,0,0,0,1,0,0,0,1],"lv":[0,0,0],"av":[0,0,0]}"#,
    );
    assert!(out.is_empty());
    game.tick(1.0 / 60.0);
    let cf = {
        let w = game.host.server().runtime().world();
        let dom = &w.dom;
        let player = game.clients[0].player;
        let character = dom.ref_property(player, "Character").expect("character");
        let root = dom
            .find_first_child(character, "HumanoidRootPart", false)
            .expect("root");
        dom.cframe_property(root, "CFrame").expect("cframe")
    };
    assert!(
        (cf.position - Vec3::new(10.0, 5.0, 10.0)).length() < 2.0,
        "{:?}",
        cf.position
    );

    // A second viewer joins in text mode and hears CFrames as JSON.
    game.open("b");
    let out = game.message("b", r#"{"t":"join","name":"Bob"}"#);
    assert!(texts(&out, "a").iter().any(|m| m["t"] == "joined"));
    let out = game.tick(1.0 / 30.0);
    assert!(texts(&out, "b").iter().any(|m| m["t"] == "cf"));

    let out = game.message("b", r#"{"t":"chat","text":"hi"}"#);
    assert_eq!(texts(&out, "a")[0]["text"], "hi");

    let out = game.close("a");
    assert!(texts(&out, "b").iter().any(|m| m["t"] == "left"));
    let out = game.tick(1.0 / 30.0);
    assert!(texts(&out, "b").iter().any(|m| m["t"] == "rm"));
    assert_eq!(game.players(), vec!["Bob".to_owned()]);
    for _ in 0..120 {
        game.tick(1.0 / 60.0);
    }
    let errors: Vec<_> = game.logs.iter().filter(|l| l.level == "error").collect();
    assert!(errors.is_empty(), "{errors:?}");
}

#[test]
fn leaving_while_moving_logs_no_errors() {
    let mut game = Game::new(None).expect("sample loads");
    let run = |game: &mut Game, seconds: f64, pose: bool, t: &mut f64| {
        for _ in 0..(seconds * 30.0) as usize {
            *t += 1.0 / 30.0;
            if pose && game.index("a").is_some() {
                let msg = json!({"t":"pose","cf":[t.cos()*10.0,3,t.sin()*10.0,1,0,0,0,1,0,0,0,1]});
                game.message("a", &msg.to_string());
            }
            game.tick(1.0 / 30.0);
        }
    };
    let mut t = 0.0;
    for round in 0..3 {
        let (a, b) = (format!("a{round}"), format!("b{round}"));
        let _ = (&a, &b);
        game.open("a");
        game.message("a", r#"{"t":"join","name":"Ann","binary":true}"#);
        run(&mut game, 1.5, false, &mut t);
        game.open("b");
        game.message("b", r#"{"t":"join","name":"Ben","binary":true}"#);
        run(&mut game, 3.0, true, &mut t);
        game.close("a");
        run(&mut game, 0.8, false, &mut t);
        game.close("b");
        run(&mut game, 4.0, false, &mut t);
    }
    let errors: Vec<_> = game.logs.iter().filter(|l| l.level == "error").collect();
    assert!(errors.is_empty(), "{errors:?}");
}

/// Where every block of the sample's stack is.
fn blocks(game: &Game) -> Vec<Vec3> {
    let w = game.host.server().runtime().world();
    let dom = &w.dom;
    let stack = dom
        .find_first_child(
            dom.find_service("Workspace").expect("workspace"),
            "Stack",
            false,
        )
        .expect("stack");
    dom.children(stack)
        .iter()
        .map(|&b| dom.cframe_property(b, "CFrame").expect("cframe").position)
        .collect()
}

#[test]
fn a_viewer_walking_into_the_stack_knocks_it_over() {
    let mut game = Game::new(None).expect("sample loads");
    game.open("a");
    game.message("a", r#"{"t":"join","name":"Alice","binary":true}"#);
    for _ in 0..60 {
        game.tick(1.0 / 60.0);
    }
    let before = blocks(&game);
    // Walk along the stack's bottom row at 16 studs/s: poses at 30 Hz,
    // ticks at 30 Hz, as Rook Play and the agent send them. The character
    // faces +X (its look vector, -Z of its rotation, turned to +X).
    let mut x = 18.0_f32;
    while x < 34.0 {
        x += 16.0 / 30.0;
        let msg =
            json!({"t":"pose","cf":[x,3.0,-20.0, 0,0,1, 0,1,0, -1,0,0],"lv":[16,0,0],"av":[0,0,0]});
        game.message("a", &msg.to_string());
        game.tick(1.0 / 30.0);
    }
    for _ in 0..30 {
        game.tick(1.0 / 30.0);
    }
    let after = blocks(&game);
    let moved = before
        .iter()
        .zip(&after)
        .filter(|(b, a)| (**a - **b).length() > 1.0)
        .count();
    assert!(moved >= 6, "{moved} of {} blocks moved", before.len());
}

fn root_of(game: &Game) -> Vec3 {
    let w = game.host.server().runtime().world();
    let dom = &w.dom;
    let character = dom
        .ref_property(game.clients[0].player, "Character")
        .expect("character");
    let root = dom
        .find_first_child(character, "HumanoidRootPart", false)
        .expect("root");
    dom.cframe_property(root, "CFrame")
        .expect("cframe")
        .position
}

#[test]
fn an_input_viewer_walks_on_the_server_and_pushes_the_stack() {
    let mut game = Game::new(None).expect("sample loads");
    game.open("a");
    let out = game.message(
        "a",
        r#"{"t":"join","name":"Alice","binary":true,"input":true}"#,
    );
    assert_eq!(
        texts(&out, "a")[0]["input"],
        true,
        "the welcome offers input"
    );
    for _ in 0..30 {
        game.tick(1.0 / 30.0);
    }
    let start = root_of(&game);
    let before = blocks(&game);
    // Walk to the stack's -X side, then into it, sending input at 30 Hz.
    let mut seq = 0;
    let mut acked = 0;
    for tick in 0..240 {
        let at = root_of(&game);
        let goal = if tick < 120 {
            Vec3::new(20.0, at.y, -20.0)
        } else {
            Vec3::new(40.0, at.y, -20.0)
        };
        let d = (goal - at).normalize_or_zero();
        seq += 1;
        let msg = json!({"t":"input","seq":seq,"move":[d.x, d.z],"jump":false});
        game.message("a", &msg.to_string());
        for m in texts(&game.tick(1.0 / 30.0), "a") {
            if m["t"] == "ack" {
                acked = m["seq"].as_u64().unwrap();
            }
        }
    }
    assert_eq!(acked, seq, "every tick acknowledges the newest input");
    let at = root_of(&game);
    assert!((at - start).length() > 20.0, "walked from {start} to {at}");
    let after = blocks(&game);
    let moved: Vec<f32> = before
        .iter()
        .zip(&after)
        .map(|(b, a)| (*a - *b).length())
        .collect();
    let pushed = moved.iter().filter(|&&d| d > 1.0).count();
    assert!(pushed >= 3, "{pushed} blocks moved: {moved:?}");
}

// --- Full Rook clients (the binary session protocol) ----------------------

use rook_engine::session::host::ClientHost;

fn binaries(out: &[Out], conn: &str) -> Vec<Vec<u8>> {
    out.iter()
        .filter(|o| o.conn == conn)
        .filter_map(|o| match &o.frame {
            Frame::Binary(b) => Some(b.clone()),
            Frame::Text(_) => None,
        })
        .collect()
}

/// A full client joined to `game` as `conn`: a native `ClientHost` built
/// from the server's `Joined` frame, as the browser's is.
fn join_full(game: &mut Game, conn: &str, name: &str) -> ClientHost {
    game.open(conn);
    let join = json!({"t":"join","name":name,"client":"rook","wire":wire::VERSION,"db":db_hex()});
    let out = game.message(conn, &join.to_string());
    let welcome = &texts(&out, conn)[0];
    assert_eq!(welcome["t"], "welcome", "{welcome}");
    assert_eq!(welcome["wire"], wire::VERSION);
    let frames = binaries(&out, conn);
    assert_eq!(frames.len(), 1, "one Joined frame");
    let joined = wire::decode_joined(&frames[0]).expect("Joined decodes");
    ClientHost::new(&joined, &options(), &[]).expect("client starts")
}

/// Feed a tick's frames for `conn` to its client.
fn deliver(client: &mut ClientHost, out: &[Out], conn: &str) -> usize {
    let mut bytes = 0;
    for frame in binaries(out, conn) {
        bytes += frame.len();
        for msg in wire::decode_to_client(&frame).expect("ToClient decodes") {
            client.deliver(&msg);
        }
    }
    bytes
}

/// The client's own character root and its server copy's, if both exist.
fn roots(game: &Game, index: usize, client: &ClientHost) -> Option<(Vec3, Vec3)> {
    let root = |dom: &rook_dom::Dom, player| {
        let character = dom.ref_property(player, "Character")?;
        let root = dom.find_first_child(character, "HumanoidRootPart", false)?;
        Some(dom.cframe_property(root, "CFrame")?.position)
    };
    let server = {
        let w = game.host.server().runtime().world();
        root(&w.dom, game.clients[index].player)?
    };
    let w = client.client().runtime().world();
    Some((root(&w.dom, w.dom.local_player()?)?, server))
}

/// Walk the client's character: what its control scripts do from the keys.
fn steer(client: &ClientHost, direction: Vec3) {
    let mut w = client.client().runtime().world_mut();
    let Some(humanoid) = w
        .dom
        .local_player()
        .and_then(|p| w.dom.ref_property(p, "Character"))
        .and_then(|c| w.dom.find_first_child_of_class(c, "Humanoid"))
    else {
        return;
    };
    let _ = w.dom.set_property_by_name(
        humanoid,
        "MoveDirection",
        rook_types::Value::Vector3(rook_types::Vector3(direction)),
    );
}

/// One 30 Hz tick of server and client: the server's frames reach the
/// client, which steps twice at 60 Hz and sends what it has after each.
/// Returns the bytes each way.
fn play(game: &mut Game, conn: &str, client: &mut ClientHost, walk: Vec3) -> (usize, usize) {
    let out = game.tick(1.0 / 30.0);
    let down = deliver(client, &out, conn);
    let mut up = 0;
    for _ in 0..2 {
        steer(client, walk);
        client.step_by(1.0 / 60.0);
        let msgs = client.outgoing();
        if !msgs.is_empty() {
            let frame = wire::encode_to_server(&msgs);
            up += frame.len();
            assert!(game.binary(conn, &frame).is_empty(), "frame accepted");
        }
    }
    (down, up)
}

/// The sample's stack, in the client's DataModel.
fn client_blocks(client: &ClientHost) -> Vec<Vec3> {
    let w = client.client().runtime().world();
    let dom = &w.dom;
    let ws = dom.find_service("Workspace").expect("workspace");
    let stack = dom.find_first_child(ws, "Stack", false).expect("stack");
    dom.children(stack)
        .iter()
        .map(|&b| dom.cframe_property(b, "CFrame").expect("cframe").position)
        .collect()
}

#[test]
fn a_full_client_plays_and_matches_the_server() {
    let mut game = Game::new(None).expect("sample loads");
    let mut client = join_full(&mut game, "a", "Rooky");
    assert_eq!(
        client_blocks(&client),
        blocks(&game),
        "the snapshot holds the world"
    );

    // The character spawns on the server and replicates; the client takes
    // it and simulates it.
    for _ in 0..30 {
        play(&mut game, "a", &mut client, Vec3::ZERO);
    }
    let (here, there) = roots(&game, 0, &client).expect("the character arrived on both sides");
    assert!(
        (here - there).length() < 0.5,
        "client {here}, server {there}"
    );

    // Walk +X for two seconds: the client moves it, its poses move the
    // server's copy.
    let mut sizes = Vec::new();
    for _ in 0..60 {
        sizes.push(play(&mut game, "a", &mut client, Vec3::X));
    }
    let (walked, server) = roots(&game, 0, &client).expect("character");
    assert!(walked.x - here.x > 15.0, "walked from {here} to {walked}");
    assert!(
        (walked - server).length() < 2.0,
        "client {walked}, server {server}"
    );

    // Standing still, both agree, and so does the rest of the world.
    for _ in 0..90 {
        play(&mut game, "a", &mut client, Vec3::ZERO);
    }
    let (here, there) = roots(&game, 0, &client).expect("character");
    assert!(
        (here - there).length() < 0.1,
        "client {here}, server {there}"
    );
    let (theirs, ours) = (blocks(&game), client_blocks(&client));
    for (s, c) in theirs.iter().zip(&ours) {
        assert!(
            (*s - *c).length() < 0.05,
            "server block {s}, client block {c}"
        );
    }
    let spinner = |dom: &rook_dom::Dom| {
        let ws = dom.find_service("Workspace").expect("workspace");
        let s = dom.find_first_child(ws, "Spinner", false).expect("spinner");
        dom.cframe_property(s, "CFrame").expect("cframe")
    };
    let server_spinner = spinner(&game.host.server().runtime().world().dom);
    let client_spinner = spinner(&client.client().runtime().world().dom);
    assert!(
        (server_spinner.position - client_spinner.position).length() < 1e-4
            && (server_spinner.rotation - client_spinner.rotation).abs_diff_eq(Mat3::ZERO, 0.05),
        "server {server_spinner:?}, client {client_spinner:?}"
    );

    let down: usize = sizes.iter().map(|s| s.0).sum();
    let up: usize = sizes.iter().map(|s| s.1).sum();
    eprintln!(
        "walking: {} bytes/tick down, {} bytes/tick up (30 Hz ticks)",
        down / sizes.len(),
        up / sizes.len()
    );
    let errors: Vec<_> = game.logs.iter().filter(|l| l.level == "error").collect();
    assert!(errors.is_empty(), "{errors:?}");
    let client_errors: Vec<_> = (client.client().take_log().into_iter())
        .filter(|e| e.kind == MessageType::Error)
        .map(|e| e.message)
        .collect();
    assert!(client_errors.is_empty(), "{client_errors:?}");
}

#[test]
fn viewers_and_full_clients_share_a_world() {
    let mut game = Game::new(None).expect("sample loads");
    game.open("v");
    game.message("v", r#"{"t":"join","name":"Viewer","binary":true}"#);
    let mut client = join_full(&mut game, "a", "Rooky");
    game.open("w");
    let out = game.message("w", r#"{"t":"join","name":"Walker","input":true}"#);
    assert!(texts(&out, "a").iter().any(|m| m["t"] == "joined"));

    let mut viewer_saw_rooky = false;
    let mut viewer_cframes = 0;
    for tick in 0..90 {
        let out = game.tick(1.0 / 30.0);
        deliver(&mut client, &out, "a");
        for m in texts(&out, "v") {
            if m["t"] == "add" && m["node"]["n"] == "Rooky" {
                viewer_saw_rooky = true;
            }
        }
        viewer_cframes += binaries(&out, "v").len();
        // Text frames to a full client are only chat and presence.
        for m in texts(&out, "a") {
            assert!(
                ["chat", "joined", "left"].contains(&m["t"].as_str().unwrap_or("")),
                "{m}"
            );
        }
        let input = json!({"t":"input","seq":tick,"move":[1,0],"jump":false});
        game.message("w", &input.to_string());
        steer(&client, Vec3::NEG_Z);
        client.step_by(1.0 / 60.0);
        client.step_by(1.0 / 60.0);
        let msgs = client.outgoing();
        if !msgs.is_empty() {
            game.binary("a", &wire::encode_to_server(&msgs));
        }
    }
    assert!(
        viewer_saw_rooky,
        "the viewer sees the full client's character"
    );
    assert!(viewer_cframes > 30, "the viewer still gets CFrame frames");

    // The full client sees both other players' characters.
    {
        let w = client.client().runtime().world();
        let dom = &w.dom;
        let players = dom.find_service("Players").expect("players");
        let characters = dom
            .children(players)
            .iter()
            .filter(|&&p| dom.ref_property(p, "Character").is_some())
            .count();
        assert_eq!(characters, 3);
    }

    // Chat stays text, both ways.
    let out = game.message("a", r#"{"t":"chat","text":"hello"}"#);
    assert_eq!(texts(&out, "v")[0]["from"], "Rooky");
    // A viewer's binary frame is ignored; a full client's garbage is
    // refused without harm.
    assert!(game.binary("v", &[1, 2, 3]).is_empty());
    let out = game.binary("a", &[wire::VERSION, 3, 0xff, 0xff]);
    assert_eq!(texts(&out, "a")[0]["t"], "error");

    game.close("v");
    game.close("w");
    for _ in 0..30 {
        let out = game.tick(1.0 / 30.0);
        deliver(&mut client, &out, "a");
        client.step_by(1.0 / 30.0);
    }
    assert_eq!(game.players(), vec!["Rooky".to_owned()]);
    let errors: Vec<_> = game.logs.iter().filter(|l| l.level == "error").collect();
    assert!(errors.is_empty(), "{errors:?}");
}

#[test]
fn a_full_client_with_another_wire_version_is_refused() {
    let mut game = Game::new(None).expect("sample loads");
    game.open("a");
    let out = game.message("a", r#"{"t":"join","name":"Old","client":"rook","wire":0}"#);
    let msgs = texts(&out, "a");
    assert_eq!(msgs[0]["t"], "error");
    assert_eq!(msgs[0]["wire"], wire::VERSION);
    assert!(binaries(&out, "a").is_empty());
    let out = game.message(
        "a",
        &json!({"t":"join","client":"rook","wire":wire::VERSION,"db":"0"}).to_string(),
    );
    assert!(
        texts(&out, "a")[0]["message"]
            .as_str()
            .is_some_and(|m| m.contains("reflection database"))
    );
    assert!(game.players().is_empty());
}

#[test]
fn a_full_client_cannot_name_what_it_cannot_see() {
    let mut game = Game::new(None).expect("sample loads");
    let _client = join_full(&mut game, "a", "Rooky");
    let hidden = {
        let mut w = game.host.server().runtime().world_mut();
        let storage = w.dom.get_service("ServerStorage").expect("storage");
        let part = w.dom.create_by_name("Part").expect("part");
        w.dom.set_parent(part, Some(storage)).expect("parent");
        part
    };
    let ws = game
        .host
        .server()
        .runtime()
        .world()
        .dom
        .find_service("Workspace")
        .expect("workspace");
    assert!(!game.host.sees(0, hidden));
    assert!(game.host.sees(0, ws));
    let remote = rook_lua::RemoteMessage {
        remote: Some(ws),
        kind: rook_lua::RemoteKind::FireServer,
        args: vec![
            rook_lua::NetValue::Instance(hidden),
            rook_lua::NetValue::Instance(ws),
        ],
    };
    let Some(ToServer::Remote(vetted)) = game.vet(0, ToServer::Remote(remote)) else {
        panic!("a remote on a visible instance passes");
    };
    assert_eq!(
        vetted.args,
        [rook_lua::NetValue::Nil, rook_lua::NetValue::Instance(ws)]
    );
    let click = ToServer::Click {
        detector: ws,
        event: "MouseClick",
    };
    assert_eq!(game.vet(0, click), None, "not a ClickDetector");
    let pose = |part, x: f32| ToServer::Pose {
        part,
        cframe: CFrame::from_position(Vec3::new(x, 0.0, 0.0)),
        linear: Vec3::ZERO,
        angular: Vec3::ZERO,
    };
    assert_eq!(game.vet(0, pose(hidden, 0.0)), None);
    assert_eq!(game.vet(0, pose(ws, f32::NAN)), None);
    assert_eq!(game.vet(0, pose(ws, 1e9)), None);
    assert!(game.vet(0, pose(ws, 5.0)).is_some());
}
