//! Lana desktop companion for ache — SPIKE (2026-11-28).
//!
//! Interaction grammar (DESIGN.md): REST -> hover BLOOM -> ARMED ->
//! click -> GESTURE (finger-gun) -> PANEL beside her. Hover alone never
//! triggers a device action. Every live action is an MCP `tools/call`
//! to the real ache server over stdio, so ache's decide() gate, master
//! switch, ceiling clamp and synchronous stop apply unchanged — this
//! crate links no ache code and can route around nothing.
//!
//! Spike surface: ache's own mock transport (its default) — simulated
//! devices, named in the panel footer and the status pill.

use std::cell::RefCell;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::rc::Rc;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use slint::ComponentHandle;

slint::include_modules!();

const META: &str = "io.modelcontextprotocol/protocolVersion";
const PROTOCOL_VERSION: &str = "2026-07-28";

// ---------------------------------------------------------------- MCP worker

enum McpReq {
    Call {
        tool: String,
        args: Value,
        reply: Sender<Result<Value, String>>,
    },
}

struct McpHandle {
    tx: Sender<McpReq>,
}

impl McpHandle {
    fn spawn(server: String) -> McpHandle {
        let (tx, rx) = channel::<McpReq>();
        std::thread::spawn(move || mcp_worker(server, rx));
        McpHandle { tx }
    }
    fn call_async(&self, tool: &str, args: Value) -> Receiver<Result<Value, String>> {
        let (rtx, rrx) = channel();
        let _ = self.tx.send(McpReq::Call {
            tool: tool.to_string(),
            args,
            reply: rtx,
        });
        rrx
    }
}

fn meta() -> Value {
    json!({ META: PROTOCOL_VERSION, "io.modelcontextprotocol/clientCapabilities": {} })
}

struct Conn {
    child: Child,
    stdin: ChildStdin,
    lines: Receiver<String>,
    next_id: u64,
    discovered: bool,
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
            let reader = BufReader::new(stdout);
            for line in reader.lines() {
                match line {
                    Ok(l) => {
                        if ltx.send(l).is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
        });
        Ok(Conn {
            child,
            stdin,
            lines: lrx,
            next_id: 1,
            discovered: false,
        })
    }

    fn request(&mut self, method: &str, params: Value) -> Result<Value, String> {
        if self.child.try_wait().ok().flatten().is_some() {
            return Err("ache server process has exited".to_string());
        }
        let id = self.next_id;
        self.next_id += 1;
        let req = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        writeln!(self.stdin, "{req}").map_err(|e| format!("write to ache server failed: {e}"))?;
        self.stdin
            .flush()
            .map_err(|e| format!("flush to ache server failed: {e}"))?;
        let deadline = Instant::now() + Duration::from_secs(4);
        loop {
            let remain = deadline.saturating_duration_since(Instant::now());
            if remain.is_zero() {
                return Err(format!("ache server did not answer {method} within 4 s"));
            }
            let line = self
                .lines
                .recv_timeout(remain)
                .map_err(|_| "ache server closed the connection".to_string())?;
            let v: Value = match serde_json::from_str(&line) {
                Ok(v) => v,
                Err(_) => continue, // not JSON — not our response
            };
            if v.get("id").and_then(Value::as_u64) != Some(id) {
                continue; // notification or someone else's response
            }
            if let Some(err) = v.get("error") {
                return Err(format!("ache server error: {err}"));
            }
            return Ok(v.get("result").cloned().unwrap_or(Value::Null));
        }
    }

    fn call_tool(&mut self, tool: &str, args: Value) -> Result<Value, String> {
        if !self.discovered {
            let mut p = json!({});
            p["_meta"] = meta();
            self.request("server/discover", p)?;
            self.discovered = true;
        }
        let params = json!({"name": tool, "arguments": args, "_meta": meta()});
        let result = self.request("tools/call", params)?;
        // MCP tool result: content[0].text carries the tool's JSON payload.
        let text = result
            .pointer("/content/0/text")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("unexpected ache response shape: {result}"))?;
        Ok(serde_json::from_str(text).unwrap_or_else(|_| json!({"text": text})))
    }
}

