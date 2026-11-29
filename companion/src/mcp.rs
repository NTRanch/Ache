//! MCP client for the ache server over stdio — the companion's only path
//! to any device. Every action is a `tools/call`; ache's decide() gate,
//! master switch, ceiling clamp, watchdog and synchronous stop live in
//! the server and are never restated here.
//!
//! Three outcomes, never conflated: the server answered with data, the
//! server answered with a refusal (MCP `isError` — e.g. the gate denied
//! output while disarmed), or the server could not be reached.

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

const META: &str = "io.modelcontextprotocol/protocolVersion";
const PROTOCOL_VERSION: &str = "2026-07-28";
const ANSWER_TIMEOUT: Duration = Duration::from_secs(4);

#[derive(Debug, Clone, PartialEq)]
pub enum Reply {
    /// The tool ran; the payload is the server's own JSON.
    Data(Value),
    /// The server answered and refused (MCP `isError: true`).
    Refused { code: String, message: String },
    /// No answer from the server — nothing is known about device state.
    Unreachable(String),
    /// Dropped unsent because a STOP was requested after it was queued.
    CancelledByStop,
}

enum Req {
    Call {
        tool: String,
        args: Value,
        epoch: u64,
        reply: Sender<Reply>,
    },
}

pub struct McpHandle {
    tx: Sender<Req>,
    stop_epoch: Arc<AtomicU64>,
}

impl McpHandle {
    pub fn spawn(server: String) -> McpHandle {
        let (tx, rx) = channel::<Req>();
        let stop_epoch = Arc::new(AtomicU64::new(0));
        let epoch = stop_epoch.clone();
        std::thread::spawn(move || worker(server, rx, epoch));
        McpHandle { tx, stop_epoch }
    }

    /// Queue one tool call. The reply arrives on the returned channel.
    pub fn call(&self, tool: &str, args: Value) -> Receiver<Reply> {
        let epoch = self.stop_epoch.load(Ordering::SeqCst);
        self.send(tool, args, epoch)
    }

    /// STOP: bump the epoch first, so every call queued before this one
    /// is dropped unsent, then queue `lovense_stop` itself.
    pub fn stop(&self) -> Receiver<Reply> {
        let epoch = self.stop_epoch.fetch_add(1, Ordering::SeqCst) + 1;
        self.send("lovense_stop", json!({}), epoch)
    }

    fn send(&self, tool: &str, args: Value, epoch: u64) -> Receiver<Reply> {
        let (rtx, rrx) = channel();
        let req = Req::Call {
            tool: tool.to_string(),
            args,
            epoch,
            reply: rtx.clone(),
        };
        if self.tx.send(req).is_err() {
            let _ = rtx.send(Reply::Unreachable("ache worker stopped".into()));
        }
        rrx
    }
}

fn meta() -> Value {
    json!({ META: PROTOCOL_VERSION, "io.modelcontextprotocol/clientCapabilities": {} })
}

struct Conn {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
    next_id: u64,
    discovered: bool,
}

