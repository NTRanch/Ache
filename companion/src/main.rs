//! Lana desktop companion for ache — the commissioned build (2026-11-28),
//! continuing the spike of record (6d3e1fb).
//!
//! Interaction grammar (DESIGN.md): REST -> hover BLOOM -> ARMED ->
//! click -> GESTURE (finger-gun) -> PANEL beside her. Hover alone never
//! triggers a device action. Every action is an MCP `tools/call` to the
//! real ache server over stdio (src/mcp.rs), so ache's decide() gate,
//! master switch, ceiling refusal, watchdog and synchronous stop apply
//! unchanged — this crate links no ache code and can route around nothing.
//!
//! Performance surface (T3, P3 of the Riko->Ache adaptation): the
//! Status panel can play a voice clip (env `ACHE_COMPANION_CLIP`)
//! under the half-duplex handshake in the `ache-performance`
//! satellite — no conversational input is taken while the clip is
//! outstanding (STOP excepted: it is sent on the click and cancels
//! the performance), the surface acknowledges completion when
//! playback ends, and a bounded timeout (clip duration + 1 s)
//! releases the turn if the acknowledgement never comes. The
//! clip's envelope is computed once by the T1 conditioner and fans
//! out to the mouth channel below and to the P1 rumble source
//! stream (env `ACHE_RUMBLE_SOCKET`, best-effort satellite path —
//! never a device path; devices are reached only through ache).
//!
//! Window layer (Owner ruling (c)): a wlr layer-shell surface when the
//! compositor offers one (src/layer.rs) — always on top, clicks pass
//! through everywhere except her figure, the bloom and the panel. Without
//! Wayland/layer-shell (X11, the Xvfb evidence rig) it falls back to the
//! spike's plain window and says so on stderr.

mod layer;
mod mcp;
mod region;

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use slint::{ComponentHandle, ModelRc, VecModel};

use ache_performance::{FanOut, InputVerdict, Performance, Release};

use mcp::{McpHandle, Reply};
use region::Rect;

slint::include_modules!();

const WINDOW: (u32, u32) = (940, 720);
/// Where the .slint view draws her (x, y, w, h) — the strip viewport.
const FIGURE: Rect = (520, 40, 300, 600);
const PANEL: Rect = (36, 96, 424, 500);
/// Bounding box of the full bloom: centre (670, 250), radius 154, hex 78.
const BLOOM_RING: Rect = (
    670 - 154 - 39,
    250 - 154 - 39,
    2 * (154 + 39),
    2 * (154 + 39),
);
const STRIP_CELL: (u32, u32) = (240, 480);
const STRIP_COLS: u32 = 12;
const IDLE_FRAMES: i32 = 96;
const GUN_FRAMES: i32 = 48;
const GUN_FIRE_FRAME: i32 = 21;
const FRAME_MS: u128 = 42;

// Ruling (b) pointer tracking: look.t1 (freeze 9d5c078a… at ruling time;
// re-frozen to 30cb4340… by the clip census repair, 2026-11-30) rendered at five
// yaw stops over the idle loop; stop 0 is the idle strip itself (pixel-equal,
// run-2 control). She shows only real renders — no tilt, warp or crossfade.
const LOOK_STOPS: [f32; 5] = [-1.0, -0.5, 0.0, 0.5, 1.0];
const LOOK_FILES: [&str; 5] = [
    "look-1000_strip.png",
    "look-0500_strip.png",
    "",
    "look+0500_strip.png",
    "look+1000_strip.png",
];
const LOOK_IDLE: usize = 2;
/// Her head's window x; a pointer LOOK_SPAN px either side is full yaw. The
/// pointer is only reported over her and the hexes (bloom x ≈ 497..843), so
/// the outer hex centres (537 / 803) must reach the full stops.
const HEAD_X: f32 = 670.0;
const LOOK_SPAN: f32 = 170.0;
/// Ease time constant toward the target (and back to idle on leave).
const LOOK_TAU_S: f32 = 0.18;

/// Where she wants to look: the pointer while she is bloomed, else straight
/// ahead (idle). Garbage pointer input never becomes a pose.
fn look_target(pointer_x: Option<f32>, tracking: bool) -> f32 {
    match pointer_x {
        Some(x) if tracking && x.is_finite() => ((x - HEAD_X) / LOOK_SPAN).clamp(-1.0, 1.0),
        _ => 0.0,
    }
}

/// Exponential ease: never overshoots, reaches the target in the limit.
fn ease(cur: f32, target: f32, dt_s: f32) -> f32 {
    let k = 1.0 - (-dt_s.max(0.0) / LOOK_TAU_S).exp();
    cur + (target - cur) * k
}

/// Nearest rendered stop, with hysteresis so a value near a boundary does
/// not flicker between two strips.
fn pick_stop(look: f32, current: usize) -> usize {
    let nearest = (0..LOOK_STOPS.len())
        .min_by(|&a, &b| {
            (LOOK_STOPS[a] - look)
                .abs()
                .total_cmp(&(LOOK_STOPS[b] - look).abs())
        })
        .unwrap_or(LOOK_IDLE);
    if nearest != current && (LOOK_STOPS[current] - look).abs() > 0.25 + 0.05 {
        nearest
    } else {
        current
    }
}

const HEX_STATUS: i32 = 0;
const HEX_DEVICES: i32 = 1;
const HEX_PATTERNS: i32 = 2;
const HEX_STOP: i32 = 3;
const HEX_POWER: i32 = 4;
const HEX_PAIRING: i32 = 5;

// ---------------------------------------------------------------- formatting
// Safety strings (ruling (e) fence) are plain and stay plain: STOP, master
// state, ceiling, unreachable/refusal copy.

fn master_word(armed: bool) -> &'static str {
    if armed {
        "ARMED"
    } else {
        "OFF (safe)"
    }
}

fn fmt_status(v: &Value) -> String {
    let mut lines = Vec::new();
    let armed = v.get("armed").and_then(Value::as_bool) == Some(true);
    lines.push(format!("Master switch: {}", master_word(armed)));
    if let Some(c) = v.get("intensity_ceiling").and_then(Value::as_u64) {
        lines.push(format!(
            "Intensity ceiling: {c} (set in ache's config, enforced by ache)"
        ));
    }
    if let Some(t) = v.get("transport").and_then(Value::as_str) {
        lines.push(format!("Transport: {t}"));
    }
    if let Some(a) = v.get("output_active").and_then(Value::as_bool) {
        lines.push(format!("Output active: {}", if a { "yes" } else { "no" }));
    }
    if let Some(w) = v.get("watchdog_secs").and_then(Value::as_u64) {
        let trips = v.get("watchdog_trips").and_then(Value::as_u64).unwrap_or(0);
        lines.push(format!("Watchdog: {w} s window, {trips} trip(s)"));
    }
    if let Some(e) = v.get("last_event").and_then(Value::as_str) {
        lines.push(format!("Last event: {e}"));
    }
    if let Some(n) = v.get("note").and_then(Value::as_str) {
        lines.push(n.to_string());
    }
    if let Some(p) = v.get("providers").and_then(Value::as_object) {
        lines.push(format!("Providers: {}", p.len()));
        for (name, probe) in p {
            let state = probe.get("state").and_then(Value::as_str).unwrap_or("?");
            lines.push(format!("  · {name}: {state}"));
        }
    }
    lines.join("\n")
}

