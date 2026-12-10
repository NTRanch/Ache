//! The MCP Apps surface's protocol proof (SEP-1865).
//!
//! A scripted client drives the real binary over stdio through
//! two sessions against the default mock configuration:
//! - Session A declares `io.modelcontextprotocol/ui` in its
//!   client capabilities: discover must advertise the extension
//!   back, the status board must be listable and readable as a
//!   `ui://` resource with the Apps MIME type, and
//!   `ache_devices` must carry the `_meta.ui.resourceUri` link
//!   on its `tools/list` definition.
//! - Session B withholds the extension: `ache_devices` must
//!   still return its complete result as ordinary text, BYTE-
//!   IDENTICAL to session A's — the App is an enhancement,
//!   never the only path, and the tool handler never branches
//!   on the client's capabilities.
//!
//! Plus adversarial reads: an unknown `ui://` URI is a typed
//! refusal from the handler, and a URI-less read is refused at
//! the era guard. The board is a read surface: no session here
//! arms anything or calls an output tool.

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use serde_json::{Value, json};

const TIMEOUT: Duration = Duration::from_secs(60);
const BOARD_URI: &str = "ui://ache/status-board";
const APP_MIME_TYPE: &str = "text/html;profile=mcp-app";
const UI_EXTENSION_ID: &str = "io.modelcontextprotocol/ui";

// ---------- scripted client ----------

struct Session {
    stdin: std::process::ChildStdin,
    lines: mpsc::Receiver<String>,
    next_id: i64,
    _child: Child,
}

fn spawn_server() -> Session {
    let mut child = Command::new(env!("CARGO_BIN_EXE_ache"))
        .env_remove("ACHE_MCP_CONFIG")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn ache");
    let stdin = child.stdin.take().expect("stdin");
    let stdout = child.stdout.take().expect("stdout");
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    if tx.send(line.clone()).is_err() {
                        break;
                    }
                }
            }
        }
    });
    Session {
        stdin,
        lines: rx,
        next_id: 0,
        _child: child,
    }
}

fn meta(client_capabilities: Value) -> Value {
    json!({
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientCapabilities": client_capabilities,
    })
}

impl Session {
    fn rpc(&mut self, method: &str, params: Value) -> Value {
        self.next_id += 1;
        let id = self.next_id;
        let frame = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        let mut line = serde_json::to_string(&frame).unwrap();
        line.push('\n');
        self.stdin.write_all(line.as_bytes()).unwrap();
        self.stdin.flush().unwrap();
        loop {
            let line = self
                .lines
                .recv_timeout(TIMEOUT)
                .unwrap_or_else(|_| panic!("no response to {method} within {TIMEOUT:?}"));
            let frame: Value = serde_json::from_str(&line).expect("response is JSON");
            if frame.get("id").and_then(Value::as_i64) == Some(id) {
                return frame;
            }
        }
    }

    fn discover(&mut self, client_capabilities: Value) -> Value {
        let frame = self.rpc(
            "server/discover",
            json!({"_meta": meta(client_capabilities)}),
        );
        assert!(frame.get("result").is_some(), "discover failed: {frame}");
        frame["result"].clone()
    }

    /// The backing tool's raw text result, unparsed — the
    /// degradation comparison is byte-level, not value-level.
    fn call_devices_text(&mut self, client_capabilities: &Value) -> String {
        let frame = self.rpc(
            "tools/call",
            json!({
                "name": "ache_devices",
                "arguments": {},
                "_meta": meta(client_capabilities.clone()),
            }),
        );
        let result = frame
            .get("result")
            .unwrap_or_else(|| panic!("no result: {frame}"));
        assert_ne!(
            result.get("isError").and_then(Value::as_bool),
            Some(true),
            "ache_devices errored: {frame}"
        );
        result["content"][0]["text"]
            .as_str()
            .expect("text content")
            .to_string()
    }
}

// ---------- the two-session proof ----------

