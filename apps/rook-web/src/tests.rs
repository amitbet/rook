//! The page's game without the page: the sample world in Play mode over
//! the local link, natively.

use rook_engine::InputEvent;

use super::*;

fn started() -> Play {
    platform::install();
    let mut play = play_sample(&options()).expect("the sample world starts");
    play.set_viewport(1280, 720);
    play
}

fn run(play: &mut Play, seconds: f64) {
    let frames = (seconds / link::STEP).round() as usize;
    for _ in 0..frames {
        play.advance(link::STEP);
    }
}

fn key(play: &mut Play, code: &str, down: bool) {
    play.input(InputEvent::Key {
        code: code.to_owned(),
        down,
    });
}

/// The server's script and the page's LocalScript both print, the
/// character spawns on the client, and holding W walks it forward
/// (away from the camera, which starts behind it looking along -Z).
#[test]
fn walks_with_w() {
    let mut play = started();
    run(&mut play, 2.0);
    let logs: Vec<_> = play.take_logs();
    let said = |side: &str, text: &str| {
        logs.iter()
            .any(|(s, e)| *s == side && e.message.contains(text))
    };
    assert!(said("Server", "Rook sample world ready"), "{logs:?}");
    assert!(said("Client", "LocalScript running"), "{logs:?}");
    let before = play.character_position().expect("a character");
    assert!(
        play.camera().focus.is_some(),
        "the controls drive the camera"
    );

    key(&mut play, "W", true);
    run(&mut play, 1.0);
    key(&mut play, "W", false);
    let after = play.character_position().expect("a character");
    let moved = after - before;
    assert!(moved.z < -5.0, "walked {moved:?}");
    assert!(moved.x.abs() < 1.0, "walked {moved:?}");

    // The server sees the client's pose.
    let server = play.local_server().expect("in the page");
    let w = server.runtime().world();
    let dom = &w.dom;
    let player = dom
        .find_service("Players")
        .and_then(|p| dom.children(p).first().copied());
    let root = player
        .and_then(|p| dom.ref_property(p, "Character"))
        .and_then(|c| dom.find_first_child(c, "HumanoidRootPart", false))
        .and_then(|r| dom.cframe_property(r, "CFrame"))
        .expect("the server's character");
    assert!(
        (root.position - after).length() < 2.0,
        "{root:?} vs {after:?}"
    );
}

/// At 10 frames a second, and with frames longer than the most one may
/// stand for, the local server's clock keeps with the client's: both drop
/// the same time, and the fraction of a step left over is kept.
#[test]
fn clocks_keep_together_under_load() {
    let mut play = started();
    for dt in [0.1, 0.37, 0.023, 0.1, 0.05] {
        for _ in 0..20 {
            play.advance(dt);
        }
        let client = play.view().now();
        let server = play.local_server().expect("in the page").now();
        assert!(
            (client - server).abs() < link::STEP,
            "dt {dt}: client {client}, server {server}"
        );
    }
}

/// The page's frame keeps to the content loader's budget: sounds load in
/// the background rather than every queued file in one frame.
#[test]
fn sounds_load_in_the_background() {
    assert!(!crate::options().wait_for_sounds);
}