/// T2 Patterns: (button label, ache tool, arguments). Runs are 4 s; the
/// strengths are requests — ache refuses any above its ceiling.
fn pattern_call(i: i32) -> Option<(&'static str, &'static str, Value)> {
    let preset = |label, name| {
        Some((
            label,
            "lovense_preset",
            json!({"name": name, "time_sec": 4}),
        ))
    };
    match i {
        0 => preset("Pulse", "pulse"),
        1 => preset("Wave", "wave"),
        2 => preset("Fireworks", "fireworks"),
        3 => preset("Earthquake", "earthquake"),
        4 => Some((
            "Ramp",
            "lovense_pattern",
            json!({"interval_ms": 400, "strengths": [4, 8, 12, 8, 4], "time_sec": 4}),
        )),
        _ => None,
    }
}

/// T4 Power: (button label, requested strength on ache's unified 0..=20
/// scale). A request, not a promise: ache refuses any request above its
/// ceiling, and the panel shows only what ache reports it sent.
fn power_call(i: i32) -> Option<(&'static str, Value)> {
    let req = |label, strength| {
        Some((
            label,
            json!({"feature": "Vibrate", "strength": strength, "time_sec": 4}),
        ))
    };
    match i {
        0 => req("Low · 5", 5),
        1 => req("Medium · 10", 10),
        2 => req("High · 15", 15),
        3 => req("Full · 20", 20),
        _ => None,
    }
}

/// The ceiling is ache's number from its own status reply, never ours.
fn power_intro(ceiling: Option<u64>) -> String {
    let mut lines = vec![
        "Each button asks ache for Vibrate at that strength for 4 s (lovense_function).".to_string(),
        "ache refuses any request above its intensity ceiling; within it, a request is clamped to the target's range. The result shows what ache actually sent.".into(),
    ];
    lines.push(match ceiling {
        Some(c) => format!("Intensity ceiling: {c} (set in ache's config, enforced by ache)"),
        None => "Intensity ceiling: not reported yet".into(),
    });
    lines.push("Output needs the master switch ARMED (Status panel). While it is OFF, ache refuses and nothing runs.".into());
    lines.join("\n")
}

/// ache's reply to an output call, as ache reported it: the gate's
/// decision, whether it clamped, and the effective values it sent.
fn fmt_output(v: &Value, watchdog_secs: Option<u64>) -> String {
    let clamped = v.pointer("/gate/clamped").and_then(Value::as_bool) == Some(true);
    let mut lines = vec![match v.pointer("/gate/decision").and_then(Value::as_str) {
        Some("allow") if clamped => "ache allowed it, clamped to the target's range.".to_string(),
        Some("allow") => "ache allowed it.".to_string(),
        Some(d) => format!("ache decision: {d}"),
        None => "ache returned no gate decision.".to_string(),
    }];
    if let Some(eff) = v.get("effective").and_then(Value::as_object) {
        lines.push("Sent (as ache reports it):".into());
        for (k, val) in eff {
            if !val.is_null() && val != "" {
                lines.push(format!("  · {k}: {val}"));
            }
        }
    }
    lines.push(match watchdog_secs {
        Some(w) => format!("With no further activity, ache's watchdog stops output after {w} s and turns the master switch OFF."),
        None => "With no further activity, ache's watchdog stops output and turns the master switch OFF.".into(),
    });
    lines.join("\n")
}

fn yes_no(v: &Value, key: &str) -> &'static str {
    match v.get(key).and_then(Value::as_bool) {
        Some(true) => "yes",
        Some(false) => "no",
        None => "not reported",
    }
}

/// T3: ache_pairing status — presence flags only; ache never returns a
/// credential value and the companion never asks for one.
fn fmt_pairing(v: &Value) -> String {
    let mut lines = vec![
        format!("Server API provider enabled: {}", yes_no(v, "enabled")),
        format!("Developer token present: {}", yes_no(v, "token_present")),
        format!("User id present: {}", yes_no(v, "uid_present")),
        format!("Paired: {}", yes_no(v, "paired")),
        format!("QR code issued: {}", yes_no(v, "qr_issued")),
    ];
    if let Some(n) = v
        .get("note")
        .and_then(Value::as_str)
        .filter(|n| !n.is_empty())
    {
        lines.push(n.to_string());
    }
    lines.join("\n")
}

/// T3: ache_pairing request_qr — the invitation exactly as ache returned it.
fn fmt_qr(v: &Value) -> String {
    let mut lines = vec![
        "QR code issued by Lovense through ache. It is an invitation: it pairs nothing by itself."
            .to_string(),
    ];
    match v.pointer("/qr/qr_code").and_then(Value::as_str) {
        Some(q) => lines.push(q.to_string()),
        None => lines.push("ache's reply carried no QR code.".into()),
    }
    if let Some(c) = v.pointer("/qr/code").and_then(Value::as_str) {
        lines.push(format!("Code: {c}"));
    }
    if let Some(n) = v.get("note").and_then(Value::as_str) {
        lines.push(n.to_string());
    }
    lines.join("\n")
}

fn fmt_devices(v: &Value) -> String {
    match v.get("devices").and_then(Value::as_array) {
        Some(list) => {
            let mut lines = vec![format!("{} device(s) known to ache:", list.len())];
            for d in list {
                let name = d.get("name").and_then(Value::as_str).unwrap_or("unnamed");
                let id = d.get("id").and_then(Value::as_str).unwrap_or("?");
                let provider = d.get("provider").and_then(Value::as_str).unwrap_or("");
                lines.push(format!("· {name}  [{provider}]  {id}"));
            }
            lines.join("\n")
        }
        None => serde_json::to_string_pretty(v).unwrap_or_default(),
    }
}

fn fmt_stop(v: &Value) -> String {
    let mut lines = vec![match v.get("stop_sent").and_then(Value::as_bool) {
        Some(true) => "STOP accepted by ache. Stop sent to every connected output.".to_string(),
        Some(false) => "STOP accepted by ache. Nothing had a target to stop.".to_string(),
        None => "STOP call returned.".to_string(),
    }];
    if v.get("armed").and_then(Value::as_bool) == Some(false) {
        lines.push(
            "Master switch: OFF (safe). Output needs a fresh arm from the Status panel.".into(),
        );
    }
    lines.join("\n")
}

// ---------------------------------------------------------------- UI state

/// Which call a reply belongs to, so a stale reply never overwrites a
/// newer panel.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Call {
    Probe,
    Status,
    Devices,
    Stop,
    Arm,
    Disarm,
    /// a device output call (patterns, power) — its reply is ache's gate verdict
    Output,
    Pairing,
    Qr,
}

struct Pending {
    gen: u64,
    call: Call,
    rx: Receiver<Reply>,
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Idle,
    Gesture {
        hex: i32,
        started: Instant,
        panel_fired: bool,
    },
}

