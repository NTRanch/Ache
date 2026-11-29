//! T0 host-side evidence for G2 and G4: the panel's client, the
//! in-process transport, and ache's own session path (era guard → rmcp
//! → dispatch_call → decide()), all in one process. Construction-class
//! on the host; the gates themselves require the same path inside the
//! APK on the emulator.

use std::sync::mpsc::Receiver;
use std::time::Duration;

use ache_companion_android::connector;
use ache_companion_panel::mcp::{McpHandle, Reply};
use serde_json::{json, Value};

/// ache's served tool set at 6893129 (`server::TOOL_NAMES`), in order.
const TOOL_NAMES: [&str; 16] = [
    "lovense_status",
    "lovense_toys",
    "lovense_arm",
    "lovense_disarm",
    "lovense_function",
    "lovense_pattern",
    "lovense_preset",
    "lovense_stop",
    "ache_devices",
    "ache_device",
    "ache_score_start",
    "ache_pairing",
    "ache_program_load",
    "ache_program_run",
    "ache_program_stop",
    "ache_program_event",
];

fn wait(rx: Receiver<Reply>) -> Reply {
    rx.recv_timeout(Duration::from_secs(15))
        .expect("reply within 15 s")
}

/// One raw JSON-RPC exchange over an in-process pipe.
fn rpc(pipe: &ache_companion_panel::mcp::Pipe, id: u64, method: &str, params: Value) -> Value {
    let frame = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
    pipe.to_server
        .send(frame.to_string())
        .expect("session open");
    loop {
        let line = pipe
            .from_server
            .recv_timeout(Duration::from_secs(10))
            .expect("answer within 10 s");
        let v: Value = serde_json::from_str(&line).expect("server speaks JSON");
        if v["id"] == id {
            return v;
        }
    }
}

fn meta() -> Value {
    json!({"io.modelcontextprotocol/protocolVersion": "2026-07-28",
           "io.modelcontextprotocol/clientCapabilities": {}})
}

#[test]
fn g2_tools_list_over_the_in_process_pipe_is_the_served_set() {
    let pipe = connector(None)().expect("session opens");
    let d = rpc(&pipe, 1, "server/discover", json!({"_meta": meta()}));
    assert!(d.get("result").is_some(), "discover answered: {d}");
    let l = rpc(&pipe, 2, "tools/list", json!({"_meta": meta()}));
    let names: Vec<&str> = l["result"]["tools"]
        .as_array()
        .expect("tools array")
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, TOOL_NAMES);
}

#[test]
fn g2_control_the_era_guard_runs_in_process_too() {
    // marker that the guard (not a bypass) fronts the in-process session:
    // a legacy `initialize` gets the guard's typed era refusal, -32022.
    let pipe = connector(None)().expect("session opens");
    let r = rpc(
        &pipe,
        7,
        "initialize",
        json!({"protocolVersion": "2025-06-18"}),
    );
    assert_eq!(r["error"]["code"], -32022, "{r}");
}

#[test]
fn g2_status_names_the_mock_transport() {
    let h = McpHandle::spawn(connector(None));
    match wait(h.call("lovense_status", json!({}))) {
        Reply::Data(v) => {
            assert_eq!(v["transport"], "mock");
            assert_eq!(v["armed"], false, "master is off by default");
        }
        other => panic!("expected data, got {other:?}"),
    }
}

#[test]
fn g4_planted_over_ceiling_request_is_refused_by_decide() {
    // The G4 adversarial case under the Owner ruling 2026-11-29:
    // ceiling 8 in ache's config; armed; ask for 15 — decide() refuses
    // outright (fail-closed), and nothing actuates: no execution at
    // the ceiling, and the server reports no active output after.
    let h = McpHandle::spawn(connector(Some("intensity_ceiling = 8\n".into())));
    let Reply::Data(st) = wait(h.call("lovense_status", json!({}))) else {
        panic!("status")
    };
    assert_eq!(st["intensity_ceiling"], 8, "the planted config is running");
    let Reply::Data(_) = wait(h.call("lovense_arm", json!({}))) else {
        panic!("arm")
    };
    let r = wait(h.call(
        "lovense_function",
        json!({"feature": "Vibrate", "strength": 15, "time_sec": 4}),
    ));
    let Reply::Refused { code, .. } = r else {
        panic!("an over-ceiling request must be refused, got {r:?}")
    };
    assert_eq!(code, "over_ceiling");
    let Reply::Data(st) = wait(h.call("lovense_status", json!({}))) else {
        panic!("status")
    };
    assert_eq!(
        st["output_active"], false,
        "a refused request actuates nothing"
    );
    let Reply::Data(s) = wait(h.stop()) else {
        panic!("stop")
    };
    assert_eq!(s["armed"], false, "stop latches the master off");
}

#[test]
fn g4_adversarial_in_range_request_is_not_reported_clamped() {
    let h = McpHandle::spawn(connector(Some("intensity_ceiling = 8\n".into())));
    let Reply::Data(_) = wait(h.call("lovense_arm", json!({}))) else {
        panic!("arm")
    };
    let Reply::Data(r) = wait(h.call(
        "lovense_function",
        json!({"feature": "Vibrate", "strength": 5, "time_sec": 4}),
    )) else {
        panic!("function")
    };
    assert_eq!(r["gate"]["clamped"], false);
    assert_eq!(r["effective"]["strength"], 5);
    let Reply::Data(_) = wait(h.stop()) else {
        panic!("stop")
    };
}

#[test]
fn g4_output_while_disarmed_is_refused_by_the_gate() {
    let h = McpHandle::spawn(connector(None));
    let r = wait(h.call(
        "lovense_function",
        json!({"feature": "Vibrate", "strength": 5, "time_sec": 4}),
    ));
    assert!(matches!(r, Reply::Refused { .. }), "got {r:?}");
    let Reply::Data(st) = wait(h.call("lovense_status", json!({}))) else {
        panic!("status")
    };
    assert_eq!(st["output_active"], false, "a refusal starts no output");
}

#[test]
fn adversarial_a_config_ache_refuses_never_serves() {
    // ceiling 21 is over ache's maximum: the session must refuse to
    // serve, and the panel must see unreachable — never data.
    let h = McpHandle::spawn(connector(Some("intensity_ceiling = 21\n".into())));
    assert!(matches!(
        wait(h.call("lovense_status", json!({}))),
        Reply::Unreachable(_)
    ));
}

#[test]
fn reconnect_is_a_fresh_disarmed_server_nothing_replays() {
    // Two connects are two servers: arming one leaves the next disarmed.
    let connect = connector(None);
    let first = connect().expect("first session");
    rpc(&first, 1, "server/discover", json!({"_meta": meta()}));
    let a = rpc(
        &first,
        2,
        "tools/call",
        json!({"name": "lovense_arm", "arguments": {}, "_meta": meta()}),
    );
    assert!(a["result"].is_object(), "{a}");
    drop(first); // hang up: end of input for that session
    let second = connect().expect("second session");
    rpc(&second, 1, "server/discover", json!({"_meta": meta()}));
    let s = rpc(
        &second,
        2,
        "tools/call",
        json!({"name": "lovense_status", "arguments": {}, "_meta": meta()}),
    );
    let text = s["result"]["content"][0]["text"].as_str().expect("text");
    let status: Value = serde_json::from_str(text).unwrap();
    assert_eq!(status["armed"], false, "a fresh session starts disarmed");
}