impl Drop for Conn {
    fn drop(&mut self) {
        // Input end is ache's shutdown signal: it zeroes any active output
        // and exits. Close stdin and give it that chance; only a server
        // that ignores it is killed, then reaped so no zombie is left.
        drop(self.stdin.take());
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if self.child.try_wait().ok().flatten().is_some() {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Conn {
    fn open(server: &str) -> Result<Conn, String> {
        let mut child = Command::new(server)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("cannot start ache server ({server}): {e}"))?;
        let stdin = child.stdin.take().expect("piped stdin");
        let stdout = child.stdout.take().expect("piped stdout");
        let (ltx, lrx) = channel::<String>();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(l) = line else { break };
                if ltx.send(l).is_err() {
                    break;
                }
            }
        });
        Ok(Conn {
            child,
            stdin: Some(stdin),
            lines: lrx,
            next_id: 1,
            discovered: false,
        })
    }

    /// Outer Err: no answer (unreachable). Inner Err: the server answered
    /// with a JSON-RPC error object — a refusal, and the connection is fine.
    fn request(&mut self, method: &str, params: Value) -> Result<Result<Value, Value>, String> {
        if self.child.try_wait().ok().flatten().is_some() {
            return Err("ache server process has exited".to_string());
        }
        let id = self.next_id;
        self.next_id += 1;
        let req = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        let stdin = self.stdin.as_mut().expect("stdin open while Conn lives");
        writeln!(stdin, "{req}").map_err(|e| format!("write to ache server failed: {e}"))?;
        stdin
            .flush()
            .map_err(|e| format!("flush to ache server failed: {e}"))?;
        let deadline = Instant::now() + ANSWER_TIMEOUT;
        loop {
            let remain = deadline.saturating_duration_since(Instant::now());
            if remain.is_zero() {
                return Err(format!("ache server did not answer {method} within 4 s"));
            }
            let line = self
                .lines
                .recv_timeout(remain)
                .map_err(|_| "ache server closed the connection".to_string())?;
            let Ok(v) = serde_json::from_str::<Value>(&line) else {
                continue; // not JSON — not our response
            };
            if v.get("id").and_then(Value::as_u64) != Some(id) {
                continue; // notification or someone else's response
            }
            if let Some(err) = v.get("error") {
                return Ok(Err(err.clone()));
            }
            return Ok(Ok(v.get("result").cloned().unwrap_or(Value::Null)));
        }
    }

    fn call_tool(&mut self, tool: &str, args: Value) -> Result<Reply, String> {
        if !self.discovered {
            // a discover the server rejects is a protocol mismatch: no surface
            self.request("server/discover", json!({ "_meta": meta() }))?
                .map_err(|e| format!("ache server rejected discovery: {e}"))?;
            self.discovered = true;
        }
        let params = json!({"name": tool, "arguments": args, "_meta": meta()});
        Ok(match self.request("tools/call", params)? {
            Ok(result) => classify(&result),
            Err(e) => Reply::Refused {
                code: e
                    .get("code")
                    .map(|c| format!("rpc {c}"))
                    .unwrap_or_else(|| "rpc error".into()),
                message: e
                    .get("message")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .unwrap_or_else(|| e.to_string()),
            },
        })
    }
}

/// Turn an MCP tool result into a Reply. `content[0].text` carries the
/// tool's JSON payload; `isError: true` marks an operational refusal
/// whose payload is `{"error": {"code", "message"}}`.
pub fn classify(result: &Value) -> Reply {
    let Some(text) = result.pointer("/content/0/text").and_then(Value::as_str) else {
        return Reply::Unreachable(format!("unexpected ache response shape: {result}"));
    };
    let payload: Value = serde_json::from_str(text).unwrap_or_else(|_| json!({ "text": text }));
    if result.get("isError").and_then(Value::as_bool) == Some(true) {
        let code = payload
            .pointer("/error/code")
            .and_then(Value::as_str)
            .unwrap_or("error")
            .to_string();
        let message = payload
            .pointer("/error/message")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| payload.to_string());
        return Reply::Refused { code, message };
    }
    Reply::Data(payload)
}