struct Ui {
    figure_hover: bool,
    hex_hover: [bool; 6],
    hover_since: Option<Instant>,
    left_at: Option<Instant>,
    bloomed: bool,
    mode: Mode,
    panel_open: bool,
    panel_hex: i32,
    gen: u64,
    pending: Vec<Pending>,
    idle_frame: i32,
    frame: i32,
    last_frame_at: Instant,
    // ruling (b): pointer x (window px) and the eased look value / shown stop
    pointer_x: Option<f32>,
    look: f32,
    look_stop: usize,
    last_tick: Instant,
    // T3 performance surface state
    perf: Performance,
    perf_fan: Option<Rc<FanOut>>,
    perf_epoch: Instant,
    clip_configured: bool,
    withhold_ack: bool,
    // what the server last told us — never guessed
    transport: Option<String>,
    armed: Option<bool>,
    reachable: Option<bool>,
    watchdog_secs: Option<u64>,
    ceiling: Option<u64>,
}

impl Ui {
    fn new() -> Ui {
        Ui {
            figure_hover: false,
            hex_hover: [false; 6],
            hover_since: None,
            left_at: None,
            bloomed: false,
            mode: Mode::Idle,
            panel_open: false,
            panel_hex: -1,
            gen: 0,
            pending: Vec::new(),
            idle_frame: 0,
            frame: 0,
            last_frame_at: Instant::now(),
            pointer_x: None,
            look: 0.0,
            look_stop: LOOK_IDLE,
            last_tick: Instant::now(),
            perf: Performance::new(),
            perf_fan: None,
            perf_epoch: Instant::now(),
            clip_configured: clip_path().is_some(),
            withhold_ack: std::env::var("ACHE_COMPANION_WITHHOLD_ACK")
                .is_ok_and(|v| v == "1"),
            transport: None,
            armed: None,
            reachable: None,
            watchdog_secs: None,
            ceiling: None,
        }
    }

    fn present(&self) -> bool {
        self.figure_hover || self.hex_hover.iter().any(|h| *h)
    }

    fn footer(&self) -> String {
        if self.reachable == Some(false) {
            return "no live surface — ache is not answering".into();
        }
        match self.transport.as_deref() {
            Some("mock") => "surface: ache MCP · transport: mock (simulated devices)".into(),
            Some(t) => format!("surface: ache MCP · transport: {t} (real device path)"),
            None => "surface: ache MCP · transport not reported yet".into(),
        }
    }

    fn status_line(&self) -> String {
        if self.reachable == Some(false) {
            return "ache unreachable".into();
        }
        let t = self.transport.as_deref().unwrap_or("…");
        let base = match self.armed {
            Some(a) => format!("ache · {t} · master {}", if a { "ARMED" } else { "OFF" }),
            None => format!("ache · {t}"),
        };
        if self.perf.is_performing() {
            format!("{base} · performing — input held")
        } else {
            base
        }
    }

    /// Monotonic millisecond clock for the performance handshake.
    fn perf_now_ms(&self) -> u64 {
        self.perf_epoch.elapsed().as_millis() as u64
    }
}

struct Strips {
    idle: slint::Image,
    gun: slint::Image,
    gun_mask: Vec<Vec<Rect>>,
    /// One (strip, mask) per LOOK_STOPS entry; LOOK_IDLE is the idle strip.
    look: Vec<(slint::Image, Vec<Vec<Rect>>)>,
}

/// Load the look stops. If any is missing she does not track at all (every
/// stop is idle) and says so — a partial set would jump between poses.
fn load_look(idle: &slint::Image, idle_mask: &[Vec<Rect>]) -> Vec<(slint::Image, Vec<Vec<Rect>>)> {
    let mut out = Vec::new();
    for (i, file) in LOOK_FILES.iter().enumerate() {
        if i == LOOK_IDLE {
            out.push((idle.clone(), idle_mask.to_vec()));
            continue;
        }
        let (img, mask) = load_strip(file, IDLE_FRAMES as u32);
        if img.size().width == 0 {
            eprintln!("pointer tracking off: {file} missing — she stays on the idle loop");
            return vec![(idle.clone(), idle_mask.to_vec()); LOOK_STOPS.len()];
        }
        out.push((img, mask));
    }
    out
}

/// The voice clip the performance surface plays, if configured
/// (env `ACHE_COMPANION_CLIP`, a WAV path). No clip configured, no
/// performance surface: the Status panel simply has no Play action.
fn clip_path() -> Option<PathBuf> {
    std::env::var("ACHE_COMPANION_CLIP").ok().map(PathBuf::from)
}

/// Stream a rendered rumble event stream to ache's rumble socket in
/// real time (best-effort satellite path, like the T1 bridge's
/// `--socket` mode): a failure here is reported on stderr and never
/// touches the performance or any device — ache's silence-decay law
/// zeroes the source if the stream stops.
fn stream_rumble(stream: String, rate_hz: u32, socket: String) {
    std::thread::spawn(move || {
        use std::io::Write;
        let mut sock = match std::os::unix::net::UnixStream::connect(&socket) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("performance: rumble socket {socket} unreachable: {e}");
                return;
            }
        };
        let step = Duration::from_millis(1000 / u64::from(rate_hz).max(1));
        for line in stream.lines() {
            if sock.write_all(line.as_bytes()).is_err()
                || sock.write_all(b"\n").is_err()
            {
                eprintln!("performance: rumble stream write failed; source will decay");
                return;
            }
            std::thread::sleep(step);
        }
    });
}

/// Begin a performance of the configured clip: compute the envelope
/// ONCE (T1 conditioner, via ache-performance's FanOut), queue the
/// clip under the handshake, fan the one envelope out to the mouth
/// channel (driven in the tick) and the rumble source stream.
fn start_performance(ui: &AppWindow, s: &mut Ui) {
    let Some(path) = clip_path() else { return };
    let now = s.perf_now_ms();
    let bytes = match std::fs::read(&path) {
        Ok(b) => b,
        Err(e) => {
            set_panel(ui, "Voice clip", &format!("cannot read clip {path:?}: {e}"), 2, &[]);
            return;
        }
    };
    let fan = match FanOut::from_wav(&bytes, "riko-voice") {
        Ok(f) => f,
        Err(e) => {
            set_panel(ui, "Voice clip", &format!("clip refused: {e}"), 2, &[]);
            return;
        }
    };
    if let Err(e) = s.perf.queue(fan.duration_ms, now) {
        set_panel(ui, "Voice clip", &format!("cannot queue clip: {e}"), 2, &[]);
        return;
    }
    eprintln!(
        "performance: clip queued ({} ms; timeout bound {} ms)",
        fan.duration_ms,
        fan.duration_ms + ache_performance::TIMEOUT_MARGIN_MS
    );
    if let Ok(socket) = std::env::var("ACHE_RUMBLE_SOCKET") {
        stream_rumble(fan.rumble_stream.clone(), fan.rate_hz, socket);
    }
    s.perf_fan = Some(Rc::new(fan));
    ui.set_performing(true);
    ui.set_input_held(true);
    ui.set_mouth(0.0);
    ui.set_status_line(s.status_line().into());
    set_panel(
        ui,
        "Voice clip",
        "Performing the clip. Input is held until she finishes; STOP cancels at once.",
        0,
        &[],
    );
}