#[test]
fn apps_session_negotiates_fetches_and_falls_back() {
    let ui_caps = json!({
        "io.modelcontextprotocol/ui": {"mimeTypes": ["text/html;profile=mcp-app"]}
    });

    // Session A — the client declares the Apps extension.
    let mut a = spawn_server();
    let discovered = a.discover(ui_caps.clone());
    let extensions = &discovered["capabilities"]["extensions"];
    assert_eq!(
        extensions[UI_EXTENSION_ID]["mimeTypes"],
        json!(["text/html;profile=mcp-app"]),
        "discover advertises the Apps extension: {discovered}"
    );
    assert!(
        discovered["capabilities"]["tools"].is_object(),
        "tools capability kept"
    );
    assert!(
        discovered["capabilities"]["resources"].is_object(),
        "resources capability advertised"
    );

    let frame = a.rpc("resources/list", json!({"_meta": meta(ui_caps.clone())}));
    let resources = frame["result"]["resources"]
        .as_array()
        .expect("resources array");
    assert_eq!(resources.len(), 1, "exactly the status-board resource");
    let resource = &resources[0];
    assert_eq!(resource["uri"], BOARD_URI);
    assert_eq!(resource["mimeType"], APP_MIME_TYPE);
    assert_eq!(
        resource["_meta"]["ui"]["csp"]["connectDomains"],
        json!([]),
        "resource _meta.ui carries the no-external-origins CSP"
    );
    assert_eq!(resource["_meta"]["ui"]["csp"]["resourceDomains"], json!([]));
    assert_eq!(resource["_meta"]["ui"]["permissions"], json!({}));

    let frame = a.rpc(
        "resources/read",
        json!({"uri": BOARD_URI, "_meta": meta(ui_caps.clone())}),
    );
    let contents = frame["result"]["contents"]
        .as_array()
        .expect("contents array");
    assert_eq!(contents.len(), 1);
    assert_eq!(contents[0]["mimeType"], APP_MIME_TYPE);
    let html = contents[0]["text"].as_str().expect("html text");
    assert!(
        html.contains("\"state\":\"mock\""),
        "board renders the live mock status: payload present"
    );
    assert!(html.contains("id=\"board-data\""), "payload block present");
    assert!(
        !html.contains("src=\"http"),
        "no external resources: the CSP promise is kept by construction"
    );

    let frame = a.rpc("tools/list", json!({"_meta": meta(ui_caps.clone())}));
    let tools = frame["result"]["tools"].as_array().expect("tools array");
    assert_eq!(tools.len(), 16, "the tool surface is unchanged");
    let devices_tool = tools
        .iter()
        .find(|t| t["name"] == "ache_devices")
        .expect("ache_devices served");
    assert_eq!(
        devices_tool["_meta"]["ui"]["resourceUri"], BOARD_URI,
        "the backing tool's definition links its App resource"
    );

    let devices_a = a.call_devices_text(&ui_caps);
    let parsed: Value = serde_json::from_str(&devices_a).expect("devices text is JSON");
    assert!(
        parsed["count"].as_u64().unwrap_or(0) >= 1,
        "mock discovery reports fixture devices: {devices_a}"
    );
    drop(a);

    // Session B — the client withholds the extension entirely.
    let mut b = spawn_server();
    b.discover(json!({}));
    let devices_b = b.call_devices_text(&json!({}));
    assert_eq!(
        devices_a, devices_b,
        "ache_devices text is byte-identical with and without the extension"
    );
    drop(b);
}

// ---------- adversarial half ----------

#[test]
fn unknown_resource_read_is_a_typed_refusal() {
    let mut s = spawn_server();
    s.discover(json!({}));
    let frame = s.rpc(
        "resources/read",
        json!({"uri": "ui://ache/nope", "_meta": meta(json!({}))}),
    );
    let error = frame.get("error").expect("error frame");
    assert_eq!(error["code"], -32602, "invalid params: {frame}");
    assert!(
        error["message"]
            .as_str()
            .unwrap_or("")
            .contains("unknown resource"),
        "message names the refusal: {frame}"
    );
    drop(s);
}

#[test]
fn read_without_uri_is_refused_at_the_guard() {
    let mut s = spawn_server();
    s.discover(json!({}));
    let frame = s.rpc("resources/read", json!({"_meta": meta(json!({}))}));
    let error = frame.get("error").expect("error frame");
    assert_eq!(error["code"], -32602, "guard params error: {frame}");
    assert_eq!(error["message"], "resources/read requires a uri");
    drop(s);
}
