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
                Frame::Text(t) => {
                    inbound.deliver(Message::Text(t));
                }
                Frame::Binary(b) if self.split_for == Some(client.conn) => {
                    for piece in pieces(&b) {
                        inbound.deliver(Message::Binary(piece));
                    }
                }
                Frame::Binary(b) => {
                    inbound.deliver(Message::Binary(b));
                }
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
    let up_before = world.play(ann).traffic().expect("a wire link counts").up;
    world.play(ann).input(InputEvent::Key {
        code: "W".into(),
        down: true,
    });
    world.run(1.5);
    let up = world.play(ann).traffic().expect("a wire link counts").up - up_before;
    eprintln!("UP while walking: {:.0} B/s", up as f64 / 1.5);
    // One frame a server tick (30 Hz), each the newest pose: about 80
    // bytes, so under 2 KB/s (a pose every client step was 2.5 KB/s here).
    assert!((up as f64 / 1.5) < 2000.0, "{up} bytes up in 1.5 s");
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
    inbound.borrow_mut().deliver(Message::Text(refusal));
    assert!(matches!(
        joining.poll(),
        JoinState::Failed(Event::Error(why)) if why == "wire 2 needed"
    ));

    let inbound = Inbound::default();
    let joining = Joining::start(inbound.clone(), |_| {}, Box::new(|_| {}), "Ann");
    inbound.borrow_mut().deliver(Message::Closed {
        code: 1006,
        reason: String::new(),
    });
    assert!(matches!(
        joining.poll(),
        JoinState::Failed(Event::Closed { code: 1006, .. })
    ));
}

/// Of a part's poses only the newest goes up; everything else keeps its
/// order.
#[test]
fn poses_coalesce() {
    use rook_engine::session::host::ToServer;
    let mut dom = rook_dom::Dom::new();
    let (a, b) = (
        dom.create_by_name("Part").expect("part"),
        dom.create_by_name("Part").expect("part"),
    );
    let pose = |part, x: f32| ToServer::Pose {
        part,
        cframe: rook_types::CFrame {
            position: glam::Vec3::new(x, 0.0, 0.0),
            ..rook_types::CFrame::IDENTITY
        },
        linear: glam::Vec3::ZERO,
        angular: glam::Vec3::ZERO,
    };
    let click = ToServer::Click {
        detector: b,
        event: "MouseClick",
    };
    let mut outbox = vec![pose(a, 1.0), pose(b, 1.0), click.clone(), pose(a, 2.0)];
    coalesce(&mut outbox);
    assert_eq!(outbox, vec![pose(b, 1.0), click, pose(a, 2.0)]);
}