/// End a performance (completion, timeout, or STOP cancel): the
/// mouth rests, the hold lifts, the status line tells the truth.
fn end_performance(ui: &AppWindow, s: &mut Ui, how: &str) {
    s.perf_fan = None;
    ui.set_performing(false);
    ui.set_input_held(false);
    ui.set_mouth(0.0);
    ui.set_status_line(s.status_line().into());
    eprintln!("performance: {how}");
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

fn load_strip(name: &str, frames: u32) -> (slint::Image, Vec<Vec<Rect>>) {
    let path = assets_dir().join(name);
    let img = slint::Image::load_from_path(&path).unwrap_or_else(|e| {
        eprintln!("strip load failed {path:?}: {e}");
        slint::Image::default()
    });
    // Her alpha drives the input region; without pixels, the whole figure
    // rectangle is live (never less than her).
    let mask = match img.to_rgba8() {
        Some(px) => region::strip_spans(
            px.as_bytes(),
            px.width(),
            STRIP_CELL,
            STRIP_COLS,
            frames,
            FIGURE,
        ),
        None => vec![vec![FIGURE]; frames as usize],
    };
    (img, mask)
}

/// T5 (ruling (e)): one line of hers per panel, chosen by rule from what
/// ache reported, shown apart from the body and labelled as UI copy. Never
/// when ache is unreachable; never carries a safety fact (master state,
/// STOP, ceiling, refusal) — those stay in the plain body.
fn lana_line(hex: i32, transport: Option<&str>, reachable: Option<bool>) -> Option<&'static str> {
    if reachable == Some(false) {
        return None;
    }
    match (hex, transport) {
        (HEX_STATUS, Some("mock")) => Some("Nothing's connected — I'm just the messenger."), // DESIGN §5, verbatim
        (HEX_STATUS, Some(_)) => Some("Real wire this time. Still just the messenger."),
        (HEX_DEVICES, Some("mock")) => Some("All fixtures. Nobody's actually here."),
        (HEX_DEVICES, Some(_)) => Some("These ones are real. Treat them kindly."),
        (HEX_PATTERNS, Some(_)) => Some("Pick a rhythm. I'll pass it along."),
        (HEX_POWER, Some(_)) => Some("You ask, ache decides. I just point."),
        (HEX_PAIRING, Some(_)) => Some("Pairing finishes on your phone. I only fetch the invite."),
        _ => None,
    }
}

fn set_voice(ui: &AppWindow, s: &Ui, hex: i32) {
    ui.set_panel_voice(
        lana_line(hex, s.transport.as_deref(), s.reachable)
            .unwrap_or("")
            .into(),
    );
}

/// Every panel change clears her line first: a safety panel can never
/// inherit one. Only the set_voice() call sites add it back.
fn set_panel(ui: &AppWindow, title: &str, body: &str, kind: i32, actions: &[(&str, bool)]) {
    ui.set_panel_voice("".into());
    ui.set_panel_title(title.into());
    ui.set_panel_body(body.into());
    ui.set_panel_kind(kind);
    let model: Vec<PanelAction> = actions
        .iter()
        .map(|(label, danger)| PanelAction {
            label: (*label).into(),
            danger: *danger,
        })
        .collect();
    ui.set_panel_actions(ModelRc::new(VecModel::from(model)));
}

fn master_actions(armed: Option<bool>) -> Vec<(&'static str, bool)> {
    match armed {
        Some(true) => vec![("Disarm", false)],
        Some(false) => vec![("Arm master", false)],
        None => vec![],
    }
}

/// Every panel's buttons, from one place.
fn panel_actions(hex: i32, armed: Option<bool>, clip: bool) -> Vec<(&'static str, bool)> {
    match hex {
        HEX_STATUS => {
            let mut v = master_actions(armed);
            if clip {
                v.push(("Play voice clip", false));
            }
            v
        }
        HEX_PATTERNS => (0..5)
            .filter_map(pattern_call)
            .map(|(label, _, _)| (label, false))
            .collect(),
        HEX_PAIRING => vec![("Request QR code", false)],
        HEX_POWER => (0..4)
            .filter_map(power_call)
            .map(|(label, _)| (label, false))
            .collect(),
        _ => vec![],
    }
}

fn open_panel(ui: &AppWindow, s: &mut Ui, hex: i32, mcp: &McpHandle) {
    s.panel_open = true;
    s.panel_hex = hex;
    s.gen += 1;
    ui.set_panel_open(true);
    let gen = s.gen;
    match hex {
        HEX_STATUS => {
            set_panel(ui, "Device status", "Asking ache…", 0, &[]);
            s.pending.push(Pending { gen, call: Call::Status, rx: mcp.call("lovense_status", json!({})) });
        }
        HEX_DEVICES => {
            set_panel(ui, "Devices", "Asking ache…", 0, &[]);
            s.pending.push(Pending { gen, call: Call::Devices, rx: mcp.call("ache_devices", json!({})) });
        }
        HEX_PATTERNS => set_panel(
            ui,
            "Patterns",
            "Each button runs for 4 s through ache's gate (lovense_preset; Ramp is lovense_pattern).\n\nOutput needs the master switch ARMED (Status panel). While it is OFF, ache refuses and nothing runs.",
            0,
            &panel_actions(HEX_PATTERNS, s.armed, s.clip_configured),
        ),
        HEX_POWER => set_panel(ui, "Power (intensity)", &power_intro(s.ceiling), 0, &panel_actions(HEX_POWER, s.armed, s.clip_configured)),
        HEX_PAIRING => {
            set_panel(ui, "Pairing", "Asking ache…", 0, &[]);
            s.pending.push(Pending { gen, call: Call::Pairing, rx: mcp.call("ache_pairing", json!({"action": "status"})) });
        }
        _ => {}
    }
    if hex == HEX_PATTERNS || hex == HEX_POWER {
        set_voice(ui, s, hex); // intro panels: no call, her line goes with the intro
    }
    ui.set_footer(s.footer().into());
}

/// STOP preempts: the call goes out on the click, before any gesture or
/// panel animation, and supersedes every call queued before it.
fn stop_now(ui: &AppWindow, s: &mut Ui, mcp: &McpHandle) {
    if s.perf.cancel() {
        end_performance(ui, s, "cancelled by STOP");
    }
    let rx = mcp.stop();
    s.gen += 1;
    s.pending.retain(|p| p.call == Call::Probe);
    s.pending.push(Pending {
        gen: s.gen,
        call: Call::Stop,
        rx,
    });
    s.panel_open = true;
    s.panel_hex = HEX_STOP;
    ui.set_panel_open(true);
    set_panel(ui, "STOP", "Sending STOP through ache…", 1, &[]);
    ui.set_footer(s.footer().into());
}

