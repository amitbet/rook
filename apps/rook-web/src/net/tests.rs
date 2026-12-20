//! The wire link against the hosted server's own game
//! (`rook_dynapp::game::Game`), with the socket replaced by queues: two
//! page clients join, walk, chat and see each other, as in the browser.

use std::cell::RefCell;
use std::rc::Rc;

use rook_dynapp::game::{Frame, Game, Out};
use rook_engine::InputEvent;

use super::*;
use crate::play::Play;

/// What a client's socket sent and the test hasn't given the server yet.
#[derive(Debug)]
enum Up {
    Text(String),
    Binary(Vec<u8>),
}

struct Client {
    conn: &'static str,
    inbound: Inbound,
    ups: Rc<RefCell<Vec<Up>>>,
    play: Option<Play>,
    events: Vec<Event>,
}

/// The pieces `frame` would come in if it were larger than a WebSocket
/// message may be (`wire::split`'s format), here two of them.
fn pieces(frame: &[u8]) -> Vec<Vec<u8>> {
    let half = frame.len() / 2;
    [(0, &frame[..half]), (1, &frame[half..])]
        .into_iter()
        .map(|(last, body)| {
            let mut piece = vec![wire::VERSION, 4, last];
            piece.extend_from_slice(body);
            piece
        })
        .collect()
}

struct World {
    game: Game,
    clients: Vec<Client>,
    /// Split binary frames for this connection into pieces (the Joined).
    split_for: Option<&'static str>,
}

impl World {
    fn new() -> Self {
        crate::platform::install();
        Self {
            game: Game::new(None).expect("the server's game starts"),
            clients: Vec::new(),
            split_for: None,
        }
    }

    fn route(&self, out: Vec<Out>) {
        for o in out {
            let Some(client) = self.clients.iter().find(|c| c.conn == o.conn) else {
                continue;
            };
            let mut inbound = client.inbound.borrow_mut();
            match o.frame {
                Frame::Text(t) => inbound.push_back(Message::Text(t)),
                Frame::Binary(b) if self.split_for == Some(client.conn) => {
                    inbound.extend(pieces(&b).into_iter().map(Message::Binary));
                }
                Frame::Binary(b) => inbound.push_back(Message::Binary(b)),
            }
        }
    }

    /// What clients sent reaches the server.
    fn carry_up(&mut self) {
        for i in 0..self.clients.len() {
            let conn = self.clients[i].conn;
            let ups: Vec<Up> = self.clients[i].ups.borrow_mut().drain(..).collect();
            for up in ups {
                let out = match up {
                    Up::Text(t) => self.game.message(conn, &t),
                    Up::Binary(b) => self.game.binary(conn, &b),
                };
                self.route(out);
            }
        }
    }

    fn join(&mut self, conn: &'static str, name: &str) -> usize {
        self.game.open(conn);
        let inbound = Inbound::default();
        let ups = Rc::new(RefCell::new(Vec::new()));
        let (texts, frames) = (ups.clone(), ups.clone());
        let joining = Joining::start(
            inbound.clone(),
            move |t: &str| texts.borrow_mut().push(Up::Text(t.to_owned())),
            Box::new(move |b| frames.borrow_mut().push(Up::Binary(b))),
            name,
        );
        self.clients.push(Client {
            conn,
            inbound,
            ups,
            play: None,
            events: Vec::new(),
        });
        self.carry_up();
        let index = self.clients.len() - 1;
        match joining.poll() {
            JoinState::Joined(link, joined) => {
                let mut play =
                    crate::play_remote(link, &joined, &crate::options()).expect("client starts");
                play.set_viewport(1280, 720);
                self.clients[index].play = Some(play);
            }
            other => panic!("{conn} didn't join: {other:?}"),
        }
        index
    }

