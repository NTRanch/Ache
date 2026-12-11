//! Wire proofs for the ache Tasks + receipts pair (SEP-2663 tasks;
//! `ai.qompass/ache-receipt`): spawn the built server and speak
//! JSON-RPC over its pipes, modern era only (2026-07-28), in the
//! shape of `stdio_smoke.rs` — plus a live session driver, because
//! a task's lifecycle (start, poll, terminal) is an interactive
//! exchange the batch harness cannot express.
//!
//! Half the battery is adversarial, per the commission: a task
//! submitted while disarmed, a disarm mid-task, an over-ceiling
//! request inside a task, a receipt requested for an act that
//! never executed. The trial-and-compare discipline runs the same
//! workloads on both surfaces (synchronous and task-shaped,
//! unnegotiated and negotiated) and compares what the client sees.

use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

const SERVER: &str = env!("CARGO_BIN_EXE_ache");
const META: &str = r#"{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientInfo":{"name":"pair-wire","version":"1.0.0"},"io.modelcontextprotocol/clientCapabilities":{}}"#;
const META_TASKS: &str = r#"{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientInfo":{"name":"pair-wire","version":"1.0.0"},"io.modelcontextprotocol/clientCapabilities":{"extensions":{"io.modelcontextprotocol/tasks":{}}}}"#;
const META_RECEIPT: &str = r#"{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientInfo":{"name":"pair-wire","version":"1.0.0"},"io.modelcontextprotocol/clientCapabilities":{"extensions":{"ai.qompass/ache-receipt":{"revision":"1"}}}}"#;
const META_BOTH: &str = r#"{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientInfo":{"name":"pair-wire","version":"1.0.0"},"io.modelcontextprotocol/clientCapabilities":{"extensions":{"io.modelcontextprotocol/tasks":{},"ai.qompass/ache-receipt":{"revision":"1"}}}}"#;

// --- the live session driver -------------------------------------------

struct Session {
    child: Child,
    stdin: ChildStdin,
    lines: Receiver<String>,
    next_id: i64,
}