fn mcp_worker(server: String, rx: Receiver<McpReq>) {
    let mut conn: Option<Conn> = None;
    while let Ok(McpReq::Call { tool, args, reply }) = rx.recv() {
        if conn.is_none() {
            match Conn::open(&server) {
                Ok(c) => conn = Some(c),
                Err(e) => {
                    let _ = reply.send(Err(e));
                    continue;
                }
            }
        }
        let c = conn.as_mut().expect("conn");
        let out = c.call_tool(&tool, args);
        if out.is_err() {
            conn = None; // drop a broken connection; next call retries fresh
        }
        let _ = reply.send(out);
    }
}

// ---------------------------------------------------------------- formatting

fn fmt_status(v: &Value) -> String {
    let mut lines = Vec::new();
    let get = |k: &str| v.get(k).cloned().unwrap_or(Value::Null);
    lines.push(format!("Master switch: {}", if get("armed").as_bool() == Some(true) { "ARMED" } else { "OFF (safe)" }));
    if let Some(c) = get("intensity_ceiling").as_u64() {
        lines.push(format!("Intensity ceiling: {c}"));
    }
    if let Some(t) = get("transport").as_str() {
        lines.push(format!("Transport: {t}"));
    }
    if let Some(n) = get("note").as_str() {
        lines.push(n.to_string());
    }
    if let Some(p) = get("providers").as_array() {
        lines.push(format!("Providers: {}", p.len()));
        for prov in p {
            let name = prov.get("name").and_then(Value::as_str).unwrap_or("?");
            let kind = prov.get("kind").and_then(Value::as_str).unwrap_or("");
            lines.push(format!("  · {name} {kind}").trim_end().to_string());
        }
    }
    if lines.len() <= 1 {
        lines.push(serde_json::to_string_pretty(v).unwrap_or_default());
    }
    lines.join("\n")
}

fn fmt_devices(v: &Value) -> String {
    let devs = v.get("devices").and_then(Value::as_array);
    match devs {
        Some(list) => {
            let mut lines = vec![format!("{} device(s) known to ache:", list.len())];
            for d in list {
                let name = d.get("name").and_then(Value::as_str).unwrap_or("unnamed");
                let id = d.get("id").and_then(Value::as_str).unwrap_or("?");
                let kind = d.get("type").and_then(Value::as_str)
                    .or_else(|| d.get("kind").and_then(Value::as_str)).unwrap_or("");
                lines.push(format!("· {name}  [{kind}]  {id}"));
            }
            lines.join("\n")
        }
        None => serde_json::to_string_pretty(v).unwrap_or_default(),
    }
}

fn fmt_stop(v: &Value) -> String {
    let sent = v.get("stop_sent").and_then(Value::as_bool);
    let mut lines = vec![match sent {
        Some(true) => "STOP accepted by ache — stop sent to every connected output.".to_string(),
        Some(false) => "STOP recorded by ache (nothing was running).".to_string(),
        None => "STOP call returned.".to_string(),
    }];
    lines.push(String::new());
    lines.push("This went through ache's synchronous stop path — the same one the MCP server enforces for every client. On the mock transport it halts the simulated devices; on real hardware it is the emergency stop.".to_string());
    lines.join("\n")
}

// ---------------------------------------------------------------- UI state

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Idle,
    Gesture { hex: i32, started: Instant, panel_fired: bool },
}

struct Ui {
    hover: bool,
    hover_since: Option<Instant>,
    left_at: Option<Instant>,
    bloomed: bool,
    mode: Mode,
    panel_open: bool,
    pending: Option<(i32, Receiver<Result<Value, String>>)>,
    idle_frame: i32,
    last_frame_at: Instant,
}

impl Ui {
    fn new() -> Ui {
        Ui {
            hover: false,
            hover_since: None,
            left_at: None,
            bloomed: false,
            mode: Mode::Idle,
            panel_open: false,
            pending: None,
            idle_frame: 0,
            last_frame_at: Instant::now(),
        }
    }
}

fn assets_dir() -> PathBuf {
    if let Ok(d) = std::env::var("ACHE_COMPANION_ASSETS") {
        return PathBuf::from(d);
    }
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("assets")
}

fn server_path() -> String {
    if let Ok(s) = std::env::var("ACHE_SERVER") {
        return s;
    }
    let home = std::env::var("HOME").unwrap_or_default();
    format!("{home}/.GH/NTRanch/ache/mcp/target/debug/ache")
}