    /// `seconds` of play: the server ticks at 30 Hz, the clients draw at
    /// 60 Hz.
    fn run(&mut self, seconds: f64) {
        let frames = (seconds * 60.0).round() as usize;
        for frame in 0..frames {
            if frame % 2 == 0 {
                let out = self.game.tick(1.0 / 30.0);
                self.route(out);
            }
            for client in &mut self.clients {
                if let Some(play) = &mut client.play {
                    play.advance(1.0 / 60.0);
                    client.events.extend(play.take_events());
                }
            }
            self.carry_up();
        }
    }

    fn play(&mut self, index: usize) -> &mut Play {
        self.clients[index].play.as_mut().expect("joined")
    }
}

/// Two page clients join the hosted server's game (one `Joined` in
/// pieces), each sees the other's character, Ann walks with W and Bob
/// sees her go, and chat and presence come through.
#[test]
fn two_clients_play_together() {
    let mut world = World::new();
    let ann = world.join("a", "Ann");
    world.split_for = Some("b");
    let bob = world.join("b", "Bob");
    world.split_for = None;
    world.run(3.0);

    let start = world
        .play(bob)
        .character_position_of("Ann")
        .expect("Bob sees Ann");
    assert!(
        world.play(ann).character_position_of("Bob").is_some(),
        "Ann sees Bob"
    );
    let own = world
        .play(ann)
        .character_position()
        .expect("Ann's character");
    world.play(ann).input(InputEvent::Key {
        code: "W".into(),
        down: true,
    });
    world.run(1.5);
    let moved = world
        .play(ann)
        .character_position()
        .expect("Ann's character");
    assert!(moved.distance(own) > 5.0, "Ann walked: {own} -> {moved}");
    let seen = world
        .play(bob)
        .character_position_of("Ann")
        .expect("Bob sees Ann");
    assert!(
        seen.distance(start) > 5.0 && seen.distance(moved) < 3.0,
        "Bob sees Ann walk: {start} -> {seen}, she's at {moved}"
    );

    // Chat goes to everyone, and Ann heard Bob join.
    let chat = chat_message("hello");
    world.clients[ann].ups.borrow_mut().push(Up::Text(chat));
    world.run(0.1);
    let heard = |c: &Client, e: &Event| c.events.contains(e);
    let hello = Event::Chat {
        from: "Ann".into(),
        text: "hello".into(),
    };
    assert!(
        heard(&world.clients[bob], &hello),
        "{:?}",
        world.clients[bob].events
    );
    assert!(heard(
        &world.clients[ann],
        &Event::Presence {
            name: "Bob".into(),
            joined: true
        }
    ));

    let traffic = world.play(ann).traffic().expect("a wire link counts");
    assert!(traffic.down > 0 && traffic.up > 0, "{traffic:?}");
}

/// A server that speaks another wire version refuses with an error,
/// which fails the join; a close while joining does too.
#[test]
fn a_refused_join_fails() {
    let inbound = Inbound::default();
    let joining = Joining::start(inbound.clone(), |_| {}, Box::new(|_| {}), "Ann");
    let refusal = json!({"t": "error", "message": "wire 2 needed"}).to_string();
    inbound.borrow_mut().push_back(Message::Text(refusal));
    assert!(matches!(
        joining.poll(),
        JoinState::Failed(Event::Error(why)) if why == "wire 2 needed"
    ));

    let inbound = Inbound::default();
    let joining = Joining::start(inbound.clone(), |_| {}, Box::new(|_| {}), "Ann");
    inbound.borrow_mut().push_back(Message::Closed {
        code: 1006,
        reason: String::new(),
    });
    assert!(matches!(
        joining.poll(),
        JoinState::Failed(Event::Closed { code: 1006, .. })
    ));
}

#[test]
fn which_closes_rejoin() {
    assert!(rejoins(WORLD_REPLACED) && rejoins(SEND_FAILED) && rejoins(POLICY));
    assert!(!rejoins(1000) && !rejoins(1006));
    let join: Json = serde_json::from_str(&join_message("Ann")).expect("JSON");
    assert_eq!(join["client"], "rook");
    assert_eq!(join["wire"], wire::VERSION);
    assert_eq!(join["db"].as_str().map(str::len), Some(16));
}
