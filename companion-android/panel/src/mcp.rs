//! MCP client for the in-process ache session — the companion's only
//! path to any device. Forked from the desktop companion's `mcp.rs`
//! (6893129) with ONE change: the connection is an in-process line pipe
//! handed over by a [`Connector`] instead of a child process's stdio.
//! The JSON-RPC, the discover bootstrap, the three-outcome
//! classification, the STOP epoch and the no-replay reconnect rule are
//! the desktop's own. ache's decide() gate, master switch, ceiling
//! refusal, watchdog and synchronous stop live in the service and are
//! never restated here.
//!
//! Three outcomes, never conflated: the server answered with data, the
//! server answered with a refusal (MCP `isError` — e.g. the gate denied
//! output while disarmed), or the server could not be reached.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};

const META: &str = "io.modelcontextprotocol/protocolVersion";
const PROTOCOL_VERSION: &str = "2026-07-28";
const ANSWER_TIMEOUT: Duration = Duration::from_secs(4);
/// How long a dropped connection waits for its session to finish
/// zeroing before teardown moves on (the desktop's exit wait).
const TEARDOWN_WAIT: Duration = Duration::from_secs(2);

/// One open in-process session: JSON-RPC lines in each direction, and a
/// signal that fires when the session thread has finished (output
/// zeroed, providers released).
pub struct Pipe {
    pub to_server: Sender<String>,
    pub from_server: Receiver<String>,
    pub done: Receiver<()>,
}

/// Opens a fresh session. Each call must start a fresh server.
pub type Connector = Box<dyn Fn() -> Result<Pipe, String> + Send>;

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
    pub fn spawn(connect: Connector) -> McpHandle {
        let (tx, rx) = channel::<Req>();
        let stop_epoch = Arc::new(AtomicU64::new(0));
        let epoch = stop_epoch.clone();
        std::thread::spawn(move || worker(connect, rx, epoch));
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
    to_server: Option<Sender<String>>,
    lines: Receiver<String>,
    done: Receiver<()>,
    next_id: u64,
    discovered: bool,
}

impl Drop for Conn {
    fn drop(&mut self) {
        // Hanging up is the session's end of input: ache zeroes any
        // active output and the session thread ends. Give it that
        // chance before a fresh session may open on the same device.
        drop(self.to_server.take());
        let _ = self.done.recv_timeout(TEARDOWN_WAIT);
    }
}

impl Conn {
    fn open(connect: &Connector) -> Result<Conn, String> {
        let pipe = connect()?;
        Ok(Conn {
            to_server: Some(pipe.to_server),
            lines: pipe.from_server,
            done: pipe.done,
            next_id: 1,
            discovered: false,
        })
    }

    /// Outer Err: no answer (unreachable). Inner Err: the server answered
    /// with a JSON-RPC error object — a refusal, and the connection is fine.
    fn request(&mut self, method: &str, params: Value) -> Result<Result<Value, Value>, String> {
        let id = self.next_id;
        self.next_id += 1;
        let req = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        self.to_server
            .as_ref()
            .expect("sender open while Conn lives")
            .send(req.to_string())
            .map_err(|_| "ache session has ended".to_string())?;
        let deadline = std::time::Instant::now() + ANSWER_TIMEOUT;
        loop {
            let remain = deadline.saturating_duration_since(std::time::Instant::now());
            if remain.is_zero() {
                return Err(format!("ache server did not answer {method} within 4 s"));
            }
            let line = match self.lines.recv_timeout(remain) {
                Ok(line) => line,
                Err(RecvTimeoutError::Timeout) => {
                    return Err(format!("ache server did not answer {method} within 4 s"))
                }
                Err(RecvTimeoutError::Disconnected) => {
                    return Err("ache server closed the connection".to_string())
                }
            };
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

fn worker(connect: Connector, rx: Receiver<Req>, stop_epoch: Arc<AtomicU64>) {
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
            match Conn::open(&connect) {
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
                // the next user act opens a fresh session, which starts disarmed.
                // Teardown waits for the old session to finish, so it runs off
                // this thread — it must never delay the next call (or a STOP).
                if let Some(old) = conn.take() {
                    std::thread::spawn(move || drop(old));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wait(rx: Receiver<Reply>) -> Reply {
        rx.recv_timeout(Duration::from_secs(15))
            .expect("reply within 15 s")
    }

    fn tool_result(payload: Value, is_error: bool) -> Value {
        json!({"content": [{"type": "text", "text": payload.to_string()}], "isError": is_error})
    }

    /// A session that accepts lines and never answers (holds both ends).
    fn mute() -> Connector {
        Box::new(|| {
            let (to_server, from_client) = channel::<String>();
            let (to_client, from_server) = channel::<String>();
            let (done_tx, done) = channel::<()>();
            std::thread::spawn(move || {
                for _ in from_client {}
                drop(to_client);
                let _ = done_tx.send(());
            });
            Ok(Pipe {
                to_server,
                from_server,
                done,
            })
        })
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
    fn control_unreachable_session_yields_no_data() {
        // planted failure: a connector that cannot open a session
        let h = McpHandle::spawn(Box::new(|| Err("no session".into())));
        assert!(matches!(
            wait(h.call("lovense_status", json!({}))),
            Reply::Unreachable(_)
        ));
        // planted failure: a session that hangs up at once
        let h = McpHandle::spawn(Box::new(|| {
            let (to_server, _gone) = channel::<String>();
            let (_gone_tx, from_server) = channel::<String>();
            let (_d, done) = channel::<()>();
            Ok(Pipe {
                to_server,
                from_server,
                done,
            })
        }));
        assert!(matches!(
            wait(h.call("lovense_status", json!({}))),
            Reply::Unreachable(_)
        ));
    }

    #[test]
    fn stop_cancels_calls_queued_before_it() {
        // A session that never answers holds the worker for the 4 s
        // timeout, so the second call is still queued when STOP is pressed.
        let h = McpHandle::spawn(mute());
        let first = h.call("lovense_status", json!({}));
        std::thread::sleep(Duration::from_millis(200)); // worker is now blocked on `first`
        let queued = h.call("lovense_preset", json!({"name": "pulse", "time_sec": 3}));
        let _stop = h.stop();
        assert!(matches!(wait(first), Reply::Unreachable(_)));
        assert_eq!(wait(queued), Reply::CancelledByStop);
        // adversarial: a call made after STOP is not cancelled by it
        let after = h.call("lovense_status", json!({}));
        assert_ne!(wait(after), Reply::CancelledByStop);
    }
}
