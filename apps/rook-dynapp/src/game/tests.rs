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