fn worker(server: String, rx: Receiver<Req>, stop_epoch: Arc<AtomicU64>) {
    let mut conn: Option<Conn> = None;
    while let Ok(Req::Call {
        tool,
        args,
        epoch,
        reply,
    }) = rx.recv()
    {
        // A STOP issued after this call was queued supersedes it.
        if epoch < stop_epoch.load(Ordering::SeqCst) {
            let _ = reply.send(Reply::CancelledByStop);
            continue;
        }
        if conn.is_none() {
            match Conn::open(&server) {
                Ok(c) => conn = Some(c),
                Err(e) => {
                    let _ = reply.send(Reply::Unreachable(e));
                    continue;
                }
            }
        }
        match conn.as_mut().expect("conn").call_tool(&tool, args) {
            Ok(r) => {
                let _ = reply.send(r);
            }
            Err(e) => {
                let _ = reply.send(Reply::Unreachable(e));
                // Drop a broken connection. Nothing is retried or replayed:
                // the next user act opens a fresh server, which starts disarmed.
                // Teardown waits for the old server to exit, so it runs off
                // this thread — it must never delay the next call (or a STOP).
                if let Some(old) = conn.take() {
                    std::thread::spawn(move || drop(old));
                }
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// The real ache server binary (the lane's named verifier).
    pub fn ache() -> String {
        std::env::var("ACHE_SERVER").unwrap_or_else(|_| {
            format!(
                "{}/.GH/NTRanch/ache/mcp/target/debug/ache",
                std::env::var("HOME").unwrap()
            )
        })
    }

    pub fn wait(rx: Receiver<Reply>) -> Reply {
        rx.recv_timeout(Duration::from_secs(15))
            .expect("reply within 15 s")
    }

    fn tool_result(payload: Value, is_error: bool) -> Value {
        json!({"content": [{"type": "text", "text": payload.to_string()}], "isError": is_error})
    }

    #[test]
    fn classify_data_and_refusal_are_distinct() {
        let ok = tool_result(json!({"armed": false}), false);
        assert_eq!(classify(&ok), Reply::Data(json!({"armed": false})));
        let refused = tool_result(
            json!({"error": {"code": "not_armed", "message": "arm first"}}),
            true,
        );
        assert_eq!(
            classify(&refused),
            Reply::Refused {
                code: "not_armed".into(),
                message: "arm first".into()
            }
        );
    }

    #[test]
    fn classify_never_turns_garbage_into_data() {
        // adversarial: a result with no content is not data
        assert!(matches!(
            classify(&json!({"weird": 1})),
            Reply::Unreachable(_)
        ));
        // adversarial: isError without an error object still refuses
        let bare = tool_result(json!({"x": 1}), true);
        assert!(matches!(classify(&bare), Reply::Refused { .. }));
    }

    #[test]
    fn live_status_names_the_mock_transport() {
        let h = McpHandle::spawn(ache());
        match wait(h.call("lovense_status", json!({}))) {
            Reply::Data(v) => {
                assert_eq!(v["transport"], "mock");
                assert_eq!(v["armed"], false, "master is off by default");
            }
            other => panic!("expected data, got {other:?}"),
        }
    }

    #[test]
    fn control_unreachable_server_yields_no_data() {
        // planted failure: the spike's positive control, re-run
        let h = McpHandle::spawn("/bin/false".into());
        assert!(matches!(
            wait(h.call("lovense_status", json!({}))),
            Reply::Unreachable(_)
        ));
        let h = McpHandle::spawn("/nonexistent/ache".into());
        assert!(matches!(
            wait(h.call("lovense_status", json!({}))),
            Reply::Unreachable(_)
        ));
    }

    #[test]
    fn live_arm_then_stop_latches_master_off() {
        let h = McpHandle::spawn(ache());
        let Reply::Data(a) = wait(h.call("lovense_arm", json!({}))) else {
            panic!("arm")
        };
        assert_eq!(a["armed"], true);
        let Reply::Data(s) = wait(h.stop()) else {
            panic!("stop")
        };
        assert_eq!(s["armed"], false);
        let Reply::Data(st) = wait(h.call("lovense_status", json!({}))) else {
            panic!("status")
        };
        assert_eq!(
            st["armed"], false,
            "stop latches the master off; nothing re-arms"
        );
    }

    // ---- T2 Patterns: live against ache (mock transport) ----

    #[test]
    fn live_patterns_are_refused_by_the_gate_while_disarmed() {
        // control: master off by default -> ache's decide() denies; nothing ran
        let h = McpHandle::spawn(ache());
        let r = wait(h.call("lovense_preset", json!({"name": "pulse", "time_sec": 4})));
        assert!(
            matches!(r, Reply::Refused { .. }),
            "disarmed preset must be refused, got {r:?}"
        );
        let r = wait(h.call(
            "lovense_pattern",
            json!({"interval_ms": 400, "strengths": [4, 8], "time_sec": 4}),
        ));
        assert!(
            matches!(r, Reply::Refused { .. }),
            "disarmed pattern must be refused, got {r:?}"
        );
        let Reply::Data(st) = wait(h.call("lovense_status", json!({}))) else {
            panic!("status")
        };
        assert_eq!(st["output_active"], false, "a refusal starts no output");
    }

    #[test]
    fn live_armed_preset_and_pattern_return_the_servers_effective_values() {
        let h = McpHandle::spawn(ache());
        let Reply::Data(_) = wait(h.call("lovense_arm", json!({}))) else {
            panic!("arm")
        };
        let Reply::Data(p) = wait(h.call("lovense_preset", json!({"name": "wave", "time_sec": 4})))
        else {
            panic!("preset")
        };
        assert_eq!(p["gate"]["decision"], "allow");
        assert_eq!(p["effective"]["name"], "wave");
        let Reply::Data(q) = wait(h.call(
            "lovense_pattern",
            json!({"interval_ms": 400, "strengths": [4, 8, 12, 8, 4], "time_sec": 4}),
        )) else {
            panic!("pattern")
        };
        assert_eq!(q["gate"]["decision"], "allow");
        assert_eq!(q["effective"]["strengths"], json!([4, 8, 12, 8, 4]));
        let Reply::Data(st) = wait(h.call("lovense_status", json!({}))) else {
            panic!("status")
        };
        assert_eq!(
            st["output_active"], true,
            "the server reports the run it started"
        );
        let Reply::Data(_) = wait(h.stop()) else {
            panic!("stop")
        };
    }

    #[test]
    fn live_rpc_error_is_a_refusal_and_keeps_the_same_server() {
        // run-2 fix: a JSON-RPC error (invalid params) used to read as
        // "unreachable" and drop the connection, silently swapping in a
        // fresh disarmed server. It is ache answering: a refusal.
        let h = McpHandle::spawn(ache());
        let Reply::Data(_) = wait(h.call("lovense_arm", json!({}))) else {
            panic!("arm")
        };
        let r = wait(h.call(
            "lovense_preset",
            json!({"name": "pulse", "time_sec": 4, "bogus": 1}),
        ));
        assert!(matches!(r, Reply::Refused { .. }), "got {r:?}");
        let Reply::Data(st) = wait(h.call("lovense_status", json!({}))) else {
            panic!("status")
        };
        assert_eq!(
            st["armed"], true,
            "same server: still armed, not a fresh one"
        );
        let r = wait(h.stop());
        assert!(matches!(r, Reply::Data(_)), "stop: {r:?}");
    }

    #[test]
    fn live_unknown_preset_is_refused_not_guessed() {
        // adversarial: a name outside ache's built-in list never becomes output
        let h = McpHandle::spawn(ache());
        let Reply::Data(_) = wait(h.call("lovense_arm", json!({}))) else {
            panic!("arm")
        };
        let r = wait(h.call("lovense_preset", json!({"name": "surprise", "time_sec": 4})));
        assert!(
            !matches!(r, Reply::Data(_)),
            "unknown preset must not run, got {r:?}"
        );
        let Reply::Data(_) = wait(h.stop()) else {
            panic!("stop")
        };
    }

    // ---- T3 Pairing: live against ache (mock: Server API provider disabled) ----

    #[test]
    fn live_pairing_status_reports_presence_only() {
        let h = McpHandle::spawn(ache());
        let Reply::Data(p) = wait(h.call("ache_pairing", json!({"action": "status"}))) else {
            panic!("pairing")
        };
        assert_eq!(p["provider"], "serverapi");
        assert_eq!(
            p["enabled"], false,
            "mock server: Server API provider disabled"
        );
        for k in ["token_present", "uid_present", "paired", "qr_issued"] {
            assert!(p[k].is_boolean(), "{k}: presence flag only, never a value");
        }
    }

    #[test]
    fn live_qr_request_on_a_disabled_provider_is_refused_never_faked() {
        // control: the companion must show ache's refusal, not a code
        let h = McpHandle::spawn(ache());
        match wait(h.call("ache_pairing", json!({"action": "request_qr"}))) {
            Reply::Refused { code, .. } => assert_eq!(code, "provider_unavailable"),
            other => panic!("expected refusal, got {other:?}"),
        }
    }

    // ---- T4 Power: live against ache, ceiling from ache's own config ----

    /// ache started through a wrapper that points ACHE_MCP_CONFIG at a
    /// config with the given ceiling — per-handle, no process-global env.
    fn ache_with_ceiling(tag: &str, ceiling: u8) -> (String, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("ache-companion-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let cfg = dir.join("ache.toml");
        std::fs::write(&cfg, format!("intensity_ceiling = {ceiling}\n")).unwrap();
        let sh = dir.join("ache.sh");
        std::fs::write(
            &sh,
            format!(
                "#!/bin/sh\nACHE_MCP_CONFIG='{}' exec '{}' \"$@\"\n",
                cfg.display(),
                ache()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&sh, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        (sh.display().to_string(), dir)
    }

    #[test]
    fn live_power_is_refused_while_disarmed() {
        let h = McpHandle::spawn(ache());
        let r = wait(h.call(
            "lovense_function",
            json!({"feature": "Vibrate", "strength": 5, "time_sec": 4}),
        ));
        assert!(matches!(r, Reply::Refused { .. }), "got {r:?}");
    }

    #[test]
    fn live_planted_over_ceiling_request_is_clamped_by_the_server() {
        // T4 positive control (brief): ceiling 8 in ache's config; the
        // companion asks for 15; the server's returned state must say 8.
        let (srv, dir) = ache_with_ceiling("ceil8", 8);
        let h = McpHandle::spawn(srv);
        let Reply::Data(st) = wait(h.call("lovense_status", json!({}))) else {
            panic!("status")
        };
        assert_eq!(
            st["intensity_ceiling"], 8,
            "the planted config is the one running"
        );
        let Reply::Data(_) = wait(h.call("lovense_arm", json!({}))) else {
            panic!("arm")
        };
        let Reply::Data(r) = wait(h.call(
            "lovense_function",
            json!({"feature": "Vibrate", "strength": 15, "time_sec": 4}),
        )) else {
            panic!("function")
        };
        assert_eq!(r["gate"]["decision"], "allow");
        assert_eq!(r["gate"]["clamped"], true);
        assert_eq!(
            r["effective"]["strength"], 8,
            "server clamps 15 to its ceiling 8"
        );
        let Reply::Data(_) = wait(h.stop()) else {
            panic!("stop")
        };
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn live_in_range_request_is_not_reported_clamped() {
        // adversarial counterpart: below the ceiling nothing is clamped,
        // so "clamped" in the panel can only come from the server
        let (srv, dir) = ache_with_ceiling("ceil8b", 8);
        let h = McpHandle::spawn(srv);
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
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stop_cancels_calls_queued_before_it() {
        // A server that never answers holds the worker for the 4 s timeout,
        // so the second call is still queued when STOP is pressed.
        let dir = std::env::temp_dir().join(format!("ache-companion-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mute = dir.join("mute.sh");
        std::fs::write(&mute, "#!/bin/sh\nexec sleep 30\n").unwrap();
        std::fs::set_permissions(&mute, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .unwrap();
        let h = McpHandle::spawn(mute.display().to_string());
        let first = h.call("lovense_status", json!({}));
        std::thread::sleep(Duration::from_millis(200)); // worker is now blocked on `first`
        let queued = h.call("lovense_preset", json!({"name": "pulse", "time_sec": 3}));
        let _stop = h.stop();
        assert!(matches!(wait(first), Reply::Unreachable(_)));
        assert_eq!(wait(queued), Reply::CancelledByStop);
        // adversarial: a call made after STOP is not cancelled by it
        let after = h.call("lovense_status", json!({}));
        assert_ne!(wait(after), Reply::CancelledByStop);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
