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
    // Walk from where it stands to the stack's -X side, then along its
    // bottom row, at 16 studs/s: poses at 30 Hz, ticks at 30 Hz, as Rook
    // Play and the agent send them (the server takes no faster walk). The
    // character faces +X (its look vector, -Z of its rotation, turned to
    // +X).
    let mut at = root_of(&game);
    let start = Vec3::new(18.0, 3.0, -20.0);
    while at.distance(start) > 0.1 {
        let step = (start - at).clamp_length_max(16.0 / 30.0);
        at += step;
        let v = step * 30.0;
        let msg = json!({"t":"pose","cf":[at.x,at.y,at.z, 0,0,1, 0,1,0, -1,0,0],"lv":[v.x,v.y,v.z],"av":[0,0,0]});
        game.message("a", &msg.to_string());
        game.tick(1.0 / 30.0);
    }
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
    for frame in to_client(out, conn) {
        bytes += frame.len();
        for msg in wire::decode_to_client(&frame).expect("ToClient decodes") {
            client.deliver(&msg);
        }
    }
    bytes
}

/// `conn`'s binary frames, joined from their pieces.
fn to_client(out: &[Out], conn: &str) -> Vec<Vec<u8>> {
    let mut joiner = wire::Reassembler::new(64 << 20);
    let mut frames = Vec::new();
    for message in binaries(out, conn) {
        assert!(message.len() <= wire::MAX_PIECE, "{} bytes", message.len());
        if let Some(frame) = joiner.push(&message).expect("pieces join") {
            frames.push(frame.into_owned());
        }
    }
    frames
}

/// The messages of `conn`'s binary frames.
fn messages(out: &[Out], conn: &str) -> Vec<ToClient> {
    (to_client(out, conn).iter())
        .flat_map(|f| wire::decode_to_client(f).expect("ToClient decodes"))
        .collect()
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
    for _ in 0..10 {
        game.tick(STEP);
    }
    let root = {
        let dom = &game.host.server().runtime().world().dom;
        rook_lua::character_root(dom, game.clients[0].player).expect("character")
    };
    assert_eq!(game.vet(0, pose(hidden, 0.0)), None);
    assert_eq!(game.vet(0, pose(root, f32::NAN)), None);
    assert_eq!(game.vet(0, pose(root, 1e9)), None);
    assert_eq!(game.vet(0, pose(ws, 5.0)), None, "not its own");
    assert!(game.vet(0, pose(root, 5.0)).is_some());
}

// --- Review regressions -----------------------------------------------------

fn workspace_of(game: &Game) -> InstanceId {
    let w = game.host.server().runtime().world();
    w.dom.find_service("Workspace").expect("workspace")
}

fn server_logs(game: &Game) -> Vec<String> {
    game.logs.iter().map(|l| l.text.clone()).collect()
}

fn client_logs(client: &ClientHost) -> Vec<String> {
    (client.client().take_log().into_iter())
        .map(|l| l.message)
        .collect()
}

/// A tick's remote calls for `conn`.
fn remotes(out: &[Out], conn: &str) -> Vec<rook_lua::RemoteMessage> {
    (messages(out, conn).into_iter())
        .filter_map(|m| match m {
            ToClient::Remote(r) => Some(r),
            _ => None,
        })
        .collect()
}

#[test]
fn a_raw_reference_is_vetted_as_an_instance() {
    let mut game = Game::new(None).expect("sample loads");
    let _client = join_full(&mut game, "a", "A");
    let hidden = {
        let w = game.host.server().runtime().world();
        w.dom.find_service("ServerStorage").expect("storage")
    };
    let ws = workspace_of(&game);
    assert!(!game.host.sees(0, hidden));
    let m = ToServer::Remote(rook_lua::RemoteMessage {
        remote: Some(ws),
        kind: RemoteKind::FireServer,
        args: vec![
            NetValue::Data(rook_types::Value::Ref(Some(hidden.to_ref()))),
            NetValue::Data(rook_types::Value::Ref(Some(ws.to_ref()))),
            NetValue::Table(vec![(
                NetValue::String(b"k".to_vec()),
                NetValue::Data(rook_types::Value::Ref(Some(hidden.to_ref()))),
            )]),
        ],
    });
    let decoded = (wire::decode_to_server(&wire::encode_to_server(&[m])).expect("decodes"))
        .pop()
        .expect("one");
    let Some(ToServer::Remote(vetted)) = game.vet(0, decoded) else {
        panic!("a remote on Workspace passes");
    };
    assert_eq!(
        vetted.args,
        [
            NetValue::Nil,
            NetValue::Instance(ws),
            NetValue::Table(vec![(NetValue::String(b"k".to_vec()), NetValue::Nil)]),
        ]
    );
}

