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
    assert_eq!(game.vet(0, pose(hidden, 0.0)), None);
    assert_eq!(game.vet(0, pose(ws, f32::NAN)), None);
    assert_eq!(game.vet(0, pose(ws, 1e9)), None);
    assert!(game.vet(0, pose(ws, 5.0)).is_some());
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
fn a_full_client_walks_every_assembly_it_moves() {
    let mut game = Game::new(None).expect("sample loads");
    let _client = join_full(&mut game, "a", "A");
    let parts: Vec<InstanceId> = {
        let w = game.host.server().runtime().world();
        let ws = w.dom.find_service("Workspace").expect("workspace");
        let stack = w.dom.find_first_child(ws, "Stack", false).expect("stack");
        w.dom.children(stack)[..2].to_vec()
    };
    let poses: Vec<_> = (parts.iter().enumerate())
        .map(|(i, &part)| ToServer::Pose {
            part,
            cframe: CFrame::from_position(Vec3::new(i as f32 * 10.0, 20.0, 0.0)),
            linear: Vec3::ZERO,
            angular: Vec3::ZERO,
        })
        .collect();
    assert!(game.binary("a", &wire::encode_to_server(&poses)).is_empty());
    let walked: Vec<_> = game.clients[0].walks.iter().map(|w| w.part).collect();
    assert_eq!(walked, parts, "one walk per part");
    game.tick(STEP);
    assert!(game.clients[0].walks.iter().all(|w| w.pending.is_none()));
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