fn apply_reply(ui: &AppWindow, s: &mut Ui, p: &Pending, reply: Reply, mcp: &McpHandle) {
    // Server facts update the pill and footer whatever panel is showing.
    match &reply {
        Reply::Data(v) => {
            s.reachable = Some(true);
            if let Some(t) = v.get("transport").and_then(Value::as_str) {
                s.transport = Some(t.to_string());
            }
            if let Some(a) = v.get("armed").and_then(Value::as_bool) {
                s.armed = Some(a);
            }
            if let Some(w) = v.get("watchdog_secs").and_then(Value::as_u64) {
                s.watchdog_secs = Some(w);
            }
            if let Some(c) = v.get("intensity_ceiling").and_then(Value::as_u64) {
                s.ceiling = Some(c);
            }
        }
        Reply::Refused { .. } => s.reachable = Some(true),
        Reply::Unreachable(_) => {
            s.reachable = Some(false);
            s.armed = None; // unknown, not "off": we cannot see the server
        }
        Reply::CancelledByStop => {}
    }
    ui.set_status_line(s.status_line().into());
    ui.set_footer(s.footer().into());

    if p.call == Call::Probe || p.gen != s.gen || !s.panel_open {
        return;
    }
    match reply {
        // A STOP nobody confirmed must say exactly that (safety string, plain).
        Reply::Unreachable(e) if p.call == Call::Stop => set_panel(
            ui,
            "STOP not confirmed",
            &format!("{e}\n\nache did not answer, so this STOP was NOT confirmed. The companion has no other path to any device. If a device may still be running, switch it off at the device."),
            2,
            &[],
        ),
        Reply::Unreachable(e) => set_panel(
            ui,
            "ache unreachable",
            &format!("{e}\n\nNo data is shown — the companion never fabricates device state. Start the ache MCP server and choose the hexagon again."),
            2,
            &[],
        ),
        Reply::CancelledByStop => set_panel(
            ui,
            "Cancelled",
            "STOP was pressed before this was sent. Nothing from it went to ache.",
            0,
            &[],
        ),
        Reply::Refused { code, message } => {
            // the panel keeps its buttons: arm, then try again
            let title = ui.get_panel_title();
            set_panel(ui, &title, &format!("ache refused: {code}\n{message}"), 0, &panel_actions(s.panel_hex, s.armed, s.clip_configured));
        }
        Reply::Data(v) => match p.call {
            Call::Status => {
                set_panel(ui, "Device status", &fmt_status(&v), 0, &master_actions(s.armed));
                set_voice(ui, s, HEX_STATUS);
            }
            Call::Devices => {
                set_panel(ui, "Devices", &fmt_devices(&v), 0, &[]);
                set_voice(ui, s, HEX_DEVICES);
            }
            Call::Stop => set_panel(ui, "STOP", &fmt_stop(&v), 1, &[]),
            Call::Arm | Call::Disarm => {
                // Show the server's whole state after the act, not our belief.
                set_panel(ui, "Device status", "Asking ache…", 0, &[]);
                s.pending.push(Pending { gen: s.gen, call: Call::Status, rx: mcp.call("lovense_status", json!({})) });
            }
            Call::Pairing | Call::Qr => {
                let body = if p.call == Call::Qr { fmt_qr(&v) } else { fmt_pairing(&v) };
                set_panel(ui, "Pairing", &body, 0, &panel_actions(HEX_PAIRING, s.armed, s.clip_configured));
                set_voice(ui, s, HEX_PAIRING);
            }
            Call::Output => {
                let title = ui.get_panel_title();
                set_panel(ui, &title, &fmt_output(&v, s.watchdog_secs), 0, &panel_actions(s.panel_hex, s.armed, s.clip_configured));
            }
            Call::Probe => {}
        },
    }
}

fn panel_action(ui: &AppWindow, s: &mut Ui, index: i32, mcp: &McpHandle) {
    if !s.panel_open {
        return;
    }
    // T3: the Play voice clip action sits after the master switch on
    // the Status panel. Starting a performance is conversational
    // input: while a clip is outstanding it is held like the rest.
    if s.panel_hex == HEX_STATUS
        && s.clip_configured
        && index == master_actions(s.armed).len() as i32
    {
        if s.perf.try_input(s.perf_now_ms()) == InputVerdict::Held {
            eprintln!("performance: Play held — a clip is outstanding");
            return;
        }
        start_performance(ui, s);
        return;
    }
    // T3 input hold: while a clip performs, panel actions are held —
    // except the stop-class ones (Disarm on the Status panel; STOP
    // itself never reaches this function, it goes through stop_now).
    if s.perf.is_performing() {
        let stop_class =
            s.panel_hex == HEX_STATUS && index == 0 && s.armed == Some(true);
        if !stop_class {
            eprintln!("performance: panel action held — a clip is outstanding");
            ui.set_status_line(s.status_line().into());
            return;
        }
    }
    if s.panel_hex == HEX_STATUS && index == 0 {
        // The master switch lives here and only here (ruling (a)).
        let (call, tool) = match s.armed {
            Some(false) => (Call::Arm, "lovense_arm"),
            Some(true) => (Call::Disarm, "lovense_disarm"),
            None => return,
        };
        s.gen += 1;
        set_panel(
            ui,
            "Device status",
            if call == Call::Arm {
                "Arming…"
            } else {
                "Disarming…"
            },
            0,
            &[],
        );
        s.pending.push(Pending {
            gen: s.gen,
            call,
            rx: mcp.call(tool, json!({})),
        });
        return;
    }
    if s.panel_hex == HEX_PATTERNS {
        let Some((label, tool, args)) = pattern_call(index) else {
            return;
        };
        s.gen += 1;
        set_panel(ui, "Patterns", &format!("{label}: asking ache…"), 0, &[]);
        s.pending.push(Pending {
            gen: s.gen,
            call: Call::Output,
            rx: mcp.call(tool, args),
        });
        return;
    }
    if s.panel_hex == HEX_POWER {
        let Some((label, args)) = power_call(index) else {
            return;
        };
        s.gen += 1;
        set_panel(
            ui,
            "Power (intensity)",
            &format!("{label}: asking ache…"),
            0,
            &[],
        );
        s.pending.push(Pending {
            gen: s.gen,
            call: Call::Output,
            rx: mcp.call("lovense_function", args),
        });
        return;
    }
    if s.panel_hex == HEX_PAIRING && index == 0 {
        // an explicit operator act: an invitation, never device output
        s.gen += 1;
        set_panel(ui, "Pairing", "Asking ache for a QR code…", 0, &[]);
        s.pending.push(Pending {
            gen: s.gen,
            call: Call::Qr,
            rx: mcp.call("ache_pairing", json!({"action": "request_qr"})),
        });
    }
}

fn dismiss(ui: &AppWindow, s: &mut Ui, strips: &Strips) {
    s.bloomed = false;
    s.panel_open = false;
    s.panel_hex = -1;
    s.mode = Mode::Idle;
    s.look = 0.0;
    s.look_stop = LOOK_IDLE;
    ui.set_bloom(0.0);
    ui.set_panel_open(false);
    ui.set_strip(strips.idle.clone());
    ui.set_strip_rows(8);
}

fn select_window_layer(shared: &Rc<layer::Shared>) -> bool {
    // Only an explicit Wayland session gets a layer surface; never guess a
    // socket (that could land her on a desktop nobody asked for).
    if std::env::var_os("WAYLAND_DISPLAY").is_none() {
        eprintln!(
            "window layer: plain window (no WAYLAND_DISPLAY) — no always-on-top, no click-through"
        );
        return false;
    }
    match layer::LayerPlatform::new(WINDOW, shared.clone()) {
        Ok(platform) => match slint::platform::set_platform(Box::new(platform)) {
            Ok(()) => {
                eprintln!("window layer: layer-shell (Top, bottom-right, input region = her + bloom + panel)");
                true
            }
            Err(e) => {
                eprintln!("window layer: plain window — set_platform failed: {e}");
                false
            }
        },
        Err(e) => {
            eprintln!("window layer: plain window — layer-shell unavailable: {e}");
            false
        }
    }
}