#[test]
fn poses_are_rigid_and_only_from_who_simulates() {
    let mut game = Game::new(None).expect("sample loads");
    let _client = join_full(&mut game, "a", "A");
    game.open("v");
    game.message("v", r#"{"t":"join","name":"V"}"#);
    for _ in 0..10 {
        game.tick(STEP);
    }
    let pose = r#"{"t":"pose","cf":[0,5,0,1,0,0,0,1,0,0,0,1]}"#;
    // A full client's poses come in its binary frames, never as JSON.
    game.message("a", pose);
    assert!(game.clients[0].walks.is_empty());
    // A viewer's must be finite.
    game.message(
        "v",
        r#"{"t":"pose","cf":[0,5,0,1,0,0,0,1,0,0,0,1],"lv":[1e50,0,0]}"#,
    );
    game.message(
        "v",
        r#"{"t":"pose","cf":[0,5,0,1,0,0,0,1,0,0,0,1],"av":[0,1e39,0]}"#,
    );
    assert!(game.clients[1].walks.is_empty());
    // ... and a rotation: no parallel columns, no mirror.
    game.message("v", r#"{"t":"pose","cf":[0,5,0,1,0,0,1,0,0,0,0,1]}"#);
    game.message("v", r#"{"t":"pose","cf":[0,5,0,-1,0,0,0,1,0,0,0,1]}"#);
    assert!(game.clients[1].walks.is_empty());
    game.message("v", pose);
    assert_eq!(game.clients[1].walks.len(), 1);

    let ws = workspace_of(&game);
    let skewed = CFrame {
        position: Vec3::ZERO,
        rotation: Mat3::from_cols(Vec3::X, Vec3::X, Vec3::Z),
    };
    let msg = ToServer::Pose {
        part: ws,
        cframe: skewed,
        linear: Vec3::ZERO,
        angular: Vec3::ZERO,
    };
    assert_eq!(game.vet(0, msg), None);
}

#[test]
fn a_full_client_walks_every_assembly_it_owns_and_always_its_character() {
    let mut game = Game::new(None).expect("sample loads");
    game.host
        .server()
        .run_extra_script(
            r#"for i = 1, 300 do
                local p = Instance.new("Part", workspace)
                p.Name = "Owned" .. i
                p.Position = Vector3.new(i * 10, 50, 300)
            end
            local far = Instance.new("Part", workspace)
            far.Name = "Far"
            far.Anchored = true
            far.Position = Vector3.new(0, 50, -600)
            far.Anchored = false"#,
        )
        .expect("script runs");
    let _client = join_full(&mut game, "a", "A");
    for _ in 0..10 {
        game.tick(STEP);
    }
    game.host
        .server()
        .run_extra_script(
            r#"local p = game:GetService("Players"):GetPlayers()[1]
            for i = 1, 300 do workspace["Owned" .. i]:SetNetworkOwner(p) end"#,
        )
        .expect("script runs");
    let (owned, root, stack) = {
        let w = game.host.server().runtime().world();
        let ws = w.dom.find_service("Workspace").expect("workspace");
        let owned: Vec<_> = (1..=300)
            .map(|i| {
                w.dom
                    .find_first_child(ws, &format!("Owned{i}"), false)
                    .expect("part")
            })
            .collect();
        let root = rook_lua::character_root(&w.dom, game.clients[0].player).expect("character");
        // Out of the character's reach: the server's.
        let far = w.dom.find_first_child(ws, "Far", false).expect("far");
        (owned, root, far)
    };
    let pose = |part, y: f32| ToServer::Pose {
        part,
        cframe: CFrame::from_position(Vec3::new(0.0, y, 0.0)),
        linear: Vec3::ZERO,
        angular: Vec3::ZERO,
    };
    // A part it doesn't own takes no room; the character comes last,
    // after more parts than there's room for, and still walks.
    let mut poses = vec![pose(stack, 20.0)];
    poses.extend(owned.iter().map(|&p| pose(p, 60.0)));
    poses.push(pose(root, 10.0));
    assert!(game.binary("a", &wire::encode_to_server(&poses)).is_empty());
    let walks = &game.clients[0].walks;
    assert!(walks.iter().any(|w| w.part == root), "the character walks");
    assert!(!walks.iter().any(|w| w.part == stack), "not its own");
    assert_eq!(walks.len(), MAX_WALKS + 1);
    assert_eq!(
        walks.iter().map(|w| w.part).take(2).collect::<Vec<_>>(),
        owned[..2]
    );
    game.tick(STEP);
    assert!(game.clients[0].walks.iter().all(|w| w.pending.is_none()));
    // The character's root changing (one seat after another) keeps the
    // cap: what it left behind makes room.
    for i in 0..6 {
        game.host
            .server()
            .run_extra_script(&format!(
                r#"local c = game.Players:GetPlayers()[1].Character
                local old = workspace:FindFirstChild("Ride")
                if old then old:Destroy() end
                local seat = Instance.new("VehicleSeat")
                seat.Name = "Seat{i}"
                seat.RootPriority = 127
                seat.CFrame = c.HumanoidRootPart.CFrame * CFrame.new(0, -2, 0)
                seat.Parent = workspace
                local w = Instance.new("WeldConstraint")
                w.Name = "Ride"
                w.Part0 = seat
                w.Part1 = c.HumanoidRootPart
                w.Parent = workspace
                c.Humanoid.Sit = true"#
            ))
            .expect("script runs");
        game.tick(STEP);
        let seat = {
            let w = game.host.server().runtime().world();
            let ws = w.dom.find_service("Workspace").expect("workspace");
            w.dom
                .find_first_child(ws, &format!("Seat{i}"), false)
                .expect("seat")
        };
        let at = server_position(&game, seat);
        let msg = pose_of(seat, at, Vec3::ZERO);
        assert!(game.binary("a", &wire::encode_to_server(&[msg])).is_empty());
        let walks = &game.clients[0].walks;
        assert!(walks.iter().any(|w| w.part == seat), "seat {i} walks");
        assert!(walks.len() <= MAX_WALKS + 1, "{} walks", walks.len());
        game.tick(STEP);
    }
}

#[test]
fn a_joined_frame_over_the_agent_limit_goes_in_pieces() {
    let mut game = Game::new(None).expect("sample loads");
    game.host
        .server()
        .run_extra_script(
            r#"local s = Instance.new("StringValue", workspace) s.Name = "Big" s.Value = string.rep("A", 1048576)"#,
        )
        .expect("script runs");
    game.open("a");
    let join = json!({"t":"join","name":"A","client":"rook","wire":wire::VERSION,"db":db_hex()});
    let out = game.message("a", &join.to_string());
    assert!(binaries(&out, "a").len() > 1, "split");
    let frames = to_client(&out, "a");
    assert_eq!(frames.len(), 1);
    assert!(frames[0].len() > 1 << 20);
    let joined = wire::decode_joined(&frames[0]).expect("Joined decodes");
    let client = ClientHost::new(&joined, &options(), &[]).expect("client starts");
    let w = client.client().runtime().world();
    let ws = w.dom.find_service("Workspace").expect("workspace");
    let big = w.dom.find_first_child(ws, "Big", false).expect("big");
    assert_eq!(
        w.dom.string_property(big, "Value"),
        Some("A".repeat(1 << 20))
    );
}

#[test]
fn an_instance_fired_as_it_is_made_arrives() {
    let mut game = Game::new(None).expect("sample loads");
    game.host
        .server()
        .run_extra_script(r#"local r = Instance.new("RemoteEvent", workspace) r.Name = "Notice""#)
        .expect("script runs");
    let mut client = join_full(&mut game, "a", "A");
    client
        .client()
        .run_extra_script(
            r#"workspace.Notice.OnClientEvent:Connect(function(x) print("value received", typeof(x), x and x.Name) end)"#,
        )
        .expect("script runs");
    game.host
        .server()
        .run_extra_script(
            r#"local f = Instance.new("Folder", workspace) f.Name = "Fresh" workspace.Notice:FireAllClients(f)"#,
        )
        .expect("script runs");
    let out = game.tick(STEP);
    deliver(&mut client, &out, "a");
    client.step();
    let logs = client_logs(&client);
    assert!(
        logs.iter()
            .any(|s| s.contains("value received Instance Fresh")),
        "{logs:?}"
    );
}

#[test]
fn a_property_changed_around_a_move_signals_in_order() {
    let mut game = Game::new(None).expect("sample loads");
    game.host
        .server()
        .run_extra_script(
            r#"local s = Instance.new("IntValue", workspace) s.Name = "Probe" local f = Instance.new("Folder", workspace) f.Name = "NewParent""#,
        )
        .expect("script runs");
    let mut client = join_full(&mut game, "a", "A");
    client
        .client()
        .run_extra_script(
            r#"local s = workspace.Probe s.Changed:Connect(function(v) print("value changed", v) end) s.AncestryChanged:Connect(function() print("parent changed") end)"#,
        )
        .expect("script runs");
    game.host
        .server()
        .run_extra_script(
            r#"local s = workspace.Probe s.Value = 1 s.Parent = workspace.NewParent s.Value = 2"#,
        )
        .expect("script runs");
    let out = game.tick(STEP);
    deliver(&mut client, &out, "a");
    client.step();
    let logs: Vec<_> = (client_logs(&client).into_iter())
        .filter(|l| l.contains("changed"))
        .collect();
    assert_eq!(logs, ["value changed 2", "parent changed"]);
}

#[test]
fn invokes_fail_when_the_client_leaves_or_cannot_answer() {
    let mut game = Game::new(None).expect("sample loads");
    let _client = join_full(&mut game, "a", "A");
    game.open("v");
    game.message("v", r#"{"t":"join","name":"V"}"#);
    game.host
        .server()
        .run_extra_script(
            r#"
            local r = Instance.new("RemoteFunction", workspace)
            local players = game:GetService("Players")
            task.spawn(function()
                print("full", pcall(function() return r:InvokeClient(players.A) end))
            end)
            task.spawn(function()
                print("viewer", pcall(function() return r:InvokeClient(players.V) end))
            end)
            "#,
        )
        .expect("script runs");
    let out = game.tick(STEP);
    assert!(
        remotes(&out, "a")
            .iter()
            .any(|r| matches!(r.kind, RemoteKind::InvokeClient { .. }))
    );
    game.tick(STEP);
    let logs = server_logs(&game);
    assert!(
        logs.iter().any(|l| l.starts_with("viewer false")),
        "a viewer can't answer: {logs:?}"
    );
    assert!(!logs.iter().any(|l| l.starts_with("full")), "{logs:?}");
    game.close("a");
    for _ in 0..3 {
        game.tick(STEP);
    }
    let logs = server_logs(&game);
    assert!(
        logs.iter().any(|l| l.starts_with("full false")),
        "leaving fails it: {logs:?}"
    );
}

#[test]
fn a_full_client_receives_more_attributes_than_the_old_cap() {
    let mut game = Game::new(None).expect("sample loads");
    {
        let mut w = game.host.server().runtime().world_mut();
        let ws = w.dom.find_service("Workspace").expect("workspace");
        for i in 0..5000 {
            w.dom
                .set_attribute(ws, &format!("n{i}"), Some(rook_types::Value::Bool(true)))
                .expect("attribute");
        }
    }
    let client = join_full(&mut game, "a", "A");
    let w = client.client().runtime().world();
    let ws = w.dom.find_service("Workspace").expect("workspace");
    assert_eq!(
        w.dom.attribute(ws, "n4999"),
        Some(&rook_types::Value::Bool(true))
    );
}

#[test]
fn a_late_joiner_misses_earlier_events() {
    let mut game = Game::new(None).expect("sample loads");
    let _client = join_full(&mut game, "a", "A");
    game.tick(STEP);
    game.host
        .server()
        .run_extra_script(
            r#"local r = Instance.new("RemoteEvent", workspace) r:FireAllClients("before join")"#,
        )
        .expect("script runs");
    let _late = join_full(&mut game, "b", "B");
    let out = game.tick(STEP);
    assert_eq!(remotes(&out, "a").len(), 1, "the one there hears it");
    assert!(remotes(&out, "b").is_empty(), "the late one doesn't");
}

#[test]
fn a_destroyed_instance_named_by_a_client_is_refused() {
    let mut game = Game::new(None).expect("sample loads");
    let _client = join_full(&mut game, "a", "A");
    let id = {
        let mut w = game.host.server().runtime().world_mut();
        let ws = w.dom.find_service("Workspace").expect("workspace");
        let id = w.dom.create_by_name("ClickDetector").expect("detector");
        w.dom.set_parent(id, Some(ws)).expect("parent");
        id
    };
    game.tick(STEP);
    game.host
        .server()
        .runtime()
        .world_mut()
        .dom
        .destroy(id)
        .expect("destroy");
    for _ in 0..4 {
        game.tick(STEP);
    }
    assert!(!game.host.sees(0, id));
    let click = ToServer::Click {
        detector: id,
        event: "MouseClick",
    };
    assert_eq!(game.vet(0, click), None);
    let prompt = ToServer::Prompt(rook_lua::PromptAction {
        prompt: id,
        kind: rook_lua::PromptActionKind::Triggered,
    });
    assert_eq!(game.vet(0, prompt), None);
}

#[test]
fn remotes_a_client_cannot_see_are_not_sent() {
    let mut game = Game::new(None).expect("sample loads");
    let _client = join_full(&mut game, "a", "A");
    game.host
        .server()
        .run_extra_script(
            r#"
            local storage = game:GetService("ServerStorage")
            Instance.new("RemoteEvent", storage):FireAllClients("private event")
            local secret = Instance.new("Folder", storage)
            local open = Instance.new("RemoteEvent", workspace)
            open.Name = "Open"
            open:FireAllClients(secret, "public")
            "#,
        )
        .expect("script runs");
    let out = game.tick(STEP);
    let sent = remotes(&out, "a");
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(
        sent.iter()
            .all(|r| r.remote.is_some_and(|id| game.host.sees(0, id)))
    );
    assert_eq!(
        sent[0].args,
        [NetValue::Nil, NetValue::String(b"public".to_vec())]
    );
}

#[test]
fn invokes_of_what_is_no_remote_function_are_refused() {
    let mut game = Game::new(None).expect("sample loads");
    let _client = join_full(&mut game, "a", "A");
    let ws = workspace_of(&game);
    for (call, remote) in [(1, Some(ws)), (2, None)] {
        let m = ToServer::Remote(rook_lua::RemoteMessage {
            remote,
            kind: RemoteKind::InvokeServer { call },
            args: vec![],
        });
        assert!(game.binary("a", &wire::encode_to_server(&[m])).is_empty());
    }
    let out = game.tick(STEP);
    let mut replies: Vec<_> = (remotes(&out, "a").into_iter())
        .filter_map(|r| match r.kind {
            RemoteKind::Reply { call, ok } => Some((call, ok)),
            _ => None,
        })
        .collect();
    replies.sort_unstable();
    assert_eq!(replies, [(1, false), (2, false)]);
    assert_eq!(game.host.pending_invokes(0), 0, "nothing kept");

    // An enum item that doesn't exist doesn't decode.
    let e = rook_reflection::database()
        .enum_by_name("Material")
        .expect("Material");
    assert!(e.item_name(123_456).is_none());
    let m = ToServer::Remote(rook_lua::RemoteMessage {
        remote: Some(ws),
        kind: RemoteKind::FireServer,
        args: vec![NetValue::EnumItem(e.id, 123_456)],
    });
    let out = game.binary("a", &wire::encode_to_server(&[m]));
    assert_eq!(texts(&out, "a")[0]["t"], "error");
}

#[test]
fn clicks_and_prompts_must_be_within_reach() {
    use rook_lua::{PromptAction, PromptActionKind as Kind};
    let mut game = Game::new(None).expect("sample loads");
    let _client = join_full(&mut game, "a", "A");
    for _ in 0..30 {
        game.tick(STEP);
    }
    let at = game.character_position(0).expect("a character");
    let script = format!(
        r#"
        local function part(name, y, enabled, hold)
            local p = Instance.new("Part", workspace)
            p.Name = name
            p.Anchored = true
            p.Position = Vector3.new({x}, y, {z})
            local prompt = Instance.new("ProximityPrompt", p)
            prompt.Enabled = enabled
            prompt.HoldDuration = hold
            prompt.Triggered:Connect(function() print(name .. " prompt fired") end)
            local click = Instance.new("ClickDetector", p)
            click.MaxActivationDistance = 10
            click.MouseClick:Connect(function() print(name .. " click fired") end)
            return p
        end
        part("Far", 1000, true, 0)
        part("Off", {y}, false, 0)
        part("Near", {y}, true, 0)
        part("Held", {y}, true, 1)
        "#,
        x = at.x,
        y = at.y,
        z = at.z
    );
    game.host
        .server()
        .run_extra_script(&script)
        .expect("script runs");
    game.tick(STEP);
    let find = |game: &Game, name: &str| {
        let w = game.host.server().runtime().world();
        let ws = w.dom.find_service("Workspace").expect("workspace");
        let p = w.dom.find_first_child(ws, name, false).expect(name);
        (
            w.dom
                .find_first_child_of_class(p, "ProximityPrompt")
                .expect("prompt"),
            w.dom
                .find_first_child_of_class(p, "ClickDetector")
                .expect("detector"),
        )
    };
    let act = |game: &mut Game, m: ToServer| {
        let Some(m) = game.vet(0, m) else {
            return false;
        };
        game.host.deliver(0, m);
        true
    };
    let trigger = |prompt| {
        ToServer::Prompt(PromptAction {
            prompt,
            kind: Kind::Triggered,
        })
    };
    let click = |detector| ToServer::Click {
        detector,
        event: "MouseClick",
    };

    let (prompt, detector) = find(&game, "Far");
    assert!(!act(&mut game, trigger(prompt)), "too far to trigger");
    assert!(!act(&mut game, click(detector)), "too far to click");
    let (prompt, _) = find(&game, "Off");
    assert!(!act(&mut game, trigger(prompt)), "disabled");
    let (prompt, detector) = find(&game, "Near");
    assert!(act(&mut game, trigger(prompt)));
    assert!(act(&mut game, click(detector)));
    let (held, _) = find(&game, "Held");
    assert!(!act(&mut game, trigger(held)), "not held");
    let release = |kind| ToServer::Prompt(PromptAction { prompt: held, kind });
    assert!(
        !act(&mut game, release(Kind::HoldEnded)),
        "nothing to release"
    );
    assert!(act(&mut game, release(Kind::HoldBegan)));
    assert!(!act(&mut game, trigger(held)), "held too short");
    for _ in 0..60 {
        game.tick(STEP);
    }
    assert!(act(&mut game, release(Kind::HoldEnded)));
    assert!(act(&mut game, trigger(held)), "held long enough");
    assert!(act(&mut game, release(Kind::TriggerEnded)));
    assert!(!act(&mut game, release(Kind::TriggerEnded)), "ended once");
    game.tick(STEP);

    let logs = server_logs(&game);
    let fired: Vec<_> = logs.iter().filter(|l| l.contains("fired")).collect();
    assert_eq!(
        fired,
        ["Near prompt fired", "Near click fired", "Held prompt fired"],
        "{logs:?}"
    );
}

#[test]
fn a_reply_counts_only_from_who_was_invoked() {
    let mut game = Game::new(None).expect("sample loads");
    game.host
        .server()
        .run_extra_script(r#"Instance.new("RemoteFunction", workspace)"#)
        .expect("script runs");
    let _a = join_full(&mut game, "a", "A");
    let _b = join_full(&mut game, "b", "B");
    game.host
        .server()
        .run_extra_script(
            r#"task.spawn(function() print("result", workspace.RemoteFunction:InvokeClient(game:GetService("Players").B)) end)"#,
        )
        .expect("script runs");
    let out = game.tick(STEP);
    let call = (remotes(&out, "b").into_iter())
        .find_map(|r| match r.kind {
            RemoteKind::InvokeClient { call, .. } => Some(call),
            _ => None,
        })
        .expect("an invoke");
    let reply = |s: &str| {
        let m = ToServer::Remote(rook_lua::RemoteMessage {
            remote: None,
            kind: RemoteKind::Reply { call, ok: true },
            args: vec![NetValue::String(s.as_bytes().to_vec())],
        });
        wire::encode_to_server(&[m])
    };
    game.binary("a", &reply("wrong"));
    game.binary("b", &reply("right"));
    game.tick(STEP);
    let logs = server_logs(&game);
    assert!(logs.iter().any(|l| l == "result right"), "{logs:?}");
    assert!(!logs.iter().any(|l| l.contains("wrong")), "{logs:?}");
}

// --- Second review ----------------------------------------------------------

#[test]
fn invokes_abandoned_by_a_leaving_client_never_run() {
    let mut game = Game::new(None).expect("sample loads");
    game.host
        .server()
        .run_extra_script(r#"Instance.new("RemoteFunction", workspace)"#)
        .expect("script runs");
    let remote = {
        let w = game.host.server().runtime().world();
        let ws = w.dom.find_service("Workspace").expect("workspace");
        w.dom
            .find_first_child_of_class(ws, "RemoteFunction")
            .expect("remote")
    };
    for _ in 0..2 {
        let _client = join_full(&mut game, "a", "A");
        let m = ToServer::Remote(rook_lua::RemoteMessage {
            remote: Some(remote),
            kind: RemoteKind::InvokeServer { call: 1 },
            args: vec![],
        });
        game.binary("a", &wire::encode_to_server(&vec![m; 300]));
        assert_eq!(
            game.host.pending_invokes(0),
            rook_engine::session::host::MAX_PENDING_INVOKES
        );
        game.close("a");
        game.tick(STEP);
    }
    game.host
        .server()
        .run_extra_script(
            r#"workspace.RemoteFunction.OnServerInvoke = function() print("abandoned call ran") end"#,
        )
        .expect("script runs");
    for _ in 0..5 {
        game.tick(STEP);
    }
    let logs = server_logs(&game);
    assert!(!logs.iter().any(|l| l.contains("abandoned")), "{logs:?}");
}

#[test]
fn many_answered_invokes_are_not_counted_as_waiting() {
    let mut game = Game::new(None).expect("sample loads");
    game.host
        .server()
        .run_extra_script(
            r#"Instance.new("RemoteFunction", workspace).OnServerInvoke = function() return true end"#,
        )
        .expect("script runs");
    let _client = join_full(&mut game, "a", "A");
    let remote = {
        let w = game.host.server().runtime().world();
        let ws = w.dom.find_service("Workspace").expect("workspace");
        w.dom
            .find_first_child_of_class(ws, "RemoteFunction")
            .expect("remote")
    };
    let msgs: Vec<_> = (1..=300)
        .map(|call| {
            ToServer::Remote(rook_lua::RemoteMessage {
                remote: Some(remote),
                kind: RemoteKind::InvokeServer { call },
                args: vec![],
            })
        })
        .collect();
    game.binary("a", &wire::encode_to_server(&msgs));
    let replies: Vec<_> = (remotes(&game.tick(STEP), "a").into_iter())
        .filter_map(|r| match r.kind {
            RemoteKind::Reply { call, ok } => Some((call, ok)),
            _ => None,
        })
        .collect();
    let want: Vec<_> = (1..=300).map(|call| (call, true)).collect();
    assert_eq!(replies, want, "all answered, in order");
}

#[test]
fn what_waited_for_a_join_is_checked_when_it_goes() {
    let mut game = Game::new(None).expect("sample loads");
    let _a = join_full(&mut game, "a", "A");
    game.tick(STEP);
    game.host
        .server()
        .run_extra_script(
            r#"local r = Instance.new("RemoteFunction", workspace)
            local p = game:GetService("Players"):GetPlayers()[1]
            task.spawn(function() print("done", pcall(function() return r:InvokeClient(p, "secret") end)) end)"#,
        )
        .expect("script runs");
    let _b = join_full(&mut game, "b", "B");
    game.host
        .server()
        .run_extra_script(r#"workspace.RemoteFunction.Parent = game:GetService("ServerStorage")"#)
        .expect("script runs");
    let out = game.tick(STEP);
    assert!(remotes(&out, "a").is_empty(), "the remote is private now");
    game.tick(STEP);
    let logs = server_logs(&game);
    assert!(
        logs.iter().any(|l| l.starts_with("done false")),
        "the invoke failed: {logs:?}"
    );
}

#[test]
fn a_broadcast_with_nobody_to_hear_it_is_dropped() {
    let mut game = Game::new(None).expect("sample loads");
    game.host
        .server()
        .run_extra_script(
            r#"local r = Instance.new("RemoteEvent", workspace)
            game:GetService("Players").PlayerRemoving:Connect(function(p) r:FireAllClients("left", p.Name) end)"#,
        )
        .expect("script runs");
    let _a = join_full(&mut game, "a", "A");
    game.tick(STEP);
    game.close("a");
    let _b = join_full(&mut game, "b", "B");
    assert!(remotes(&game.tick(STEP), "b").is_empty());
}

#[test]
fn an_invoke_of_a_destroyed_remote_is_answered() {
    let mut game = Game::new(None).expect("sample loads");
    game.host
        .server()
        .run_extra_script(r#"Instance.new("RemoteFunction", workspace)"#)
        .expect("script runs");
    let mut client = join_full(&mut game, "a", "A");
    client
        .client()
        .run_extra_script(
            r#"task.spawn(function() print("done", pcall(function() workspace.RemoteFunction:InvokeServer() end)) end)"#,
        )
        .expect("script runs");
    let msgs = client.outgoing();
    game.host
        .server()
        .run_extra_script("workspace.RemoteFunction:Destroy()")
        .expect("script runs");
    for _ in 0..4 {
        game.tick(STEP);
    }
    assert!(game.binary("a", &wire::encode_to_server(&msgs)).is_empty());
    for _ in 0..2 {
        let out = game.tick(STEP);
        deliver(&mut client, &out, "a");
        client.step();
    }
    let logs = client_logs(&client);
    assert!(logs.iter().any(|l| l.starts_with("done false")), "{logs:?}");
}

#[test]
fn an_invoke_of_a_client_on_a_remote_it_never_gets_fails() {
    let mut game = Game::new(None).expect("sample loads");
    let mut client = join_full(&mut game, "a", "A");
    let (hidden, player) = {
        let w = game.host.server().runtime().world();
        (
            w.dom.find_service("ServerStorage").expect("storage"),
            game.clients[0].player,
        )
    };
    client.deliver(&ToClient::Remote(rook_lua::RemoteMessage {
        remote: Some(hidden),
        kind: RemoteKind::InvokeClient { player, call: 7 },
        args: vec![],
    }));
    assert!(
        client
            .outgoing()
            .iter()
            .all(|m| !matches!(m, ToServer::Remote(_)))
    );
    client.deliver(&ToClient::Updates {
        time: 0.0,
        updates: vec![],
    });
    let replies: Vec<_> = (client.outgoing().into_iter())
        .filter_map(|m| match m {
            ToServer::Remote(rook_lua::RemoteMessage {
                kind: RemoteKind::Reply { call, ok },
                ..
            }) => Some((call, ok)),
            _ => None,
        })
        .collect();
    assert_eq!(replies, [(7, false)]);
}

#[test]
fn a_client_holds_only_so_many_messages_for_what_it_lacks() {
    use rook_engine::session::host::MAX_EARLY_MESSAGES;
    let mut game = Game::new(None).expect("sample loads");
    game.host
        .server()
        .run_extra_script(r#"Instance.new("RemoteEvent", workspace)"#)
        .expect("script runs");
    let mut client = join_full(&mut game, "a", "A");
    client
        .client()
        .run_extra_script(
            r#"local n = 0 workspace.RemoteEvent.OnClientEvent:Connect(function() n += 1 if n == 10 then print("ten heard") end end)"#,
        )
        .expect("script runs");
    let (remote, hidden) = {
        let w = game.host.server().runtime().world();
        let ws = w.dom.find_service("Workspace").expect("workspace");
        (
            w.dom
                .find_first_child_of_class(ws, "RemoteEvent")
                .expect("remote"),
            w.dom.find_service("ServerStorage").expect("storage"),
        )
    };
    for i in 0..MAX_EARLY_MESSAGES + 10 {
        client.deliver(&ToClient::Remote(rook_lua::RemoteMessage {
            remote: Some(remote),
            kind: RemoteKind::FireAllClients,
            args: if i == 0 {
                vec![NetValue::Instance(hidden)]
            } else {
                vec![]
            },
        }));
    }
    // The oldest went as they were, in order, once the queue was full.
    assert!(client_logs(&client).iter().any(|l| l == "ten heard"));
}

#[test]
fn prompt_holds_count_only_while_pressable_and_trigger_once() {
    use rook_lua::{PromptAction, PromptActionKind as Kind};
    let mut game = Game::new(None).expect("sample loads");
    let _client = join_full(&mut game, "a", "A");
    for _ in 0..30 {
        game.tick(STEP);
    }
    let at = game.character_position(0).expect("a character");
    let script = format!(
        r#"
        for _, spec in {{ {{"Short", 0.2}}, {{"Long", 1}}, {{"Instant", 0}} }} do
            local p = Instance.new("Part", workspace)
            p.Name = spec[1]
            p.Anchored = true
            p.Position = Vector3.new({x}, {y}, {z})
            local prompt = Instance.new("ProximityPrompt", p)
            prompt.HoldDuration = spec[2]
            prompt.Triggered:Connect(function() print(spec[1] .. " fired") end)
        end
        "#,
        x = at.x,
        y = at.y,
        z = at.z
    );
    game.host
        .server()
        .run_extra_script(&script)
        .expect("script runs");
    game.tick(STEP);
    let prompt = |game: &Game, name: &str| {
        let w = game.host.server().runtime().world();
        let ws = w.dom.find_service("Workspace").expect("workspace");
        let p = w.dom.find_first_child(ws, name, false).expect(name);
        w.dom
            .find_first_child_of_class(p, "ProximityPrompt")
            .expect("prompt")
    };
    let act = |game: &mut Game, prompt, kind| {
        let Some(m) = game.vet(0, ToServer::Prompt(PromptAction { prompt, kind })) else {
            return false;
        };
        game.host.deliver(0, m);
        true
    };
    // A short hold all at once doesn't trigger: no fixed slack covers it.
    let short = prompt(&game, "Short");
    assert!(act(&mut game, short, Kind::HoldBegan));
    assert!(act(&mut game, short, Kind::HoldEnded));
    assert!(!act(&mut game, short, Kind::Triggered));

    // Time while the prompt is disabled doesn't count.
    let long = prompt(&game, "Long");
    assert!(act(&mut game, long, Kind::HoldBegan));
    game.host
        .server()
        .run_extra_script("workspace.Long.ProximityPrompt.Enabled = false")
        .expect("script runs");
    for _ in 0..70 {
        game.tick(STEP);
    }
    game.host
        .server()
        .run_extra_script("workspace.Long.ProximityPrompt.Enabled = true")
        .expect("script runs");
    assert!(
        !act(&mut game, long, Kind::HoldEnded),
        "the hold was dropped"
    );
    assert!(!act(&mut game, long, Kind::Triggered));

    // A completed hold waits for its trigger only so long.
    assert!(act(&mut game, long, Kind::HoldBegan));
    for _ in 0..60 {
        game.tick(STEP);
    }
    assert!(act(&mut game, long, Kind::HoldEnded));
    for _ in 0..90 {
        game.tick(STEP);
    }
    assert!(!act(&mut game, long, Kind::Triggered), "expired");
    assert!(game.clients[0].prompts.is_empty());

    // An instant prompt triggers once until released.
    let instant = prompt(&game, "Instant");
    assert!(act(&mut game, instant, Kind::Triggered));
    assert!(!act(&mut game, instant, Kind::Triggered));
    assert!(act(&mut game, instant, Kind::TriggerEnded));
    assert!(act(&mut game, instant, Kind::Triggered));
    game.tick(STEP);
    let fired: Vec<_> = (server_logs(&game).into_iter())
        .filter(|l| l.contains("fired"))
        .collect();
    assert_eq!(fired, ["Instant fired", "Instant fired"]);
}

#[test]
fn only_clicks_in_workspace_count_and_hovers_end_after_they_begin() {
    let mut game = Game::new(None).expect("sample loads");
    let _client = join_full(&mut game, "a", "A");
    for _ in 0..30 {
        game.tick(STEP);
    }
    let at = game.character_position(0).expect("a character");
    let script = format!(
        r#"
        for _, parent in {{ game:GetService("ReplicatedStorage"), workspace }} do
            local p = Instance.new("Part", parent)
            p.Name = "Button"
            p.Anchored = true
            p.Position = Vector3.new({x}, {y}, {z})
            local c = Instance.new("ClickDetector", p)
            c.MouseClick:Connect(function() print(parent.Name .. " clicked") end)
        end
        "#,
        x = at.x,
        y = at.y,
        z = at.z
    );
    game.host
        .server()
        .run_extra_script(&script)
        .expect("script runs");
    game.tick(STEP);
    let detector = |game: &Game, service: &str| {
        let w = game.host.server().runtime().world();
        let s = w.dom.find_service(service).expect(service);
        let p = w.dom.find_first_child(s, "Button", false).expect("button");
        w.dom
            .find_first_child_of_class(p, "ClickDetector")
            .expect("detector")
    };
    let click = |detector, event| ToServer::Click { detector, event };
    let stored = detector(&game, "ReplicatedStorage");
    assert!(game.host.sees(0, stored));
    assert_eq!(game.vet(0, click(stored, "MouseClick")), None);
    let button = detector(&game, "Workspace");
    assert!(game.vet(0, click(button, "MouseClick")).is_some());
    assert_eq!(game.vet(0, click(button, "MouseHoverLeave")), None);
    assert!(game.vet(0, click(button, "MouseHoverEnter")).is_some());
    assert_eq!(game.vet(0, click(button, "MouseHoverEnter")), None);
    assert!(game.vet(0, click(button, "MouseHoverLeave")).is_some());
    assert_eq!(game.vet(0, click(button, "MouseHoverLeave")), None);
}

#[test]
fn a_deep_tree_crosses_the_wire_on_a_small_stack() {
    let mut game = Game::new(None).expect("sample loads");
    {
        let mut w = game.host.server().runtime().world_mut();
        let mut parent = w.dom.find_service("Workspace").expect("workspace");
        for _ in 0..5000 {
            let f = w.dom.create_by_name("Folder").expect("folder");
            w.dom.set_parent(f, Some(parent)).expect("parent");
            parent = f;
        }
    }
    game.open("a");
    let join = json!({"t":"join","name":"A","client":"rook","wire":wire::VERSION,"db":db_hex()});
    let out = game.message("a", &join.to_string());
    let frame = to_client(&out, "a").pop().expect("Joined");
    // A browser gives WebAssembly about 1 MiB of stack.
    std::thread::Builder::new()
        .stack_size(1 << 20)
        .spawn(move || {
            let joined = wire::decode_joined(&frame).expect("decodes");
            let again = wire::encode_joined(&joined);
            assert_eq!(again, frame);
            let client = ClientHost::new(&joined, &options(), &[]).expect("client starts");
            drop(joined);
            let w = client.client().runtime().world();
            let ws = w.dom.find_service("Workspace").expect("workspace");
            let mut depth = 0;
            let mut at = ws;
            while let Some(f) = w.dom.find_first_child_of_class(at, "Folder") {
                (depth, at) = (depth + 1, f);
            }
            assert_eq!(depth, 5000);
        })
        .expect("thread")
        .join()
        .expect("no overflow");
}

// --- Automatic network ownership -------------------------------------------

/// The local character's root on a full client.
fn own_root(client: &ClientHost) -> Option<Vec3> {
    let w = client.client().runtime().world();
    let root = rook_lua::character_root(&w.dom, w.dom.local_player()?)?;
    Some(w.dom.cframe_property(root, "CFrame")?.position)
}

/// One 30 Hz tick with several full clients, each walking `walks[i]`.
fn play_all(game: &mut Game, clients: &mut [(&str, ClientHost)], walks: &[Vec3]) {
    let out = game.tick(1.0 / 30.0);
    for (i, (conn, client)) in clients.iter_mut().enumerate() {
        deliver(client, &out, conn);
        for _ in 0..2 {
            steer(client, walks[i]);
            client.step_by(1.0 / 60.0);
            let msgs = client.outgoing();
            if !msgs.is_empty() {
                game.binary(conn, &wire::encode_to_server(&msgs));
            }
        }
    }
}

#[test]
fn a_full_client_pushes_the_stack_and_another_sees_it_fall() {
    let mut game = Game::new(None).expect("sample loads");
    let a = join_full(&mut game, "a", "Pusher");
    let b = join_full(&mut game, "b", "Watcher");
    let mut clients = [("a", a), ("b", b)];
    for _ in 0..30 {
        play_all(&mut game, &mut clients, &[Vec3::ZERO, Vec3::ZERO]);
    }
    let before = blocks(&game);
    // Walk to the stack's -X side, then through it along +X.
    for tick in 0..240 {
        let at = own_root(&clients[0].1).expect("a character");
        let goal = if tick < 120 {
            Vec3::new(20.0, at.y, -20.0)
        } else {
            Vec3::new(40.0, at.y, -20.0)
        };
        let mut d = goal - at;
        d.y = 0.0;
        let d = d.normalize_or_zero();
        play_all(&mut game, &mut clients, &[d, Vec3::ZERO]);
    }
    // Then stand still while it settles.
    for _ in 0..120 {
        play_all(&mut game, &mut clients, &[Vec3::ZERO, Vec3::ZERO]);
    }
    let after = blocks(&game);
    let moved: Vec<f32> = (before.iter().zip(&after))
        .map(|(b, a)| (*a - *b).length())
        .collect();
    let pushed = moved.iter().filter(|&&d| d > 1.0).count();
    assert!(pushed >= 3, "{pushed} blocks moved: {moved:?}");
    for (i, (_, client)) in clients.iter().enumerate() {
        for (s, c) in after.iter().zip(&client_blocks(client)) {
            assert!(
                (*s - *c).length() < 0.25,
                "client {i}: server block {s}, client block {c}"
            );
        }
    }
    let errors: Vec<_> = game.logs.iter().filter(|l| l.level == "error").collect();
    assert!(errors.is_empty(), "{errors:?}");
}

// --- Plausible poses ---------------------------------------------------------

fn stack_parts(game: &Game) -> Vec<InstanceId> {
    let w = game.host.server().runtime().world();
    let ws = w.dom.find_service("Workspace").expect("workspace");
    let stack = w.dom.find_first_child(ws, "Stack", false).expect("stack");
    w.dom.children(stack).to_vec()
}

fn given_to(game: &Game, part: InstanceId) -> Option<InstanceId> {
    let mut w = game.host.server().runtime().world_mut();
    rook_lua::automatic_owner(&mut w, part)
}

fn pose_of(part: InstanceId, at: Vec3, linear: Vec3) -> ToServer {
    ToServer::Pose {
        part,
        cframe: CFrame::from_position(at),
        linear,
        angular: Vec3::ZERO,
    }
}

fn server_position(game: &Game, part: InstanceId) -> Vec3 {
    let w = game.host.server().runtime().world();
    w.dom
        .cframe_property(part, "CFrame")
        .expect("cframe")
        .position
}

#[test]
fn implausible_moves_of_a_given_part_take_it_back() {
    let mut game = Game::new(None).expect("sample loads");
    let mut client = join_full(&mut game, "a", "A");
    for _ in 0..30 {
        play(&mut game, "a", &mut client, Vec3::ZERO);
    }
    let player = game.clients[0].player;
    let parts = stack_parts(&game);
    assert!(
        parts.iter().all(|&p| given_to(&game, p) == Some(player)),
        "the stack is near A"
    );
    let send = |game: &mut Game, m: ToServer| {
        assert!(game.binary("a", &wire::encode_to_server(&[m])).is_empty());
    };
    // A teleport, a flight away from the owner within its speed, a spin
    // and a speed past the limits: each is dropped and the part goes back.
    let at = server_position(&game, parts[0]);
    send(
        &mut game,
        pose_of(parts[0], at + Vec3::new(300.0, 0.0, 0.0), Vec3::ZERO),
    );
    let owner = game.character_position(0).expect("character");
    let away = (at - owner).normalize() * 110.0 + owner;
    send(&mut game, pose_of(parts[1], away, Vec3::ZERO));
    let (two, three) = (
        server_position(&game, parts[2]),
        server_position(&game, parts[3]),
    );
    send(
        &mut game,
        pose_of(parts[2], two, Vec3::new(0.0, 0.0, 5000.0)),
    );
    send(
        &mut game,
        ToServer::Pose {
            part: parts[3],
            cframe: CFrame::from_position(three),
            linear: Vec3::ZERO,
            angular: Vec3::new(0.0, 500.0, 0.0),
        },
    );
    // A plausible nudge stays.
    let nudged = server_position(&game, parts[4]) + Vec3::new(0.0, 0.0, 0.2);
    send(
        &mut game,
        pose_of(parts[4], nudged, Vec3::new(0.0, 0.0, 6.0)),
    );
    for &p in &parts[..4] {
        assert_eq!(given_to(&game, p), None, "taken back");
    }
    assert_eq!(given_to(&game, parts[4]), Some(player));
    game.tick(STEP);
    assert!(server_position(&game, parts[0]).distance(at) < 1.0);
    assert!((server_position(&game, parts[4]) - nudged).length() < 0.1);
    // The server keeps them a while, then they're the client's again.
    for _ in 0..60 {
        play(&mut game, "a", &mut client, Vec3::ZERO);
    }
    assert_eq!(given_to(&game, parts[0]), None);
    for _ in 0..90 {
        play(&mut game, "a", &mut client, Vec3::ZERO);
    }
    assert_eq!(given_to(&game, parts[0]), Some(player));
}

#[test]
fn a_characters_poses_move_it_only_as_its_humanoid_could() {
    let mut game = Game::new(None).expect("sample loads");
    let mut client = join_full(&mut game, "a", "A");
    for _ in 0..30 {
        play(&mut game, "a", &mut client, Vec3::ZERO);
    }
    let root = {
        let dom = &game.host.server().runtime().world().dom;
        rook_lua::character_root(dom, game.clients[0].player).expect("character")
    };
    let take = |game: &mut Game, at: Vec3, v: Vec3| {
        game.binary("a", &wire::encode_to_server(&[pose_of(root, at, v)]));
        game.tick(STEP);
        server_position(game, root).distance(at) < 0.01
    };
    let here = server_position(&game, root);
    assert!(
        !take(&mut game, here + Vec3::new(100.0, 0.0, 0.0), Vec3::ZERO),
        "teleport"
    );
    assert!(
        !take(
            &mut game,
            here + Vec3::new(0.5, 0.0, 0.0),
            Vec3::new(200.0, 0.0, 0.0)
        ),
        "too fast for its WalkSpeed"
    );
    assert!(
        !take(
            &mut game,
            here + Vec3::new(0.0, 0.5, 0.0),
            Vec3::new(0.0, 300.0, 0.0)
        ),
        "too high a jump"
    );
    // Bunched-up steps of a walk pass until they outrun the time (since
    // a pose that stood still).
    assert!(take(&mut game, here, Vec3::ZERO));
    let mut at = here;
    let mut taken = 0;
    for _ in 0..20 {
        at += Vec3::new(4.0, 0.0, 0.0);
        let m = pose_of(root, at, Vec3::new(16.0, 0.0, 0.0));
        game.binary("a", &wire::encode_to_server(&[m]));
        if game.clients[0]
            .walks
            .iter()
            .any(|w| w.pending.is_some_and(|p| p.cframe.position == at))
        {
            taken += 1;
        }
    }
    assert!(
        (1..20).contains(&taken),
        "{taken} of 20 bunched steps taken"
    );
    game.tick(STEP);
    // A script's faster WalkSpeed lets it go faster.
    for _ in 0..30 {
        game.tick(STEP);
    }
    game.host
        .server()
        .run_extra_script("game.Players:GetPlayers()[1].Character.Humanoid.WalkSpeed = 100")
        .expect("script runs");
    let here = server_position(&game, root);
    assert!(take(
        &mut game,
        here + Vec3::new(100.0 / 60.0, 0.0, 0.0),
        Vec3::new(100.0, 0.0, 0.0)
    ));
}

fn character_parts(game: &Game) -> (InstanceId, InstanceId) {
    let w = game.host.server().runtime().world();
    let player = game.clients[0].player;
    let character = w.dom.ref_property(player, "Character").expect("character");
    let root = rook_lua::character_root(&w.dom, player).expect("root");
    let head = w
        .dom
        .find_first_child(character, "Head", true)
        .expect("head");
    (root, head)
}

/// A pose names the root of what it moves: one of another member of the
/// client's character (its Head) would move the whole character by that
/// member's offset, past every check of the character's moves.
#[test]
fn a_pose_of_a_member_other_than_the_root_is_refused() {
    let mut game = Game::new(None).expect("sample loads");
    let mut client = join_full(&mut game, "a", "A");
    for _ in 0..10 {
        play(&mut game, "a", &mut client, Vec3::ZERO);
    }
    let (root, head) = character_parts(&game);
    assert!(game.owns(0, head), "the client simulates its Head");
    let before = server_position(&game, root);
    let far = server_position(&game, head) + Vec3::X * 10_000.0;
    game.binary(
        "a",
        &wire::encode_to_server(&[pose_of(head, far, Vec3::ZERO)]),
    );
    game.tick(STEP);
    assert!(server_position(&game, root).distance(before) < 1.0);
    // Nor does the engine take one.
    game.host.deliver(0, pose_of(head, far, Vec3::ZERO));
    assert!(server_position(&game, root).distance(before) < 1.0);
}

/// Falling speeds up only with the server's time: bunched poses can't
/// claim a fall faster than gravity gives, and a fall's speed never
/// widens how far the character may go across.
#[test]
fn falling_speeds_up_with_time_and_never_widens_a_walk() {
    let mut game = Game::new(None).expect("sample loads");
    let mut client = join_full(&mut game, "a", "A");
    for _ in 0..10 {
        play(&mut game, "a", &mut client, Vec3::ZERO);
    }
    let (root, _) = character_parts(&game);
    let here = server_position(&game, root);
    let falls: Vec<ToServer> = (1..=60)
        .map(|i| pose_of(root, here, -Vec3::Y * (150.0 * i as f32)))
        .collect();
    game.binary("a", &wire::encode_to_server(&falls));
    game.tick(STEP);
    let fall = {
        let w = game.host.server().runtime().world();
        w.dom
            .vector3_property(root, "AssemblyLinearVelocity")
            .expect("velocity")
    };
    assert!(fall.y >= -300.0, "{fall}");
    for i in 1..=10 {
        let at = here + Vec3::X * 140.0 * i as f32;
        game.binary(
            "a",
            &wire::encode_to_server(&[pose_of(root, at, -Vec3::Y * 9000.0)]),
        );
        game.tick(STEP);
    }
    let across = server_position(&game, root) - here;
    assert!(
        Vec3::new(across.x, 0.0, across.z).length() < 1.0,
        "{across}"
    );
    // A real fall is taken all the way down.
    let mut at = here;
    let mut v = 0.0;
    for _ in 0..120 {
        v -= 196.2 * STEP as f32;
        at.y += v * STEP as f32;
        game.binary(
            "a",
            &wire::encode_to_server(&[pose_of(root, at, Vec3::Y * v)]),
        );
        game.tick(STEP);
    }
    assert!(server_position(&game, root).distance(at) < 0.01);
}

/// The client's own character root, moved `by` in its own world (an
/// exploit, or a walk the server never heard of).
fn shove_own_root(client: &ClientHost, by: Vec3) {
    let mut w = client.client().runtime().world_mut();
    let mine =
        rook_lua::character_root(&w.dom, w.dom.local_player().expect("player")).expect("root");
    let cf = w.dom.cframe_property(mine, "CFrame").expect("cframe");
    let to = CFrame::from_position(cf.position + by);
    rook_physics::assembly::move_part(&mut w.dom, mine, to).expect("moves");
}

/// A character's poses after a gap (the network stalled) may use only
/// `PoseLimits::max_gap` of it: one as far as it walked in 10 s is
/// refused, the client is put back where the server has it, and walks on
/// from there.
#[test]
fn a_gap_in_poses_is_corrected_and_walking_goes_on() {
    let mut game = Game::new(None).expect("sample loads");
    let mut client = join_full(&mut game, "a", "A");
    for _ in 0..10 {
        play(&mut game, "a", &mut client, Vec3::ZERO);
    }
    let (root, _) = character_parts(&game);
    let kept = server_position(&game, root);
    for _ in 0..600 {
        game.tick(STEP);
    }
    // 10 s at its WalkSpeed of 16.
    shove_own_root(&client, Vec3::X * 160.0);
    play(&mut game, "a", &mut client, Vec3::ZERO);
    assert!(server_position(&game, root).distance(kept) < 1.0);
    for _ in 0..3 {
        play(&mut game, "a", &mut client, Vec3::ZERO);
    }
    let (mine, server) = roots(&game, 0, &client).expect("roots");
    assert!(mine.distance(server) < 1.0, "{mine} {server}");
    assert!(server.distance(kept) < 1.0, "{server} {kept}");
    // Walking on from there is taken.
    for _ in 0..30 {
        play(&mut game, "a", &mut client, Vec3::X);
    }
    let (mine, server) = roots(&game, 0, &client).expect("roots");
    assert!(server.x - kept.x > 10.0, "{server} {kept}");
    assert!(mine.distance(server) < 2.0, "{mine} {server}");
}

/// However long a client was silent, a pose doesn't teleport its
/// character.
#[test]
fn a_long_silence_buys_no_teleport() {
    let mut game = Game::new(None).expect("sample loads");
    let mut client = join_full(&mut game, "a", "A");
    for _ in 0..10 {
        play(&mut game, "a", &mut client, Vec3::ZERO);
    }
    let (root, _) = character_parts(&game);
    let kept = server_position(&game, root);
    for _ in 0..3600 {
        game.tick(STEP);
    }
    let far = kept + Vec3::X * 1000.0;
    game.binary(
        "a",
        &wire::encode_to_server(&[pose_of(root, far, Vec3::X * 16.0)]),
    );
    game.tick(STEP);
    assert!(server_position(&game, root).distance(kept) < 1.0);
    // What max_gap allows still goes.
    let near = kept + Vec3::X * 40.0;
    game.binary(
        "a",
        &wire::encode_to_server(&[pose_of(root, near, Vec3::X * 16.0)]),
    );
    game.tick(STEP);
    assert!(server_position(&game, root).distance(near) < 0.01);
}

/// A script's teleport of a client's character starts the next walk
/// there: the server's copy doesn't pass back through where it was.
#[test]
fn a_walk_after_a_teleport_starts_where_the_server_put_it() {
    let mut game = Game::new(None).expect("sample loads");
    let mut client = join_full(&mut game, "a", "A");
    for _ in 0..10 {
        play(&mut game, "a", &mut client, Vec3::ZERO);
    }
    let (root, _) = character_parts(&game);
    let here = server_position(&game, root);
    game.binary(
        "a",
        &wire::encode_to_server(&[pose_of(root, here, Vec3::ZERO)]),
    );
    game.tick(STEP);
    game.host
        .server()
        .run_extra_script(
            "game.Players:GetPlayers()[1].Character.HumanoidRootPart.CFrame = CFrame.new(500, 10, 0)",
        )
        .expect("script runs");
    let there = server_position(&game, root);
    game.binary(
        "a",
        &wire::encode_to_server(&[pose_of(root, there + Vec3::X, Vec3::ZERO)]),
    );
    game.walk(0.5);
    let halfway = server_position(&game, root);
    assert!(halfway.distance(there + Vec3::X * 0.5) < 0.01, "{halfway}");
    game.walk(1.0);
    assert!(server_position(&game, root).distance(there + Vec3::X) < 0.01);
}

/// An assembly given for its member near the character is judged by that
/// member too: one whose root is far from the character isn't given and
/// then taken back for a pose that didn't move it.
#[test]
fn an_extended_assembly_is_judged_by_its_nearest_member() {
    let mut game = Game::new(None).expect("sample loads");
    let mut client = join_full(&mut game, "a", "A");
    for _ in 0..10 {
        play(&mut game, "a", &mut client, Vec3::ZERO);
    }
    game.host
        .server()
        .run_extra_script(
            r#"local root = game.Players:GetPlayers()[1].Character.HumanoidRootPart
            local a = Instance.new("Part")
            a.Name = "LongRoot"
            a.RootPriority = 127
            a.Position = root.Position + Vector3.new(145, 5, 0)
            a.Parent = workspace
            local b = Instance.new("Part")
            b.Position = root.Position + Vector3.new(10, 5, 0)
            b.Parent = workspace
            local w = Instance.new("WeldConstraint")
            w.Part0 = a
            w.Part1 = b
            w.Parent = a"#,
        )
        .expect("script runs");
    for _ in 0..8 {
        game.tick(STEP);
    }
    let long = {
        let w = game.host.server().runtime().world();
        let ws = w.dom.find_service("Workspace").expect("workspace");
        w.dom
            .find_first_child(ws, "LongRoot", false)
            .expect("LongRoot")
    };
    let player = game.clients[0].player;
    assert_eq!(given_to(&game, long), Some(player));
    let at = server_position(&game, long);
    game.binary(
        "a",
        &wire::encode_to_server(&[pose_of(long, at, Vec3::ZERO)]),
    );
    assert_eq!(given_to(&game, long), Some(player));
}

fn server_velocity(game: &Game, part: InstanceId) -> Vec3 {
    let w = game.host.server().runtime().world();
    (w.dom.vector3_property(part, "AssemblyLinearVelocity")).expect("velocity")
}

/// A claimed fall speed must be one gravity could reach from the last in
/// the time spent: bunched poses each a little faster don't add up to a
/// fall no time paid for.
#[test]
fn a_fall_speed_costs_the_time_gravity_takes() {
    let mut game = Game::new(None).expect("sample loads");
    let mut client = join_full(&mut game, "a", "A");
    for _ in 0..10 {
        play(&mut game, "a", &mut client, Vec3::ZERO);
    }
    let (root, _) = character_parts(&game);
    let here = server_position(&game, root);
    game.binary(
        "a",
        &wire::encode_to_server(&[pose_of(root, here, Vec3::ZERO)]),
    );
    game.tick(STEP);
    let falls: Vec<ToServer> = (1..=30)
        .map(|i| pose_of(root, here, -Vec3::Y * (16.0 * i as f32)))
        .collect();
    game.binary("a", &wire::encode_to_server(&falls));
    game.tick(STEP);
    // At most as fast as it walks (16 × 1.5 + 16, free: down a slope),
    // then the 0.5 s spare and a step at 1.5 × gravity.
    let fall = server_velocity(&game, root);
    assert!(fall.y >= -(40.0 + 0.52 * 196.2 * 1.5), "{fall}");
}

/// Seated, a character moves with its seat; standing again, it may keep
/// that speed only briefly, as it falls off.
#[test]
fn a_seats_speed_falls_off_after_standing() {
    let mut game = Game::new(None).expect("sample loads");
    let mut client = join_full(&mut game, "a", "A");
    for _ in 0..10 {
        play(&mut game, "a", &mut client, Vec3::ZERO);
    }
    let (root, _) = character_parts(&game);
    let sit = |game: &mut Game, sit: bool| {
        game.host
            .server()
            .run_extra_script(&format!(
                "game.Players:GetPlayers()[1].Character.Humanoid.Sit = {sit}"
            ))
            .expect("script runs");
    };
    let fast = Vec3::X * 120.0;
    let mut at = server_position(&game, root);
    let mut take = |game: &mut Game, v: Vec3| {
        at += v * STEP as f32;
        game.binary("a", &wire::encode_to_server(&[pose_of(root, at, v)]));
        game.tick(STEP);
        server_position(game, root).distance(at) < 0.01
    };
    sit(&mut game, true);
    for _ in 0..10 {
        assert!(take(&mut game, fast), "seated, it goes as its seat does");
    }
    sit(&mut game, false);
    assert!(
        take(&mut game, Vec3::X * 115.0),
        "just off its seat, it coasts, slowing"
    );
    for _ in 0..60 {
        game.tick(STEP);
    }
    assert!(
        !take(&mut game, Vec3::X * 100.0),
        "a second later, it can't"
    );
    assert!(take(&mut game, Vec3::X * 16.0), "it walks on");
}

/// A character seated in a vehicle is posed by the vehicle's root (a
/// VehicleSeat that roots the assembly), as the server takes it; sitting
/// down and standing up refuse nothing.
#[test]
fn a_client_drives_a_vehicle_by_its_root() {
    let mut game = Game::new(None).expect("sample loads");
    let mut client = join_full(&mut game, "a", "A");
    for _ in 0..10 {
        play(&mut game, "a", &mut client, Vec3::ZERO);
    }
    game.host
        .server()
        .run_extra_script(
            r#"local c = game.Players:GetPlayers()[1].Character
            local seat = Instance.new("VehicleSeat")
            seat.Name = "Car"
            seat.RootPriority = 127
            seat.CFrame = c.HumanoidRootPart.CFrame * CFrame.new(0, -2, 0)
            seat.Parent = workspace
            local w = Instance.new("WeldConstraint")
            w.Name = "Ride"
            w.Part0 = seat
            w.Part1 = c.HumanoidRootPart
            w.Parent = seat
            c.Humanoid.Sit = true"#,
        )
        .expect("script runs");
    let car = {
        let w = game.host.server().runtime().world();
        let ws = w.dom.find_service("Workspace").expect("workspace");
        w.dom.find_first_child(ws, "Car", false).expect("car")
    };
    let start = server_position(&game, car);
    // Its client drives it: a script setting the seat's speed.
    let drive = |client: &ClientHost, v: Vec3| {
        let mut w = client.client().runtime().world_mut();
        let ws = w.dom.find_service("Workspace").expect("workspace");
        if let Some(seat) = w.dom.find_first_child(ws, "Car", false) {
            let _ =
                rook_physics::assembly::set_velocity(&mut w.dom, seat, "AssemblyLinearVelocity", v);
        }
    };
    for _ in 0..90 {
        drive(&client, Vec3::X * 20.0);
        play(&mut game, "a", &mut client, Vec3::ZERO);
    }
    assert_eq!(game.clients[0].refused_poses, 0);
    let driven = server_position(&game, car);
    assert!(driven.x - start.x > 20.0, "{start} {driven}");
    let (mine, server) = roots(&game, 0, &client).expect("roots");
    assert!(mine.distance(server) < 3.0, "{mine} {server}");
    // Off it, it walks on.
    game.host
        .server()
        .run_extra_script(
            r#"local c = game.Players:GetPlayers()[1].Character
            workspace.Car.Ride:Destroy()
            c.Humanoid.Sit = false"#,
        )
        .expect("script runs");
    for _ in 0..60 {
        play(&mut game, "a", &mut client, Vec3::Z);
    }
    assert_eq!(game.clients[0].refused_poses, 0);
    let (mine, server) = roots(&game, 0, &client).expect("roots");
    assert!(mine.distance(server) < 3.0, "{mine} {server}");
}

/// A jump into a ceiling under low gravity stops the character at once:
/// losing its upward speed (or turning it down) costs nothing, so its
/// poses aren't refused and it walks on; so too under high gravity.
#[test]
fn a_ceiling_stops_a_jump_at_any_gravity() {
    for gravity in [196.2, 60.0, 10.0, 0.0, 600.0] {
        let mut game = Game::new(None).expect("sample loads");
        let mut client = join_full(&mut game, "a", "A");
        for _ in 0..15 {
            play(&mut game, "a", &mut client, Vec3::ZERO);
        }
        game.host
            .server()
            .run_extra_script(&format!(
                r#"workspace.Gravity = {gravity}
                local p = Instance.new("Part")
                p.Name = "Ceiling"
                p.Size = Vector3.new(24, 1, 24)
                p.Position = Vector3.new(0, 11, 0)
                p.Anchored = true
                p.Parent = workspace"#
            ))
            .expect("script runs");
        for _ in 0..10 {
            play(&mut game, "a", &mut client, Vec3::ZERO);
        }
        client
            .client()
            .run_extra_script("game.Players.LocalPlayer.Character.Humanoid.Jump = true")
            .expect("jumps");
        let before = roots(&game, 0, &client).expect("roots").1;
        for i in 0..180 {
            let walk = if i >= 60 { Vec3::X } else { Vec3::ZERO };
            play(&mut game, "a", &mut client, walk);
        }
        let refused = game.clients[0].refused_poses;
        assert!(refused <= 2, "gravity {gravity}: {refused} refused");
        let (mine, server) = roots(&game, 0, &client).expect("roots");
        assert!(
            mine.distance(server) < 3.0,
            "gravity {gravity}: {mine} {server}"
        );
        assert!(
            server.x - before.x > 10.0,
            "gravity {gravity}: {before} {server}"
        );
    }
}

/// Farthest a character with the defaults (WalkSpeed 16, JumpPower 50)
/// may get in `t` seconds of server time under `gravity`, across and
/// down: its speeds (× 1.5 + 16) over `t` and the 0.5 s of latency a
/// pose may spend at once (and a tick), gravity's pull on top, and the
/// slack from where the server put it.
fn reach(gravity: f32, t: f32) -> (f32, f32) {
    let t = t + 0.5 + 2.0 * STEP as f32;
    let (walking, jumping) = (16.0 * 1.5 + 16.0, 50.0 * 1.5 + 16.0);
    let across = walking * t + 4.0;
    let down = (f32::max(walking, jumping) + 16.0) * t + 0.75 * gravity * t * t + 4.0;
    (across, down)
}

/// A joined client standing still under `gravity`, with its character.
fn standing(gravity: f32) -> (Game, InstanceId) {
    let mut game = Game::new(None).expect("sample loads");
    let mut client = join_full(&mut game, "a", "A");
    for _ in 0..15 {
        play(&mut game, "a", &mut client, Vec3::ZERO);
    }
    let (root, _) = character_parts(&game);
    game.host
        .server()
        .run_extra_script(&format!("workspace.Gravity = {gravity}"))
        .expect("script runs");
    game.tick(STEP * 2.0);
    (game, root)
}

/// Poses `delta` from where the server has the character, each 30 Hz
/// tick for `steps` (each followed, with `refused`, by one the server
/// refuses): how far the server's copy got.
fn burst(gravity: f32, delta: Vec3, refused: bool, steps: usize) -> Vec3 {
    let (mut game, root) = standing(gravity);
    let start = server_position(&game, root);
    for _ in 0..steps {
        let at = server_position(&game, root);
        let mut poses = vec![pose_of(root, at + delta, Vec3::ZERO)];
        if refused {
            poses.push(pose_of(root, at, Vec3::X * 500.0));
        }
        assert!(game.binary("a", &wire::encode_to_server(&poses)).is_empty());
        game.tick(STEP * 2.0);
    }
    server_position(&game, root) - start
}

/// A refused pose changes nothing about the walk it was refused from: a
/// pose taken but not yet walked to isn't taken for a server's move when
/// it is (which judged the next from scratch, with time to spare again).
#[test]
fn refused_poses_buy_no_distance() {
    for gravity in [196.2, 0.0] {
        for refused in [false, true] {
            let t = 30.0 * 2.0 * STEP as f32;
            let (across, down) = reach(gravity, t);
            let moved = burst(gravity, Vec3::X * 19.0, refused, 30);
            assert!(
                moved.x <= across,
                "g {gravity} {refused}: {moved} > {across}"
            );
            let moved = burst(gravity, -Vec3::Y * 19.0, refused, 30);
            assert!(-moved.y <= down, "g {gravity} {refused}: {moved} > {down}");
        }
    }
}

/// Gravity near zero speeds a fall as little as none does: the time to
/// drop is worked out without cancelling.
#[test]
fn slight_gravity_buys_no_fall() {
    for gravity in [0.0, 1e-6, 1e-4, 1e-2, 10.0, 196.2] {
        let t = 30.0 * 2.0 * STEP as f32;
        let (_, down) = reach(gravity, t);
        let moved = burst(gravity, -Vec3::Y * 10.0, false, 30);
        assert!(-moved.y <= down, "g {gravity}: {moved} > {down}");
    }
}

/// Whatever a client sends (near and far poses, wild speeds, taken or
/// refused, bunched or spread out), the server's copy of its character
/// gets no farther than its speeds allow over the time.
#[test]
fn no_sequence_of_poses_outruns_the_limits() {
    let mut seed: u64 = 0x2545_f491_4f6c_dd1d;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed >> 11) as f32 / (1u64 << 53) as f32
    };
    for round in 0..9 {
        let gravity = [0.0, 1e-4, 196.2][round % 3];
        // Each round pushes one way, as an exploit would.
        let way = [Vec3::X, -Vec3::Y, Vec3::new(1.0, -1.0, 1.0).normalize()][round / 3];
        let (mut game, root) = standing(gravity);
        let start = server_position(&game, root);
        let began = game.host.server().now();
        let ticks = 60;
        for _ in 0..ticks {
            let at = server_position(&game, root);
            let n = 1 + (next() * 4.0) as usize;
            let poses: Vec<ToServer> = (0..n)
                .map(|_| {
                    let size = [0.5, 3.0, 20.0, 200.0][(next() * 4.0) as usize % 4];
                    let d = way * size * next()
                        + Vec3::new(next() - 0.5, next() - 0.5, next() - 0.5) * size * 0.1;
                    let speed = [0.0, 16.0, 90.0, 400.0][(next() * 4.0) as usize % 4];
                    let v = Vec3::new(next() - 0.5, next() - 0.5, next() - 0.5) * speed;
                    pose_of(root, at + d, v)
                })
                .collect();
            game.binary("a", &wire::encode_to_server(&poses));
            if next() < 0.7 {
                game.tick(STEP * 2.0);
            }
        }
        let moved = server_position(&game, root) - start;
        let elapsed = (game.host.server().now() - began) as f32;
        let (across, down) = reach(gravity, elapsed);
        let flat = Vec3::new(moved.x, 0.0, moved.z).length();
        assert!(flat <= across, "round {round}: {moved} across > {across}");
        assert!(-moved.y <= down, "round {round}: {moved} down > {down}");
        let up = (50.0 * 1.5 + 16.0) * (elapsed + 0.5 + 2.0 * STEP as f32) + 4.0;
        assert!(moved.y <= up, "round {round}: {moved} up > {up}");
    }
}
