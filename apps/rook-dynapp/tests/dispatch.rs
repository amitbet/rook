//! The DynApp dispatch path natively: an open WebSocket loads the world.

use std::cell::RefCell;
use std::rc::Rc;

use rook_dynapp::RookServer;

#[test]
fn ws_open_loads_the_world() {
    let ops = Rc::new(RefCell::new(Vec::new()));
    let seen = ops.clone();
    dynapp_wasmserver::host::set_test_host(move |op, _args| {
        seen.borrow_mut().push(op.to_owned());
        br#"{"result":null}"#.to_vec()
    });
    let out = dynapp_wasmserver::dispatch_with(
        || Box::new(RookServer::default()),
        br#"{"kind":"ws","input":{"event":"open","connId":"c1"}}"#,
    );
    let out: serde_json::Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(out["result"]["accept"], true, "{out}");
    assert!(ops.borrow().iter().any(|o| o == "blobs.get"));
}