fn main() {
    let shared = Rc::new(layer::Shared::default());
    let layer_mode = select_window_layer(&shared);

    let ui = AppWindow::new().expect("AppWindow");
    let mcp = Rc::new(McpHandle::spawn(server_path()));
    let st = Rc::new(RefCell::new(Ui::new()));

    let (idle, idle_mask) = load_strip("idle_strip.png", IDLE_FRAMES as u32);
    let (gun, gun_mask) = load_strip("gun_strip.png", GUN_FRAMES as u32);
    let look = load_look(&idle, &idle_mask);
    let strips = Rc::new(Strips {
        idle,
        gun,
        gun_mask,
        look,
    });
    ui.set_strip(strips.idle.clone());
    ui.set_strip_rows(8);

    // Learn transport and master state from the server itself (read-only).
    {
        let mut s = st.borrow_mut();
        s.pending.push(Pending {
            gen: 0,
            call: Call::Probe,
            rx: mcp.call("lovense_status", json!({})),
        });
        ui.set_status_line("hover Lana for the menu".into());
        ui.set_footer(s.footer().into());
    }

    // ---- callbacks ----
    {
        let st = st.clone();
        ui.on_figure_enter(move || {
            let mut s = st.borrow_mut();
            s.figure_hover = true;
        });
    }
    {
        let st = st.clone();
        ui.on_figure_exit(move || {
            st.borrow_mut().figure_hover = false;
        });
    }
    {
        let st = st.clone();
        ui.on_pointer_x(move |x| {
            st.borrow_mut().pointer_x = Some(x);
        });
    }
    {
        let st = st.clone();
        ui.on_hex_hover(move |hex, on| {
            if let Some(h) = st.borrow_mut().hex_hover.get_mut(hex as usize) {
                *h = on;
            }
        });
    }
    for cb in 0..3 {
        let weak = ui.as_weak();
        let st = st.clone();
        let strips = strips.clone();
        let f = move || {
            let ui = weak.unwrap();
            let mut s = st.borrow_mut();
            if cb == 2 {
                // ✕ closes the panel only
                s.panel_open = false;
                s.panel_hex = -1;
                ui.set_panel_open(false);
            } else {
                dismiss(&ui, &mut s, &strips);
            }
        };
        match cb {
            0 => ui.on_figure_clicked(f),
            1 => ui.on_dismiss_clicked(f),
            _ => ui.on_close_panel(f),
        }
    }
    {
        let weak = ui.as_weak();
        let st = st.clone();
        let mcp = mcp.clone();
        ui.on_panel_action(move |i| {
            let ui = weak.unwrap();
            panel_action(&ui, &mut st.borrow_mut(), i, &mcp);
        });
    }
    {
        let weak = ui.as_weak();
        let st = st.clone();
        let mcp = mcp.clone();
        let strips = strips.clone();
        ui.on_hex_clicked(move |hex| {
            let ui = weak.unwrap();
            let mut s = st.borrow_mut();
            if !s.bloomed {
                return;
            }
            // T3 input hold: a hex click is conversational input and
            // is held while a clip performs — STOP excepted, always.
            if hex != HEX_STOP
                && s.perf.try_input(s.perf_now_ms()) == InputVerdict::Held
            {
                eprintln!("performance: hex click held — a clip is outstanding");
                ui.set_status_line(s.status_line().into());
                return;
            }
            s.bloomed = false;
            ui.set_bloom(0.0);
            if hex == HEX_STOP {
                stop_now(&ui, &mut s, &mcp);
            }
            s.mode = Mode::Gesture {
                hex,
                started: Instant::now(),
                panel_fired: hex == HEX_STOP,
            };
            ui.set_strip(strips.gun.clone());
            ui.set_strip_rows(4);
            ui.set_frame(0);
        });
    }

    // ---- 33 ms tick: dwell/grace timers, strip playback, replies, input region ----
    let weak = ui.as_weak();
    let timer = slint::Timer::default();
    timer.start(
        slint::TimerMode::Repeated,
        Duration::from_millis(33),
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let mut s = st.borrow_mut();
            let now = Instant::now();

            // presence: bloom after 120 ms dwell; collapse after 600 ms grace.
            // The bloom may open over a panel: STOP stays one hover away in
            // every state except mid-gesture.
            let present = s.present();
            if present {
                s.left_at = None;
                if s.hover_since.is_none() {
                    s.hover_since = Some(now);
                }
            } else {
                s.hover_since = None;
                if s.left_at.is_none() {
                    s.left_at = Some(now);
                }
            }
            if present
                && !s.bloomed
                && s.mode == Mode::Idle
                && s.hover_since
                    .is_some_and(|t| now.duration_since(t) > Duration::from_millis(120))
            {
                s.bloomed = true;
                ui.set_bloom(1.0);
            }
            if !present
                && s.bloomed
                && s.left_at
                    .is_some_and(|t| now.duration_since(t) > Duration::from_millis(600))
            {
                s.bloomed = false;
                ui.set_bloom(0.0);
            }

            // clicked elsewhere (layer-shell: keyboard focus moved away)
            if shared.focus_lost.replace(false) && (s.panel_open || s.bloomed) {
                dismiss(&ui, &mut s, &strips);
            }

            // ruling (b): in bloom her eyes/head follow the pointer; otherwise
            // (and on leave) she eases back to idle. Only rendered stops show.
            let dt = now.duration_since(s.last_tick).as_secs_f32();
            s.last_tick = now;
            if s.mode == Mode::Idle {
                let target = look_target(s.pointer_x, s.bloomed);
                s.look = ease(s.look, target, dt);
                let stop = pick_stop(s.look, s.look_stop);
                if stop != s.look_stop {
                    // evidence marker: which real render is on screen, and why
                    eprintln!(
                        "look: stop {:+} (look {:+.2}, pointer x {:?}, bloomed {})",
                        LOOK_STOPS[stop], s.look, s.pointer_x, s.bloomed
                    );
                    s.look_stop = stop;
                    ui.set_strip(strips.look[stop].0.clone());
                }
            }

            // T3 performance: while a clip is outstanding, the
            // mouth channel follows the one computed envelope; the
            // surface acknowledges completion when playback ends
            // (elapsed >= duration), and the bounded timeout
            // releases the turn if that ack never comes (the
            // ACHE_COMPANION_WITHHOLD_ACK=1 gate control withholds
            // it deliberately).
            if s.perf.is_performing() {
                let now_ms = s.perf_now_ms();
                let elapsed = s.perf.elapsed_ms(now_ms).unwrap_or(0);
                let duration = s.perf_fan.as_ref().map(|f| f.duration_ms).unwrap_or(0);
                if let Some(fan) = s.perf_fan.clone() {
                    ui.set_mouth(fan.mouth_at(elapsed) as f32);
                }
                if elapsed >= duration && !s.withhold_ack {
                    if let Some(Release::Completed { at_ms }) = s.perf.acknowledge(now_ms) {
                        end_performance(&ui, &mut s, &format!("completed (ack at {at_ms} ms)"));
                    }
                } else if let Some(Release::Timeout { bound_ms, .. }) = s.perf.poll(now_ms) {
                    end_performance(
                        &ui,
                        &mut s,
                        &format!("timeout release at bound {bound_ms} ms — surface never acknowledged"),
                    );
                }
            }

            // strip playback
            match s.mode {
                Mode::Idle => {
                    if now.duration_since(s.last_frame_at).as_millis() >= FRAME_MS {
                        s.last_frame_at = now;
                        s.idle_frame = (s.idle_frame + 1) % IDLE_FRAMES;
                        s.frame = s.idle_frame;
                        ui.set_frame(s.frame);
                    }
                }
                Mode::Gesture {
                    hex,
                    started,
                    panel_fired,
                } => {
                    let el = now.duration_since(started).as_millis();
                    s.frame = ((el / FRAME_MS) as i32).min(GUN_FRAMES - 1);
                    ui.set_frame(s.frame);
                    if s.frame >= GUN_FIRE_FRAME && !panel_fired {
                        s.mode = Mode::Gesture {
                            hex,
                            started,
                            panel_fired: true,
                        };
                        open_panel(&ui, &mut s, hex, &mcp);
                    }
                    if el > GUN_FRAMES as u128 * FRAME_MS + 250 {
                        s.mode = Mode::Idle;
                        s.look = 0.0;
                        s.look_stop = LOOK_IDLE;
                        ui.set_strip(strips.idle.clone());
                        ui.set_strip_rows(8);
                    }
                }
            }

            // replies
            let mut i = 0;
            while i < s.pending.len() {
                let got = match s.pending[i].rx.try_recv() {
                    Ok(r) => Some(r),
                    Err(TryRecvError::Empty) => None,
                    Err(TryRecvError::Disconnected) => {
                        Some(Reply::Unreachable("ache worker stopped".into()))
                    }
                };
                match got {
                    Some(reply) => {
                        let p = s.pending.remove(i);
                        apply_reply(&ui, &mut s, &p, reply, &mcp);
                    }
                    None => i += 1,
                }
            }

            // input region: her current frame's alpha + bloom + panel
            if layer_mode {
                let gesture = matches!(s.mode, Mode::Gesture { .. });
                let mask = if gesture {
                    &strips.gun_mask
                } else {
                    &strips.look[s.look_stop].1
                };
                let mut rects = mask
                    .get(s.frame as usize)
                    .cloned()
                    .unwrap_or_else(|| vec![FIGURE]);
                if s.bloomed {
                    rects.push(BLOOM_RING);
                }
                if s.panel_open {
                    rects.push(PANEL);
                }
                shared.set_input(rects);
            }
        },
    );

    ui.run().expect("run");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_line_names_the_input_hold_while_performing() {
        // T3: the hold is visible, named on the surface's own line.
        let mut s = Ui::new();
        assert!(!s.status_line().contains("input held"));
        s.perf.queue(2_000, s.perf_now_ms()).unwrap();
        assert!(s.status_line().contains("performing — input held"));
        s.perf.cancel();
        assert!(!s.status_line().contains("input held"));
    }

    #[test]
    fn footer_names_the_transport_the_server_reported() {
        let mut s = Ui::new();
        s.reachable = Some(true);
        s.transport = Some("mock".into());
        assert!(s.footer().contains("transport: mock (simulated devices)"));
        s.transport = Some("real".into());
        assert!(s.footer().contains("transport: real"));
        assert!(!s.footer().contains("simulated"));
    }

    #[test]
    fn footer_never_describes_a_live_surface_when_none_is_live() {
        // the spike nit: static footer showed "ache MCP · mock" while unreachable
        let mut s = Ui::new();
        s.transport = Some("mock".into()); // stale knowledge from earlier
        s.reachable = Some(false);
        assert!(!s.footer().contains("surface: ache MCP"));
        assert!(!s.footer().contains("mock"));
        assert_eq!(s.status_line(), "ache unreachable");
    }

    #[test]
    fn unknown_master_state_is_never_shown_as_off() {
        let mut s = Ui::new();
        s.reachable = Some(true);
        s.transport = Some("mock".into());
        assert!(
            !s.status_line().contains("OFF"),
            "no reply yet: unknown, not off"
        );
        assert!(
            master_actions(None).is_empty(),
            "no arm button without a known state"
        );
        s.armed = Some(false);
        assert!(s.status_line().ends_with("master OFF"));
        assert_eq!(master_actions(Some(false))[0].0, "Arm master");
        assert_eq!(master_actions(Some(true))[0].0, "Disarm");
    }

    #[test]
    fn presence_counts_hexes_as_with_her() {
        let mut s = Ui::new();
        assert!(!s.present());
        s.hex_hover[4] = true;
        assert!(s.present(), "pointer on a hex is still with her");
        s.hex_hover[4] = false;
        s.figure_hover = true;
        assert!(s.present());
    }

    #[test]
    fn bloom_ring_covers_every_hex_at_full_bloom() {
        let dirs = [
            (0.0, -1.0),
            (0.866, -0.5),
            (0.866, 0.5),
            (0.0, 1.0),
            (-0.866, 0.5),
            (-0.866, -0.5),
        ];
        let (rx, ry, rw, rh) = BLOOM_RING;
        for (dx, dy) in dirs {
            let cx = 670.0 + dx * 154.0;
            let cy = 250.0 + dy * 154.0;
            assert!(cx - 39.0 >= rx as f64 && cx + 39.0 <= (rx + rw) as f64);
            assert!(cy - 39.0 >= ry as f64 && cy + 39.0 <= (ry + rh) as f64);
        }
    }

    #[test]
    fn look_follows_the_pointer_side_only_in_bloom() {
        // validation: left of her head -> negative stop (screen-left, judged on
        // look/test/sheet_f0000.png), right -> positive, far -> clamped full
        assert!(look_target(Some(HEAD_X - 100.0), true) < 0.0);
        assert!(look_target(Some(HEAD_X + 100.0), true) > 0.0);
        assert_eq!(look_target(Some(0.0), true), -1.0);
        assert_eq!(look_target(Some(5000.0), true), 1.0);
        // the side hexes (Pairing/Power left at x 537, Devices/Patterns right
        // at 803) reach the full ±1 renders
        assert_eq!(pick_stop(look_target(Some(537.0), true), LOOK_IDLE), 0);
        assert_eq!(pick_stop(look_target(Some(803.0), true), LOOK_IDLE), 4);
        // adversarial: not bloomed -> idle even with a pointer; no pointer -> idle
        assert_eq!(look_target(Some(0.0), false), 0.0);
        assert_eq!(look_target(None, true), 0.0);
        // adversarial: garbage pointer input never becomes a pose
        assert_eq!(look_target(Some(f32::NAN), true), 0.0);
        assert_eq!(look_target(Some(f32::INFINITY), true), 0.0);
    }

    #[test]
    fn look_eases_back_to_idle_without_overshoot() {
        let mut v = 1.0;
        let mut prev = v;
        for _ in 0..60 {
            v = ease(v, 0.0, 0.033);
            assert!(v >= 0.0 && v <= prev, "monotone, never past idle");
            prev = v;
        }
        assert!(v < 0.01, "back at idle within 2 s, got {v}");
        // adversarial: a clock that ran backwards does not move her
        assert_eq!(ease(0.4, 1.0, -1.0), 0.4);
        // adversarial: a huge stall lands on the target, not beyond it
        assert!((ease(0.0, -1.0, 100.0) + 1.0).abs() < 1e-6);
    }

    #[test]
    fn look_stop_picks_nearest_render_with_hysteresis() {
        assert_eq!(pick_stop(0.0, LOOK_IDLE), LOOK_IDLE);
        assert_eq!(pick_stop(-1.0, LOOK_IDLE), 0);
        assert_eq!(pick_stop(1.0, LOOK_IDLE), 4);
        assert_eq!(pick_stop(0.45, LOOK_IDLE), 3);
        // adversarial: hovering just past the 0.25 boundary does not flicker
        assert_eq!(pick_stop(0.27, LOOK_IDLE), LOOK_IDLE);
        assert_eq!(pick_stop(0.23, 3), 3);
        assert_eq!(pick_stop(0.31, LOOK_IDLE), 3);
        // only real stops exist: the idle strip is the 0 stop
        assert_eq!(LOOK_STOPS[LOOK_IDLE], 0.0);
        assert_eq!(LOOK_FILES[LOOK_IDLE], "");
    }

    #[test]
    fn output_panel_shows_what_ache_sent_not_what_was_asked() {
        let reply = json!({"sent": true, "gate": {"decision": "allow", "clamped": true},
                           "effective": {"strengths": [4, 8, 8], "time_sec": 4, "toy": ""}});
        let t = fmt_output(&reply, Some(5));
        assert!(t.starts_with("ache allowed it, clamped to the target's range."));
        assert!(
            t.contains("strengths: [4,8,8]"),
            "server's effective values: {t}"
        );
        assert!(!t.contains("12"), "the request (12) is never shown as sent");
        assert!(t.contains("after 5 s"), "watchdog window is ache's number");
        // adversarial: clamped is claimed only when ache says so
        let unclamped = json!({"gate": {"decision": "allow", "clamped": false}, "effective": {}});
        assert!(!fmt_output(&unclamped, None).contains("clamped"));
        // adversarial: no gate object is not dressed up as an allow
        assert!(fmt_output(&json!({}), None).starts_with("ache returned no gate decision."));
    }

    #[test]
    fn master_switch_lives_on_the_status_panel_only() {
        // ruling (a): no other panel carries Arm/Disarm
        for hex in [HEX_DEVICES, HEX_PATTERNS, HEX_STOP, HEX_POWER, HEX_PAIRING] {
            for armed in [None, Some(false), Some(true)] {
                for (label, _) in panel_actions(hex, armed, false) {
                    assert!(
                        !label.contains("Arm") && !label.contains("Disarm"),
                        "{hex}: {label}"
                    );
                }
            }
        }
        assert_eq!(panel_actions(HEX_PATTERNS, None, false).len(), 5);
    }

    #[test]
    fn pattern_calls_are_bounded_output_tools_only() {
        for i in 0..5 {
            let (_, tool, args) = pattern_call(i).expect("five patterns");
            assert!(tool == "lovense_preset" || tool == "lovense_pattern");
            assert_eq!(args["time_sec"], 4, "bounded run");
        }
        // adversarial: out-of-range indices make no call at all
        assert!(pattern_call(5).is_none() && pattern_call(-1).is_none());
    }

    #[test]
    fn pairing_panel_shows_presence_flags_only() {
        let st = json!({"provider": "serverapi", "enabled": false, "token_present": false,
                        "uid_present": true, "paired": false, "qr_issued": false, "note": "disabled in config"});
        let t = fmt_pairing(&st);
        assert!(t.contains("Server API provider enabled: no"));
        assert!(t.contains("User id present: yes"));
        assert!(t.ends_with("disabled in config"));
        // adversarial: a flag ache did not report is not shown as "no"
        assert!(fmt_pairing(&json!({})).contains("Paired: not reported"));
    }

    #[test]
    fn qr_panel_never_invents_a_code() {
        let ok = json!({"qr": {"qr_code": "https://example.invalid/qr.png", "code": "1234"}, "note": "scan in Remote"});
        let t = fmt_qr(&ok);
        assert!(t.contains("https://example.invalid/qr.png") && t.contains("Code: 1234"));
        // adversarial: a reply without a code says so, it is not dressed up
        let t = fmt_qr(&json!({"qr": {}}));
        assert!(t.contains("carried no QR code") && !t.contains("Code:"));
        assert_eq!(
            panel_actions(HEX_PAIRING, Some(true), false),
            vec![("Request QR code", false)]
        );
    }

    #[test]
    fn power_requests_are_bounded_and_on_the_unified_scale() {
        for i in 0..4 {
            let (_, args) = power_call(i).expect("four levels");
            assert_eq!(args["feature"], "Vibrate");
            assert_eq!(args["time_sec"], 4, "bounded run");
            let st = args["strength"].as_u64().unwrap();
            assert!(st <= 20, "requests stay on ache's unified 0..=20 scale");
        }
        // adversarial: out-of-range indices make no call
        assert!(power_call(4).is_none() && power_call(-1).is_none());
    }

    #[test]
    fn power_panel_shows_aches_ceiling_and_aches_sent_strength() {
        assert!(power_intro(Some(8))
            .contains("Intensity ceiling: 8 (set in ache's config, enforced by ache)"));
        // adversarial: an unreported ceiling is not guessed
        let t = power_intro(None);
        assert!(t.contains("not reported yet") && !t.contains("20"));
        // planted shape: asked 15, the target's range clamped it to 8
        // -> the panel says 8, clamped
        let reply = json!({"gate": {"decision": "allow", "clamped": true},
                           "effective": {"action": "Vibrate", "strength": 8, "time_sec": 4}});
        let t = fmt_output(&reply, Some(5));
        assert!(t.starts_with("ache allowed it, clamped to the target's range."));
        assert!(t.contains("strength: 8") && !t.contains("15"), "{t}");
    }

    #[test]
    fn her_line_is_chosen_by_rule_and_kept_off_safety_surfaces() {
        assert_eq!(
            lana_line(HEX_STATUS, Some("mock"), Some(true)),
            Some("Nothing's connected — I'm just the messenger."),
            "DESIGN §5 canon line, verbatim"
        );
        assert_ne!(
            lana_line(HEX_DEVICES, Some("mock"), Some(true)),
            lana_line(HEX_DEVICES, Some("real"), Some(true))
        );
        // adversarial: never on STOP, never when ache is unreachable, never
        // before ache reported a transport
        let hexes = [
            HEX_STATUS,
            HEX_DEVICES,
            HEX_PATTERNS,
            HEX_STOP,
            HEX_POWER,
            HEX_PAIRING,
        ];
        assert_eq!(lana_line(HEX_STOP, Some("mock"), Some(true)), None);
        for hex in hexes {
            assert_eq!(lana_line(hex, Some("mock"), Some(false)), None);
            assert_eq!(lana_line(hex, None, None), None);
        }
        // adversarial: her lines carry no safety fact (ruling (e) fence)
        for hex in hexes {
            for t in [Some("mock"), Some("real")] {
                if let Some(line) = lana_line(hex, t, Some(true)) {
                    let l = line.to_lowercase();
                    for word in [
                        "stop",
                        "armed",
                        "arm ",
                        "off",
                        "ceiling",
                        "refus",
                        "unreachable",
                        "safe",
                        "watchdog",
                    ] {
                        assert!(!l.contains(word), "{line:?} carries {word:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn stop_copy_is_plain() {
        let t = fmt_stop(&json!({"stop_sent": true, "armed": false}));
        assert!(t.starts_with("STOP accepted by ache."));
        assert!(t.contains("Master switch: OFF (safe)"));
    }
}