/// A server from before full clients welcomes the join as a viewer's
/// (no `wire`) and streams viewer frames: joining fails with a status
/// that says to update the server, without reading those frames.
#[test]
fn a_server_too_old_for_full_clients_fails_clearly() {
    let inbound = Inbound::default();
    let joining = Joining::start(inbound.clone(), |_| {}, Box::new(|_| {}), "Ann");
    let welcome = json!({"t":"welcome","you":1,"name":"Ann","step":1.0/60.0,"input":true});
    inbound
        .borrow_mut()
        .deliver(Message::Text(welcome.to_string()));
    inbound
        .borrow_mut()
        .deliver(Message::Binary(vec![1, 0, 0, 0]));
    match joining.poll() {
        JoinState::Failed(Event::Incompatible(why)) => assert_eq!(why, TOO_OLD),
        other => panic!("{other:?}"),
    }
    assert!(!rejoins(1000));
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

/// Everything queued, oldest first.
fn drain(queue: &mut Queue) -> Vec<Message> {
    std::iter::from_fn(|| queue.pop_front()).collect()
}

fn closed(code: u16, reason: &str) -> Message {
    Message::Closed {
        code,
        reason: reason.into(),
    }
}

#[test]
fn messages_keep_their_order_around_one_read_later() {
    let mut queue = Queue::default();
    queue.deliver(Message::Text("a".into()));
    let blob = queue.hold(1).expect("room");
    queue.deliver(Message::Text("c".into()));
    let later = queue.hold(1).expect("room");
    queue.deliver(Message::Text("e".into()));
    assert_eq!(
        drain(&mut queue),
        [Message::Text("a".into())],
        "what follows a Blob waits"
    );
    queue.fill(later, Some(Message::Binary(vec![4])));
    assert!(queue.pop_front().is_none());
    queue.fill(blob, Some(Message::Binary(vec![2])));
    assert_eq!(
        drain(&mut queue),
        [
            Message::Binary(vec![2]),
            Message::Text("c".into()),
            Message::Binary(vec![4]),
            Message::Text("e".into()),
        ]
    );
    assert_eq!((queue.len(), queue.bytes()), (0, 0));
    queue.deliver(closed(1000, ""));
    queue.deliver(Message::Text("late".into()));
    assert_eq!(
        drain(&mut queue),
        [closed(1000, "")],
        "nothing queues after the close"
    );
}

/// A Blob that couldn't be read (or took too long, which the socket
/// reports the same way) fails the session: the next update isn't
/// applied over the gap.
#[test]
fn an_unreadable_message_fails_the_session() {
    let mut queue = Queue::default();
    let blob = queue.hold(10).expect("room");
    queue.deliver(Message::Binary(vec![1; 10]));
    assert_eq!(queue.fill(blob, None), Arrived::Failed);
    assert_eq!(drain(&mut queue), [closed(SEND_FAILED, UNREADABLE)]);
    assert!(rejoins(SEND_FAILED));
    // The read finishing later changes nothing.
    assert_eq!(
        queue.fill(blob, Some(Message::Binary(vec![0]))),
        Arrived::Kept
    );
    assert!(queue.is_empty());
}

/// A close doesn't wait for reads still pending: it's delivered after
/// what was ready before them.
#[test]
fn a_close_does_not_wait_for_pending_reads() {
    let mut queue = Queue::default();
    queue.joined();
    queue.deliver(Message::Text("a".into()));
    let stalled = queue.hold(100).expect("room");
    queue.deliver(Message::Text("b".into()));
    queue.deliver(closed(WORLD_REPLACED, "new place"));
    assert_eq!(
        drain(&mut queue),
        [
            Message::Text("a".into()),
            closed(WORLD_REPLACED, "new place")
        ]
    );
    assert_eq!(queue.bytes(), 0);
    assert_eq!(
        queue.fill(stalled, Some(Message::Binary(vec![1]))),
        Arrived::Kept
    );
    assert!(queue.is_empty());
}

/// Messages being read count against the limits from when they arrive:
/// a stalled read and enough after it fail the session.
#[test]
fn a_stalled_read_counts_against_the_limits() {
    let mut queue = Queue::default();
    queue.joined();
    let _stalled = queue.hold(64).expect("room");
    for _ in 1..MAX_QUEUED_MESSAGES {
        assert_eq!(queue.deliver(Message::Binary(vec![0; 8])), Arrived::Kept);
    }
    assert_eq!(queue.deliver(Message::Binary(vec![0; 8])), Arrived::Failed);
    assert_eq!(drain(&mut queue), [closed(POLICY, FELL_BEHIND)]);

    // A Blob's size is reserved before it's read.
    let mut queue = Queue::default();
    queue.joined();
    queue.deliver(Message::Binary(vec![0; MAX_QUEUED_BYTES - 10]));
    assert_eq!(queue.hold(11), None);
    assert_eq!(drain(&mut queue), [closed(POLICY, FELL_BEHIND)]);
}

/// The steady cap is far below the allowance for joining, which takes a
/// whole `Joined`; bytes are counted as messages come and go.
#[test]
fn an_unread_queue_closes_the_session_to_join_again() {
    let mut queue = Queue::default();
    let piece = wire::MAX_PIECE;
    let pieces = MAX_QUEUED_BYTES / piece + 4;
    for _ in 0..pieces {
        assert_eq!(
            queue.deliver(Message::Binary(vec![0; piece])),
            Arrived::Kept,
            "joining"
        );
    }
    drain(&mut queue);
    queue.joined();
    for _ in 0..MAX_QUEUED_BYTES / piece {
        assert_eq!(
            queue.deliver(Message::Binary(vec![0; piece])),
            Arrived::Kept
        );
    }
    // Reading some makes room again.
    queue.pop_front();
    assert_eq!(
        queue.deliver(Message::Binary(vec![0; piece])),
        Arrived::Kept
    );
    assert_eq!(
        queue.deliver(Message::Binary(vec![0; piece])),
        Arrived::Failed
    );
    assert_eq!(drain(&mut queue), [closed(POLICY, FELL_BEHIND)]);
    assert!(rejoins(POLICY));
    const { assert!(MAX_JOINING_BYTES > MAX_QUEUED_BYTES * 8) };
}

/// A backlog is applied a few MiB a frame, not all in one.
#[test]
fn a_backlog_is_applied_over_several_pumps() {
    let inbound = Inbound::default();
    inbound.borrow_mut().joined();
    let mut link = WireLink {
        inbound: inbound.clone(),
        sink: Box::new(|_| {}),
        joiner: Reassembler::new(MAX_FRAME_BYTES),
        outbox: Vec::new(),
        unsent: 0.0,
        events: Vec::new(),
        traffic: Traffic::default(),
    };
    // Text the page doesn't show, 5 MiB of it.
    let line = "x".repeat(256 << 10);
    for _ in 0..20 {
        inbound.borrow_mut().deliver(Message::Text(line.clone()));
    }
    let mut inbox = Vec::new();
    let mut pumps = 0;
    while !inbound.borrow().is_empty() {
        let before = inbound.borrow().bytes();
        link.pump(0.0, &mut inbox);
        assert!(before - inbound.borrow().bytes() <= PUMP_BYTES);
        pumps += 1;
    }
    assert_eq!(pumps, 3);
    assert_eq!(link.traffic.down, 5 << 20);

    // Messages that don't divide the bound evenly: a call stops before
    // the one that would pass it.
    let line = "x".repeat(900 << 10);
    for _ in 0..5 {
        inbound.borrow_mut().deliver(Message::Text(line.clone()));
    }
    let before = inbound.borrow().bytes();
    link.pump(0.0, &mut inbox);
    assert_eq!(before - inbound.borrow().bytes(), 2 * (900 << 10));
    while !inbound.borrow().is_empty() {
        link.pump(0.0, &mut inbox);
    }

    // One larger than the bound goes alone.
    inbound
        .borrow_mut()
        .deliver(Message::Text("x".repeat(PUMP_BYTES + 1)));
    inbound.borrow_mut().deliver(Message::Text("y".into()));
    link.pump(0.0, &mut inbox);
    assert_eq!(inbound.borrow().len(), 1);
}

/// What queued while joining, under the larger allowance, counts against
/// the steady cap as soon as the session joins: over it, it fails then.
#[test]
fn the_steady_cap_applies_once_joined() {
    let mut queue = Queue::default();
    let piece = wire::MAX_PIECE;
    for _ in 0..MAX_QUEUED_BYTES / piece + 2 {
        assert_eq!(
            queue.deliver(Message::Binary(vec![0; piece])),
            Arrived::Kept
        );
    }
    assert!(queue.bytes() > MAX_QUEUED_BYTES);
    assert_eq!(queue.joined(), Arrived::Failed);
    assert_eq!(drain(&mut queue), [closed(POLICY, FELL_BEHIND)]);

    let mut queue = Queue::default();
    queue.deliver(Message::Binary(vec![0; MAX_QUEUED_BYTES]));
    assert_eq!(queue.joined(), Arrived::Kept, "at the cap still fits");
    assert_eq!(queue.deliver(Message::Binary(vec![0])), Arrived::Failed);
}

/// A close before the session joined frees what was queued (most of a
/// large `Joined`, say) at once: only the close is kept, and joining
/// fails on it, letting go of the pieces it joined so far.
#[test]
fn a_close_before_joining_frees_the_queue() {
    let inbound = Inbound::default();
    let joining = Joining::start(inbound.clone(), |_| {}, Box::new(|_| {}), "Ann");
    let welcome = json!({"t": "welcome", "you": 1, "wire": wire::VERSION});
    inbound
        .borrow_mut()
        .deliver(Message::Text(welcome.to_string()));
    let piece = |last: u8| {
        let mut piece = vec![wire::VERSION, 4, last];
        piece.resize(wire::MAX_PIECE, 0);
        Message::Binary(piece)
    };
    for _ in 0..30 {
        inbound.borrow_mut().deliver(piece(0));
    }
    // Joining reads some pieces, then the socket closes with more queued.
    let JoinState::Waiting(joining) = joining.poll() else {
        panic!("joining waits for the last piece");
    };
    for _ in 0..30 {
        inbound.borrow_mut().deliver(piece(0));
    }
    assert!(inbound.borrow().bytes() > 25 << 20);
    inbound.borrow_mut().deliver(closed(1006, "gone"));
    assert_eq!((inbound.borrow().len(), inbound.borrow().bytes()), (1, 4));
    assert!(matches!(
        joining.poll(),
        JoinState::Failed(Event::Closed { code: 1006, .. })
    ));
    assert!(inbound.borrow().is_empty());

    // Once joined, what came before a close is still read first.
    let mut queue = Queue::default();
    queue.joined();
    queue.deliver(Message::Text("a".into()));
    queue.deliver(closed(1000, ""));
    assert_eq!(
        drain(&mut queue),
        [Message::Text("a".into()), closed(1000, "")]
    );
}