fn load_strip(ui: &AppWindow, name: &str, rows: i32) {
    let path = assets_dir().join(name);
    match slint::Image::load_from_path(&path) {
        Ok(img) => {
            ui.set_strip(img);
            ui.set_strip_rows(rows);
        }
        Err(e) => eprintln!("strip load failed {path:?}: {e}"),
    }
}

fn open_panel(ui: &AppWindow, st: &mut Ui, hex: i32, mcp: &McpHandle) {
    st.panel_open = true;
    ui.set_panel_open(true);
    match hex {
        0 => {
            ui.set_panel_title("Device status".into());
            ui.set_panel_kind(0);
            ui.set_panel_body("Asking ache…".into());
            st.pending = Some((0, mcp.call_async("lovense_status", json!({}))));
        }
        1 => {
            ui.set_panel_title("Devices".into());
            ui.set_panel_kind(0);
            ui.set_panel_body("Asking ache…".into());
            st.pending = Some((1, mcp.call_async("ache_devices", json!({}))));
        }
        3 => {
            ui.set_panel_title("STOP — all output halted".into());
            ui.set_panel_kind(1);
            ui.set_panel_body("Sending STOP through ache…".into());
            st.pending = Some((3, mcp.call_async("lovense_stop", json!({}))));
        }
        2 => {
            ui.set_panel_title("Patterns".into());
            ui.set_panel_kind(0);
            ui.set_panel_body("Mapped to ache tools lovense_pattern / lovense_preset.\n\nNot wired in this spike — no call was made. When wired, choosing a pattern here sends the call through ache's decide() gate, master switch and ceiling exactly like the live Status, Devices and STOP hexagons.".into());
        }
        4 => {
            ui.set_panel_title("Power (intensity)".into());
            ui.set_panel_kind(0);
            ui.set_panel_body("Mapped to ache tool lovense_function.\n\nNot wired in this spike — no call was made. Intensity is the safety-critical surface: every change must route through ache's decide() gate and ceiling clamp, so it is deliberately not a one-tap hover action until that path is reviewed.".into());
        }
        5 => {
            ui.set_panel_title("Pairing".into());
            ui.set_panel_kind(0);
            ui.set_panel_body("Mapped to ache tool ache_pairing.\n\nNot wired in this spike — no call was made. Pairing changes the trusted-device set, so in the product it gets a deliberate flow of its own, not a one-tap hover action.".into());
        }
        _ => {}
    }
}

fn apply_result(ui: &AppWindow, hex: i32, out: Result<Value, String>) {
    match out {
        Ok(v) => {
            ui.set_panel_kind(if hex == 3 { 1 } else { 0 });
            ui.set_panel_body(
                match hex {
                    0 => fmt_status(&v),
                    1 => fmt_devices(&v),
                    3 => fmt_stop(&v),
                    _ => serde_json::to_string_pretty(&v).unwrap_or_default(),
                }
                .into(),
            );
            if hex == 0 {
                let armed = v.get("armed").and_then(Value::as_bool) == Some(true);
                ui.set_status_line(
                    format!(
                        "ache · mock transport · master {}",
                        if armed { "ARMED" } else { "OFF" }
                    )
                    .into(),
                );
            }
        }
        Err(e) => {
            ui.set_panel_kind(2);
            ui.set_panel_title("ache unreachable".into());
            ui.set_panel_body(
                format!("{e}\n\nNo data is shown — the companion never fabricates device state. Start the ache MCP server and choose the hexagon again.")
                    .into(),
            );
        }
    }
}