impl Session {
    fn spawn(config: Option<&str>, key_file: Option<&PathBuf>) -> Session {
        let mut command = Command::new(SERVER);
        command.env_remove("ACHE_MCP_CONFIG");
        command.env_remove("ACHE_RECEIPT_KEY_FILE");
        if let Some(text) = config {
            command.env("ACHE_MCP_CONFIG", config_file(text));
        }
        if let Some(path) = key_file {
            command.env("ACHE_RECEIPT_KEY_FILE", path);
        }
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn server");
        let stdin = child.stdin.take().expect("stdin is piped");
        let stdout = child.stdout.take().expect("stdout is piped");
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let reader = BufReader::new(stdout);
            for line in reader.lines() {
                match line {
                    Ok(line) => {
                        if tx.send(line).is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
        });
        Session {
            child,
            stdin,
            lines: rx,
            next_id: 0,
        }
    }

    /// Send one request frame and read its response (responses on
    /// this server are strictly ordered).
    fn request(&mut self, frame: String) -> Value {
        self.stdin.write_all(frame.as_bytes()).expect("write frame");
        self.stdin.write_all(b"\n").expect("write newline");
        self.stdin.flush().expect("flush");
        let line = self
            .lines
            .recv_timeout(Duration::from_secs(15))
            .expect("a response arrives");
        serde_json::from_str(&line).expect("the response is JSON")
    }

    fn discover(&mut self) -> Value {
        let id = self.id();
        self.request(format!(
            r#"{{"jsonrpc":"2.0","id":{id},"method":"server/discover","params":{{"_meta":{META}}}}}"#
        ))
    }

    fn call(&mut self, name: &str, arguments: Value) -> Value {
        self.call_meta(name, arguments, META)
    }

    fn call_meta(&mut self, name: &str, arguments: Value, meta: &str) -> Value {
        let id = self.id();
        self.request(format!(
            r#"{{"jsonrpc":"2.0","id":{id},"method":"tools/call","params":{{"name":"{name}","arguments":{arguments},"_meta":{meta}}}}}"#
        ))
    }

    fn task_request(&mut self, method: &str, task_id: &str) -> Value {
        let id = self.id();
        // Task methods carry the tasks declaration in their own
        // per-request capabilities (the handler gates on it), and
        // tasks/update requires its (here empty) inputResponses.
        let extra = if method == "tasks/update" {
            r#","inputResponses":{}"#
        } else {
            ""
        };
        self.request(format!(
            r#"{{"jsonrpc":"2.0","id":{id},"method":"{method}","params":{{"taskId":"{task_id}"{extra},"_meta":{META_TASKS}}}}}"#
        ))
    }

    fn id(&mut self) -> i64 {
        self.next_id += 1;
        self.next_id
    }

    /// Poll `tasks/get` until the task is terminal (or the bound
    /// expires); returns the final response. Polls are 100 ms
    /// apart — inside the 5 s watchdog window, so the polling
    /// itself is the heartbeat keeping the program alive.
    fn poll_until_terminal(&mut self, task_id: &str) -> Value {
        let start = Instant::now();
        loop {
            let response = self.task_request("tasks/get", task_id);
            let status = response["result"]["status"].as_str().unwrap_or("");
            if status == "completed" || status == "failed" || status == "cancelled" {
                return response;
            }
            assert!(
                start.elapsed() < Duration::from_secs(20),
                "the task did not reach a terminal state"
            );
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn config_file(text: &str) -> PathBuf {
    let digest: u64 = text.bytes().fold(14695981039346656037, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(1099511628211)
    });
    let path =
        PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("pair-config-{digest:x}.toml"));
    std::fs::write(&path, text).expect("write config");
    path
}

fn key_file() -> PathBuf {
    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("pair-receipt-keys.json");
    let ed = "07".repeat(32);
    let pq = "09".repeat(32);
    std::fs::write(
        &path,
        format!(r#"{{"ed25519_seed":"{ed}","mldsa65_seed":"{pq}"}}"#),
    )
    .expect("write key file");
    path
}

fn tool_text(response: &Value) -> Value {
    serde_json::from_str(response["result"]["content"][0]["text"].as_str().unwrap()).unwrap()
}

/// The standard session the task tests run: a pattern of `ms`
/// (two halves) on the vibrate fixture, loaded as session `id`.
fn load_session(session: &mut Session, id: &str, ms: u64) {
    let pattern = json!({"format": "ache.pattern/v1", "id": "wave", "function": "Generic",
        "sections": [{"blocks": [
            {"kind": "linear", "bottom": 0, "top": 100, "duration_ms": ms / 2},
            {"kind": "sine", "bottom": 20, "top": 80, "duration_ms": ms / 2, "speed": 2.0}]}],
        "loop": "once"});
    let loaded = session.call(
        "ache_program_load",
        json!({"kind": "pattern", "spec": pattern}),
    );
    assert_eq!(
        loaded["result"]["isError"], false,
        "pattern loads: {loaded}"
    );
    let spec = json!({"format": "ache.session/v1", "id": id, "duration_ms": ms,
        "bindings": [{"id": "v", "device": "buttplug:1", "function": "Vibrate",
                      "source": {"pattern": "wave"}}]});
    let loaded = session.call(
        "ache_program_load",
        json!({"kind": "session", "spec": spec}),
    );
    assert_eq!(
        loaded["result"]["isError"], false,
        "session loads: {loaded}"
    );
}

// --- tasks: validation ---------------------------------------------------

#[test]
fn tasks_lifecycle_completes_with_the_run_artefact() {
    let mut session = Session::spawn(None, None);
    let discover = session.discover();
    let extensions = &discover["result"]["capabilities"]["extensions"];
    assert!(
        extensions.get("io.modelcontextprotocol/tasks").is_some(),
        "tasks are advertised: {discover}"
    );
    assert!(
        extensions.get("ai.qompass/ache-receipt").is_none(),
        "no signer configured, so no receipt advertisement"
    );
    load_session(&mut session, "wire-task", 600);
    session.call("lovense_arm", json!({}));
    let started = session.call_meta(
        "ache_program_run",
        json!({"session": "wire-task"}),
        META_TASKS,
    );
    assert_eq!(
        started["result"]["resultType"], "task",
        "a task handle: {started}"
    );
    let task_id = started["result"]["taskId"]
        .as_str()
        .expect("a task id")
        .to_string();
    assert_eq!(started["result"]["status"], "working");
    let terminal = session.poll_until_terminal(&task_id);
    assert_eq!(terminal["result"]["status"], "completed");
    let text = terminal["result"]["result"]["content"][0]["text"]
        .as_str()
        .expect("the terminal result carries the call result");
    let value: Value = serde_json::from_str(text).unwrap();
    assert_eq!(value["session"], "wire-task");
    assert_eq!(value["program"]["stop_reason"], "session_duration");
    assert_eq!(value["program"]["session_hash"], value["session_hash"]);
    assert_eq!(value["armed"], false, "completion latched the master off");
    // The artefact agrees with the synchronous surface's own view.
    let status = tool_text(&session.call("lovense_status", json!({})));
    assert_eq!(status["program"]["stop_reason"], "session_duration");
    assert_eq!(status["armed"], false);
}

#[test]
fn unnegotiated_program_run_stays_synchronous() {
    // Trial-and-compare, task half: the same start without the
    // Tasks declaration is the synchronous call of record — a
    // started value, no handle.
    let mut session = Session::spawn(None, None);
    session.discover();
    load_session(&mut session, "wire-sync", 600);
    session.call("lovense_arm", json!({}));
    let started = session.call("ache_program_run", json!({"session": "wire-sync"}));
    assert_eq!(started["result"]["isError"], false);
    assert!(
        started["result"].get("taskId").is_none(),
        "no handle: {started}"
    );
    let value = tool_text(&started);
    assert_eq!(value["started"], true);
    assert_eq!(value["session"], "wire-sync");
    let stopped = tool_text(&session.call("ache_program_stop", json!({})));
    assert_eq!(stopped["armed"], false);
}

#[test]
fn tasks_cancel_stops_the_run_synchronously() {
    let mut session = Session::spawn(None, None);
    session.discover();
    load_session(&mut session, "wire-cancel", 30_000);
    session.call("lovense_arm", json!({}));
    let started = session.call_meta(
        "ache_program_run",
        json!({"session": "wire-cancel"}),
        META_TASKS,
    );
    let task_id = started["result"]["taskId"].as_str().unwrap().to_string();
    let ack = session.task_request("tasks/cancel", &task_id);
    assert!(ack.get("error").is_none(), "the cancel is acked: {ack}");
    // The stop already happened: the very next read shows the
    // master off, nothing active, no run — not a flag the worker
    // notices later.
    let status = tool_text(&session.call("lovense_status", json!({})));
    assert_eq!(status["armed"], false);
    assert_eq!(status["output_active"], false);
    assert_eq!(status["program"]["running"], false);
    let after = session.task_request("tasks/get", &task_id);
    assert_eq!(after["result"]["status"], "cancelled");
}

#[test]
fn tasks_update_refuses_naming_the_state() {
    let mut session = Session::spawn(None, None);
    session.discover();
    load_session(&mut session, "wire-update", 30_000);
    session.call("lovense_arm", json!({}));
    let started = session.call_meta(
        "ache_program_run",
        json!({"session": "wire-update"}),
        META_TASKS,
    );
    let task_id = started["result"]["taskId"].as_str().unwrap().to_string();
    let refused = session.task_request("tasks/update", &task_id);
    assert_eq!(refused["error"]["code"], -32602);
    assert!(
        refused["error"]["message"]
            .as_str()
            .unwrap()
            .contains("not awaiting input"),
        "the refusal names the state: {refused}"
    );
    session.task_request("tasks/cancel", &task_id);
}

// --- tasks: adversarial --------------------------------------------------

#[test]
fn task_submitted_while_disarmed_is_the_synchronous_refusal() {
    let mut session = Session::spawn(None, None);
    session.discover();
    load_session(&mut session, "wire-disarmed", 600);
    // The synchronous refusal first (no arm anywhere in this test).
    let sync = session.call("ache_program_run", json!({"session": "wire-disarmed"}));
    assert_eq!(sync["result"]["isError"], true);
    // The task-shaped submission: the identical refusal, and no task.
    let tasked = session.call_meta(
        "ache_program_run",
        json!({"session": "wire-disarmed"}),
        META_TASKS,
    );
    assert_eq!(tasked["result"]["isError"], true);
    assert!(
        tasked["result"].get("taskId").is_none(),
        "no task was created: {tasked}"
    );
    assert_eq!(
        tool_text(&tasked),
        tool_text(&sync),
        "refusal parity between the surfaces"
    );
    assert_eq!(tool_text(&tasked)["error"]["code"], "not_armed");
}

#[test]
fn unknown_task_ids_are_invalid_params_on_every_task_method() {
    let mut session = Session::spawn(None, None);
    session.discover();
    for method in ["tasks/get", "tasks/update", "tasks/cancel"] {
        let response = session.task_request(method, "task-0-999");
        assert_eq!(response["error"]["code"], -32602, "{method}: {response}");
        assert!(
            response["error"]["message"]
                .as_str()
                .unwrap()
                .contains("unknown task"),
            "{method}: {response}"
        );
    }
}

#[test]
fn disarm_mid_task_lands_the_task_cancelled() {
    let mut session = Session::spawn(None, None);
    session.discover();
    load_session(&mut session, "wire-disarm", 30_000);
    session.call("lovense_arm", json!({}));
    let started = session.call_meta(
        "ache_program_run",
        json!({"session": "wire-disarm"}),
        META_TASKS,
    );
    let task_id = started["result"]["taskId"].as_str().unwrap().to_string();
    // The Disarm: a task must never outlive it.
    let disarmed = tool_text(&session.call("lovense_disarm", json!({})));
    assert_eq!(disarmed["armed"], false);
    let terminal = session.poll_until_terminal(&task_id);
    assert_eq!(
        terminal["result"]["status"], "cancelled",
        "the task landed cancelled, not working-over-a-dead-run"
    );
    let status = tool_text(&session.call("lovense_status", json!({})));
    assert_eq!(status["output_active"], false);
}

#[test]
fn over_ceiling_inside_a_task_fails_the_task_and_zeroes() {
    let mut session = Session::spawn(Some("transport = \"mock\"\nintensity_ceiling = 8\n"), None);
    session.discover();
    // A constant 90% pattern: strength 18 on the unified scale,
    // over this server's ceiling of 8 — refused by the run's own
    // gate at its first emission.
    let hot = json!({"format": "ache.pattern/v1", "id": "hot", "function": "Generic",
        "sections": [{"blocks": [
            {"kind": "linear", "bottom": 90, "top": 90, "duration_ms": 2_000}]}],
        "loop": "once"});
    let loaded = session.call("ache_program_load", json!({"kind": "pattern", "spec": hot}));
    assert_eq!(loaded["result"]["isError"], false);
    let spec = json!({"format": "ache.session/v1", "id": "wire-hot", "duration_ms": 2_000,
        "bindings": [{"id": "v", "device": "buttplug:1", "function": "Vibrate",
                      "source": {"pattern": "hot"}}]});
    let loaded = session.call(
        "ache_program_load",
        json!({"kind": "session", "spec": spec}),
    );
    assert_eq!(loaded["result"]["isError"], false);
    session.call("lovense_arm", json!({}));
    let started = session.call_meta(
        "ache_program_run",
        json!({"session": "wire-hot"}),
        META_TASKS,
    );
    let task_id = started["result"]["taskId"].as_str().unwrap().to_string();
    let terminal = session.poll_until_terminal(&task_id);
    assert_eq!(terminal["result"]["status"], "failed");
    assert_eq!(
        terminal["result"]["error"]["data"]["ache_error"], "over_ceiling",
        "the failure names the refusal: {terminal}"
    );
    let status = tool_text(&session.call("lovense_status", json!({})));
    assert_eq!(status["armed"], false);
    assert_eq!(status["output_active"], false);
    // Trial-and-compare: the synchronous surface's artefact for
    // the same workload records the same denial.
    session.call("lovense_arm", json!({}));
    let sync = session.call("ache_program_run", json!({"session": "wire-hot"}));
    assert_eq!(
        sync["result"]["isError"], false,
        "the start itself is allowed: {sync}"
    );
    let start = Instant::now();
    loop {
        let status = tool_text(&session.call("lovense_status", json!({})));
        if status["program"]["running"] == false {
            let reason = status["program"]["stop_reason"].as_str().unwrap_or("");
            assert!(
                reason.starts_with("gate_denied: over_ceiling"),
                "the sync artefact records the same denial: {reason}"
            );
            break;
        }
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "the sync run ends"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

// --- receipts: validation --------------------------------------------------

fn receipt_of_result(response: &Value) -> Value {
    response["result"]["_meta"]["ai.qompass/ache-receipt"].clone()
}

fn assert_receipt_shape(receipt: &Value) {
    assert_eq!(receipt["extension"], "ai.qompass/ache-receipt");
    assert_eq!(receipt["revision"], "1");
    assert_eq!(receipt["decider"], "ache");
    assert_eq!(
        receipt["signer"].as_str().unwrap().len(),
        64,
        "the signer fingerprint"
    );
    assert_eq!(
        receipt["signature_ed25519"].as_str().unwrap().len(),
        128,
        "an Ed25519 signature is 64 bytes of hex"
    );
    assert_eq!(
        receipt["signature_mldsa65"].as_str().unwrap().len(),
        6618,
        "an ML-DSA-65 signature is 3309 bytes of hex"
    );
    assert_eq!(receipt["action_digest"].as_str().unwrap().len(), 64);
}

#[test]
fn receipts_ride_negotiated_calls_and_verify_in_shape() {
    let keys = key_file();
    let mut session = Session::spawn(None, Some(&keys));
    let discover = session.discover();
    let extensions = &discover["result"]["capabilities"]["extensions"];
    assert!(
        extensions.get("ai.qompass/ache-receipt").is_some(),
        "a configured signer is advertised: {discover}"
    );
    // Arm: the precondition's own receipt.
    let armed = session.call_meta("lovense_arm", json!({}), META_RECEIPT);
    let receipt = receipt_of_result(&armed);
    assert_receipt_shape(&receipt);
    assert_eq!(receipt["decision"], "allow");
    assert_eq!(receipt["gate"], "arm");
    assert_eq!(receipt["tool"], "lovense_arm");
    assert_eq!(receipt["authorised"], json!({"armed": true}));
    assert_eq!(receipt["armed"], true);
    // A gated allow: the authorised values are the values sent.
    let sent = session.call_meta(
        "lovense_function",
        json!({"feature": "Vibrate", "strength": 5, "time_sec": 5}),
        META_RECEIPT,
    );
    let receipt = receipt_of_result(&sent);
    assert_receipt_shape(&receipt);
    assert_eq!(receipt["decision"], "allow");
    assert_eq!(receipt["gate"], "decide");
    assert_eq!(receipt["authorised"], tool_text(&sent)["effective"]);
    assert_eq!(receipt["refusal"], Value::Null);
    // A gated deny: the receipt attests the refusal, nothing authorised.
    let denied = session.call_meta(
        "lovense_function",
        json!({"feature": "Vibrate", "strength": 25, "time_sec": 5}),
        META_RECEIPT,
    );
    assert_eq!(denied["result"]["isError"], true);
    let receipt = receipt_of_result(&denied);
    assert_receipt_shape(&receipt);
    assert_eq!(receipt["decision"], "deny");
    assert_eq!(receipt["refusal"], "over_ceiling");
    assert_eq!(receipt["authorised"], Value::Null);
}

#[test]
fn unnegotiated_twin_is_identical_and_receiptless() {
    // Trial-and-compare: the same workload, negotiated and not.
    // The calls' own results are identical; only the negotiated
    // one carries the receipt.
    let keys = key_file();
    let mut negotiated = Session::spawn(None, Some(&keys));
    negotiated.discover();
    let mut plain = Session::spawn(None, Some(&keys));
    plain.discover();
    for (name, arguments) in [
        ("lovense_arm", json!({})),
        (
            "lovense_function",
            json!({"feature": "Vibrate", "strength": 5, "time_sec": 5}),
        ),
        (
            "lovense_function",
            json!({"feature": "Vibrate", "strength": 25, "time_sec": 5}),
        ),
    ] {
        let with = negotiated.call_meta(name, arguments.clone(), META_RECEIPT);
        let without = plain.call(name, arguments);
        assert_eq!(
            tool_text(&with),
            tool_text(&without),
            "{name} result parity"
        );
        assert_eq!(with["result"]["isError"], without["result"]["isError"]);
        assert!(
            with["result"].get("_meta").is_some(),
            "{name} negotiated carries the receipt"
        );
        assert!(
            without["result"].get("_meta").is_none(),
            "{name} unnegotiated is the baseline shape"
        );
    }
}

#[test]
fn negotiated_without_a_signer_changes_nothing() {
    let mut session = Session::spawn(None, None);
    let discover = session.discover();
    assert!(
        discover["result"]["capabilities"]["extensions"]
            .get("ai.qompass/ache-receipt")
            .is_none(),
        "no signer, no advertisement"
    );
    session.call_meta("lovense_arm", json!({}), META_RECEIPT);
    let sent = session.call_meta(
        "lovense_function",
        json!({"feature": "Vibrate", "strength": 5, "time_sec": 5}),
        META_RECEIPT,
    );
    assert_eq!(sent["result"]["isError"], false);
    assert!(
        sent["result"].get("_meta").is_none(),
        "negotiation alone issues nothing"
    );
}

#[test]
fn task_start_receipt_rides_the_handle() {
    let keys = key_file();
    let mut session = Session::spawn(None, Some(&keys));
    session.discover();
    load_session(&mut session, "wire-both", 600);
    session.call("lovense_arm", json!({}));
    let started = session.call_meta(
        "ache_program_run",
        json!({"session": "wire-both"}),
        META_BOTH,
    );
    assert_eq!(started["result"]["resultType"], "task");
    let receipt = receipt_of_result(&started);
    assert_receipt_shape(&receipt);
    assert_eq!(receipt["decision"], "allow");
    assert_eq!(receipt["tool"], "ache_program_run");
    assert_eq!(receipt["authorised"]["session"], "wire-both");
    let task_id = started["result"]["taskId"].as_str().unwrap().to_string();
    let terminal = session.poll_until_terminal(&task_id);
    assert_eq!(terminal["result"]["status"], "completed");
}

// --- receipts: adversarial -------------------------------------------------

#[test]
fn no_receipt_for_an_act_that_never_reached_the_gate() {
    let keys = key_file();
    let mut session = Session::spawn(None, Some(&keys));
    session.discover();
    session.call_meta("lovense_arm", json!({}), META_RECEIPT);
    // An unknown session: refused at resolution, before the gate.
    // A receipt here would attest a decision that never happened.
    let refused = session.call_meta("ache_program_run", json!({"session": "nope"}), META_RECEIPT);
    assert_eq!(refused["result"]["isError"], true);
    assert!(
        refused["result"].get("_meta").is_none(),
        "no decision, no receipt: {refused}"
    );
    // A denied task-shaped start: the deny receipt rides the
    // synchronous refusal, and no task exists.
    let mut fresh = Session::spawn(None, Some(&keys));
    fresh.discover();
    load_session(&mut fresh, "wire-noreceipt", 600);
    let denied = fresh.call_meta(
        "ache_program_run",
        json!({"session": "wire-noreceipt"}),
        META_BOTH,
    );
    assert_eq!(denied["result"]["isError"], true);
    assert!(denied["result"].get("taskId").is_none());
    let receipt = receipt_of_result(&denied);
    assert_eq!(receipt["decision"], "deny");
    assert_eq!(receipt["refusal"], "not_armed");
    assert_eq!(receipt["authorised"], Value::Null);
}

#[test]
fn a_broken_key_file_refuses_to_serve() {
    // A missing key file: startup failure, exit 2, nothing served.
    let output = Command::new(SERVER)
        .env_remove("ACHE_MCP_CONFIG")
        .env("ACHE_RECEIPT_KEY_FILE", "/nonexistent/ache-keys.json")
        .stdin(Stdio::null())
        .output()
        .expect("spawn server");
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    // A malformed key file: the same refusal, never a silent disable.
    let bad = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("pair-receipt-keys-bad.json");
    std::fs::write(&bad, r#"{"ed25519_seed":"abcd"}"#).expect("write bad key file");
    let output = Command::new(SERVER)
        .env_remove("ACHE_MCP_CONFIG")
        .env("ACHE_RECEIPT_KEY_FILE", &bad)
        .stdin(Stdio::null())
        .output()
        .expect("spawn server");
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
}