fn main() {
    let ui = AppWindow::new().expect("AppWindow");
    let mcp = McpHandle::spawn(server_path());
    let st = Rc::new(RefCell::new(Ui::new()));

    load_strip(&ui, "idle_strip.png", 8);
    ui.set_status_line("hover Lana for the menu".into());

    // ---- callbacks ----
    {
        let st = st.clone();
        ui.on_figure_enter(move || {
            let mut s = st.borrow_mut();
            s.hover = true;
            if s.hover_since.is_none() {
                s.hover_since = Some(Instant::now());
            }
            s.left_at = None;
        });
    }
    {
        let st = st.clone();
        ui.on_figure_exit(move || {
            let mut s = st.borrow_mut();
            s.hover = false;
            s.hover_since = None;
            s.left_at = Some(Instant::now());
        });
    }
    {
        let weak = ui.as_weak();
        let st = st.clone();
        ui.on_figure_clicked(move || {
            let ui = weak.unwrap();
            let mut s = st.borrow_mut();
            s.bloomed = false;
            s.panel_open = false;
            s.mode = Mode::Idle;
            s.pending = None;
            ui.set_bloom(0.0);
            ui.set_panel_open(false);
            load_strip(&ui, "idle_strip.png", 8);
        });
    }
    {
        let weak = ui.as_weak();
        let st = st.clone();
        ui.on_dismiss_clicked(move || {
            let ui = weak.unwrap();
            let mut s = st.borrow_mut();
            s.bloomed = false;
            s.panel_open = false;
            s.mode = Mode::Idle;
            s.pending = None;
            ui.set_bloom(0.0);
            ui.set_panel_open(false);
            load_strip(&ui, "idle_strip.png", 8);
        });
    }
    {
        let weak = ui.as_weak();
        let st = st.clone();
        ui.on_close_panel(move || {
            let ui = weak.unwrap();
            let mut s = st.borrow_mut();
            s.panel_open = false;
            s.pending = None;
            ui.set_panel_open(false);
        });
    }
    {
        let weak = ui.as_weak();
        let st = st.clone();
        ui.on_hex_clicked(move |hex| {
            let ui = weak.unwrap();
            let mut s = st.borrow_mut();
            if !s.bloomed {
                return;
            }
            s.bloomed = false;
            ui.set_bloom(0.0);
            s.mode = Mode::Gesture {
                hex,
                started: Instant::now(),
                panel_fired: false,
            };
            load_strip(&ui, "gun_strip.png", 4);
            ui.set_frame(0);
        });
    }

    // ---- 33 ms tick: dwell/grace timers, strip playback, pending results ----
    let weak = ui.as_weak();
    let timer = slint::Timer::default();
    timer.start(slint::TimerMode::Repeated, Duration::from_millis(33), move || {
        let ui = match weak.upgrade() {
            Some(u) => u,
            None => return,
        };
        let mut s = st.borrow_mut();
        let now = Instant::now();

        // bloom after 120 ms dwell; collapse after 600 ms grace off-figure
        if s.hover && !s.bloomed && s.mode == Mode::Idle && !s.panel_open {
            if let Some(since) = s.hover_since {
                if now.duration_since(since) > Duration::from_millis(120) {
                    s.bloomed = true;
                    ui.set_bloom(1.0);
                }
            }
        }
        if !s.hover && s.bloomed {
            if let Some(left) = s.left_at {
                if now.duration_since(left) > Duration::from_millis(600) {
                    s.bloomed = false;
                    ui.set_bloom(0.0);
                }
            }
        }

        // strip playback
        match s.mode {
            Mode::Idle => {
                if now.duration_since(s.last_frame_at) >= Duration::from_millis(42) {
                    s.last_frame_at = now;
                    s.idle_frame = (s.idle_frame + 1) % 96;
                    ui.set_frame(s.idle_frame);
                }
            }
            Mode::Gesture { hex, started, panel_fired } => {
                let el = now.duration_since(started).as_millis();
                let f = ((el / 42) as i32).min(47);
                ui.set_frame(f);
                if f >= 21 && !panel_fired {
                    s.mode = Mode::Gesture { hex, started, panel_fired: true };
                    open_panel(&ui, &mut s, hex, &mcp);
                }
                if el > 48 * 42 + 250 {
                    s.mode = Mode::Idle;
                    load_strip(&ui, "idle_strip.png", 8);
                }
            }
        }

        // pending MCP result
        if let Some((hex, rx)) = &s.pending {
            match rx.try_recv() {
                Ok(out) => {
                    let hex = *hex;
                    s.pending = None;
                    apply_result(&ui, hex, out);
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    let hex = *hex;
                    s.pending = None;
                    apply_result(&ui, hex, Err("ache worker stopped".to_string()));
                }
            }
        }
    });

    ui.run().expect("run");
}
