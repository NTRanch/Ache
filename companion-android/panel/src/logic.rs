//! Panel logic for the Android companion — ported from the desktop
//! companion's `main.rs` (6893129) with the platform translations the
//! Android brief rules:
//!
//! - No window, layer-shell, hover or input-region state: the shell is
//!   a fullscreen activity; bloom is tap-driven and lives in the glue.
//!   What remains here is everything that decides what a panel says and
//!   which MCP call a tap makes — the part with safety content.
//! - Ruling (a) translation, as the Android brief states it: the master
//!   switch lives ONLY inside the Power panel, never on the bloom/home
//!   surface. (The desktop build homes Arm/Disarm on its Status panel
//!   under the same "panel-only" ruling; the divergence is recorded in
//!   the lane STATUS.md for Pax's gate, not silently harmonised.)
//! - Pairing is BLE-first (brief T3): permission state is fed in by the
//!   shell; while it is Denied the panel is a plain refusal state and
//!   no scan is queued. The desktop's `ache_pairing` status/QR flow is
//!   carried over unchanged beside it.
//!
//! Safety strings stay plain (ruling (e) fence): STOP, master state,
//! ceiling, refusals, permission state. Her line lives only in
//! `PanelView::voice`, is cleared on every panel change, and is never
//! set when ache is unreachable or on the STOP panel.

use std::sync::mpsc::Receiver;
use std::time::Instant;

use serde_json::{json, Value};

use crate::mcp::{McpHandle, Reply};

pub const HEX_STATUS: i32 = 0;
pub const HEX_DEVICES: i32 = 1;
pub const HEX_PATTERNS: i32 = 2;
pub const HEX_STOP: i32 = 3;
pub const HEX_POWER: i32 = 4;
pub const HEX_PAIRING: i32 = 5;

// ---------------------------------------------------------------- look (b)
// Ruling (b) on Android: her eyes/head follow the touch point while
// touching; on release the glue clears the pointer and she eases back.

pub const LOOK_STOPS: [f32; 5] = [-1.0, -0.5, 0.0, 0.5, 1.0];
pub const LOOK_IDLE: usize = 2;
/// Her head's x in stage coordinates; a pointer LOOK_SPAN px either
/// side is full yaw. The glue feeds stage x (figure centred).
pub const HEAD_X: f32 = 470.0;
pub const LOOK_SPAN: f32 = 170.0;
pub const LOOK_TAU_S: f32 = 0.18;

/// Where she wants to look: the pointer while she is bloomed, else
/// straight ahead (idle). Garbage pointer input never becomes a pose.
pub fn look_target(pointer_x: Option<f32>, tracking: bool) -> f32 {
    match pointer_x {
        Some(x) if tracking && x.is_finite() => ((x - HEAD_X) / LOOK_SPAN).clamp(-1.0, 1.0),
        _ => 0.0,
    }
}

/// Exponential ease: never overshoots, reaches the target in the limit.
pub fn ease(cur: f32, target: f32, dt_s: f32) -> f32 {
    let k = 1.0 - (-dt_s.max(0.0) / LOOK_TAU_S).exp();
    cur + (target - cur) * k
}

/// Nearest rendered stop, with hysteresis so a value near a boundary
/// does not flicker between two strips.
pub fn pick_stop(look: f32, current: usize) -> usize {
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

// ---------------------------------------------------------------- formatting

fn master_word(armed: bool) -> &'static str {
    if armed {
        "ARMED"
    } else {
        "OFF (safe)"
    }
}

pub fn fmt_status(v: &Value) -> String {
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

/// Patterns: (button label, ache tool, arguments). Runs are 4 s; the
/// strengths are requests — ache clamps each to its ceiling.
pub fn pattern_call(i: i32) -> Option<(&'static str, &'static str, Value)> {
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

/// Power: (button label, requested strength on ache's unified 0..=20
/// scale). A request, not a promise: ache clamps it to its ceiling and
/// the panel shows only what ache reports it sent.
pub fn power_call(i: i32) -> Option<(&'static str, Value)> {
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
pub fn power_intro(ceiling: Option<u64>) -> String {
    let mut lines = vec![
        "The master switch lives on this panel. Output needs it ARMED; while it is OFF, ache refuses and nothing runs.".to_string(),
        "Each strength button asks ache for Vibrate at that strength for 4 s (lovense_function).".into(),
        "ache clamps every request to its intensity ceiling; the result shows what ache actually sent.".into(),
    ];
    lines.push(match ceiling {
        Some(c) => format!("Intensity ceiling: {c} (set in ache's config, enforced by ache)"),
        None => "Intensity ceiling: not reported yet".into(),
    });
    lines.join("\n")
}

/// ache's reply to an output call, as ache reported it: the gate's
/// decision, whether it clamped, and the effective values it sent.
pub fn fmt_output(v: &Value, watchdog_secs: Option<u64>) -> String {
    let clamped = v.pointer("/gate/clamped").and_then(Value::as_bool) == Some(true);
    let mut lines = vec![match v.pointer("/gate/decision").and_then(Value::as_str) {
        Some("allow") if clamped => "ache allowed it, clamped to the ceiling.".to_string(),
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

/// ache_pairing status — presence flags only; ache never returns a
/// credential value and the companion never asks for one.
pub fn fmt_pairing(v: &Value) -> String {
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

/// ache_pairing request_qr — the invitation exactly as ache returned it.
pub fn fmt_qr(v: &Value) -> String {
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

pub fn fmt_devices(v: &Value) -> String {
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

pub fn fmt_stop(v: &Value) -> String {
    let mut lines = vec![match v.get("stop_sent").and_then(Value::as_bool) {
        Some(true) => "STOP accepted by ache. Stop sent to every connected output.".to_string(),
        Some(false) => "STOP accepted by ache. Nothing had a target to stop.".to_string(),
        None => "STOP call returned.".to_string(),
    }];
    if v.get("armed").and_then(Value::as_bool) == Some(false) {
        lines.push(
            "Master switch: OFF (safe). Output needs a fresh arm from the Power panel.".into(),
        );
    }
    lines.join("\n")
}

/// The Pairing panel's Bluetooth refusal state (brief G3 control):
/// plain, unambiguous, and shown instead of any scan surface.
pub const BLE_REFUSAL_BODY: &str = "Bluetooth permission is not granted, so ache cannot scan for devices.\n\nIf you declined the system prompt, grant Bluetooth access for this app in Android settings, then reopen this panel.\n\nNothing was sent to any device.";

// ---------------------------------------------------------------- UI state

/// Bluetooth runtime-permission state, fed in by the shell (the only
/// part of the app that talks to Android). Unknown = not yet checked
/// or a system prompt is outstanding.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum BlePerm {
    Unknown,
    Granted,
    Denied,
}

/// What the shell renders. Safety strings live in `body`; her line
/// lives only in `voice` and is cleared on every panel change.
#[derive(Clone, Debug, Default)]
pub struct PanelView {
    pub open: bool,
    pub title: String,
    pub body: String,
    pub voice: String,
    /// 0 normal, 1 stop, 2 error
    pub kind: i32,
    pub actions: Vec<(String, bool)>,
}

/// Which call a reply belongs to, so a stale reply never overwrites a
/// newer panel.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Call {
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
    /// BLE discovery through the service (ache_devices after a scan window)
    Scan,
    /// status refresh that re-renders the Power panel after arm/disarm
    PowerStatus,
}

pub struct Pending {
    pub gen: u64,
    pub call: Call,
    pub rx: Receiver<Reply>,
}

pub struct Ui {
    pub panel_hex: i32,
    pub gen: u64,
    pub pending: Vec<Pending>,
    pub view: PanelView,
    // what the server last told us — never guessed
    pub transport: Option<String>,
    pub armed: Option<bool>,
    pub reachable: Option<bool>,
    pub watchdog_secs: Option<u64>,
    pub ceiling: Option<u64>,
    pub ble: BlePerm,
    /// Last tick, for the glue's easing maths.
    pub last_tick: Instant,
}

impl Ui {
    pub fn new() -> Ui {
        Ui {
            panel_hex: -1,
            gen: 0,
            pending: Vec::new(),
            view: PanelView::default(),
            transport: None,
            armed: None,
            reachable: None,
            watchdog_secs: None,
            ceiling: None,
            ble: BlePerm::Unknown,
            last_tick: Instant::now(),
        }
    }

    pub fn footer(&self) -> String {
        if self.reachable == Some(false) {
            return "no live surface — ache is not answering".into();
        }
        match self.transport.as_deref() {
            Some("mock") => "surface: ache MCP · transport: mock (simulated devices)".into(),
            Some(t) => format!("surface: ache MCP · transport: {t} (real device path)"),
            None => "surface: ache MCP · transport not reported yet".into(),
        }
    }

    pub fn status_line(&self) -> String {
        if self.reachable == Some(false) {
            return "ache unreachable".into();
        }
        let t = self.transport.as_deref().unwrap_or("…");
        match self.armed {
            Some(a) => format!("ache · {t} · master {}", if a { "ARMED" } else { "OFF" }),
            None => format!("ache · {t}"),
        }
    }
}

impl Default for Ui {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------- panel ops

/// T5 (ruling (e)): one line of hers per panel, chosen by rule from
/// what ache reported, shown apart from the body and labelled as UI
/// copy. Never when ache is unreachable; never carries a safety fact
/// (master state, STOP, ceiling, refusal) — those stay in the plain
/// body. Verbatim from the desktop build (the fence is the product).
pub fn lana_line(
    hex: i32,
    transport: Option<&str>,
    reachable: Option<bool>,
) -> Option<&'static str> {
    if reachable == Some(false) {
        return None;
    }
    match (hex, transport) {
        (HEX_STATUS, Some("mock")) => Some("Nothing's connected — I'm just the messenger."),
        (HEX_STATUS, Some(_)) => Some("Real wire this time. Still just the messenger."),
        (HEX_DEVICES, Some("mock")) => Some("All fixtures. Nobody's actually here."),
        (HEX_DEVICES, Some(_)) => Some("These ones are real. Treat them kindly."),
        (HEX_PATTERNS, Some(_)) => Some("Pick a rhythm. I'll pass it along."),
        (HEX_POWER, Some(_)) => Some("You ask, ache decides. I just point."),
        (HEX_PAIRING, Some(_)) => Some("Pairing finishes on your phone. I only fetch the invite."),
        _ => None,
    }
}

fn set_voice(s: &mut Ui, hex: i32) {
    s.view.voice = lana_line(hex, s.transport.as_deref(), s.reachable)
        .unwrap_or("")
        .to_string();
}

/// Every panel change clears her line first: a safety panel can never
/// inherit one. Only the set_voice() call sites add it back.
pub fn set_panel(s: &mut Ui, title: &str, body: &str, kind: i32, actions: &[(&str, bool)]) {
    s.view.voice = String::new();
    s.view.title = title.to_string();
    s.view.body = body.to_string();
    s.view.kind = kind;
    s.view.actions = actions
        .iter()
        .map(|(label, danger)| (label.to_string(), *danger))
        .collect();
}

pub fn master_actions(armed: Option<bool>) -> Vec<(&'static str, bool)> {
    match armed {
        Some(true) => vec![("Disarm", false)],
        Some(false) => vec![("Arm master", false)],
        None => vec![],
    }
}

/// Every panel's buttons, from one place. Android ruling (a): the
/// master toggle appears ONLY in the Power panel's list.
pub fn panel_actions(hex: i32, armed: Option<bool>) -> Vec<(&'static str, bool)> {
    match hex {
        HEX_PATTERNS => (0..5)
            .filter_map(pattern_call)
            .map(|(label, _, _)| (label, false))
            .collect(),
        HEX_PAIRING => vec![("Scan for devices", false), ("Request QR code", false)],
        HEX_POWER => {
            let mut v = master_actions(armed);
            v.extend(
                (0..4)
                    .filter_map(power_call)
                    .map(|(label, _)| (label, false)),
            );
            v
        }
        _ => vec![],
    }
}

pub fn open_panel(s: &mut Ui, hex: i32, mcp: &McpHandle) {
    s.view.open = true;
    s.panel_hex = hex;
    s.gen += 1;
    let gen = s.gen;
    match hex {
        HEX_STATUS => {
            set_panel(s, "Device status", "Asking ache…", 0, &[]);
            s.pending.push(Pending {
                gen,
                call: Call::Status,
                rx: mcp.call("lovense_status", json!({})),
            });
        }
        HEX_DEVICES => {
            set_panel(s, "Devices", "Asking ache…", 0, &[]);
            s.pending.push(Pending {
                gen,
                call: Call::Devices,
                rx: mcp.call("ache_devices", json!({})),
            });
        }
        HEX_PATTERNS => set_panel(
            s,
            "Patterns",
            "Each button runs for 4 s through ache's gate (lovense_preset; Ramp is lovense_pattern).\n\nOutput needs the master switch ARMED (Power panel). While it is OFF, ache refuses and nothing runs.",
            0,
            &panel_actions(HEX_PATTERNS, s.armed),
        ),
        HEX_POWER => set_panel(
            s,
            "Power (intensity)",
            &power_intro(s.ceiling),
            0,
            &panel_actions(HEX_POWER, s.armed),
        ),
        HEX_PAIRING => {
            if s.ble == BlePerm::Denied {
                // G3 control surface: plain refusal, no scan queued.
                set_panel(s, "Pairing", BLE_REFUSAL_BODY, 2, &[]);
            } else {
                set_panel(s, "Pairing", "Asking ache…", 0, &[]);
                s.pending.push(Pending {
                    gen,
                    call: Call::Pairing,
                    rx: mcp.call("ache_pairing", json!({"action": "status"})),
                });
            }
        }
        _ => {}
    }
    if hex == HEX_PATTERNS || hex == HEX_POWER {
        set_voice(s, hex); // intro panels: no call, her line goes with the intro
    }
}

/// STOP preempts: the call goes out on the tap, before any gesture or
/// panel animation, and supersedes every call queued before it.
pub fn stop_now(s: &mut Ui, mcp: &McpHandle) {
    let rx = mcp.stop();
    s.gen += 1;
    s.pending.retain(|p| p.call == Call::Probe);
    s.pending.push(Pending {
        gen: s.gen,
        call: Call::Stop,
        rx,
    });
    s.view.open = true;
    s.panel_hex = HEX_STOP;
    set_panel(s, "STOP", "Sending STOP through ache…", 1, &[]);
}

pub fn apply_reply(s: &mut Ui, p: &Pending, reply: Reply, mcp: &McpHandle) {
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

    if p.call == Call::Probe || p.gen != s.gen || !s.view.open {
        return;
    }
    match reply {
        // A STOP nobody confirmed must say exactly that (safety string, plain).
        Reply::Unreachable(e) if p.call == Call::Stop => set_panel(
            s,
            "STOP not confirmed",
            &format!("{e}\n\nache did not answer, so this STOP was NOT confirmed. The companion has no other path to any device. If a device may still be running, switch it off at the device."),
            2,
            &[],
        ),
        Reply::Unreachable(e) => set_panel(
            s,
            "ache unreachable",
            &format!("{e}\n\nNo data is shown — the companion never fabricates device state. Restart the app and choose the hexagon again."),
            2,
            &[],
        ),
        Reply::CancelledByStop => set_panel(
            s,
            "Cancelled",
            "STOP was pressed before this was sent. Nothing from it went to ache.",
            0,
            &[],
        ),
        Reply::Refused { code, message } => {
            // the panel keeps its buttons: fix the state, then try again
            let title = s.view.title.clone();
            let actions = panel_actions(s.panel_hex, s.armed);
            set_panel(
                s,
                &title,
                &format!("ache refused: {code}\n{message}"),
                0,
                &actions
                    .iter()
                    .map(|(l, d)| (*l, *d))
                    .collect::<Vec<_>>(),
            );
        }
        Reply::Data(v) => match p.call {
            Call::Status => {
                set_panel(s, "Device status", &fmt_status(&v), 0, &[]);
                set_voice(s, HEX_STATUS);
            }
            Call::Devices => {
                set_panel(s, "Devices", &fmt_devices(&v), 0, &[]);
                set_voice(s, HEX_DEVICES);
            }
            Call::Stop => set_panel(s, "STOP", &fmt_stop(&v), 1, &[]),
            Call::Arm | Call::Disarm => {
                // Re-read the server's whole state, then re-render THIS
                // panel (Power) from what ache reports — not our belief.
                set_panel(s, "Power (intensity)", "Asking ache…", 0, &[]);
                s.pending.push(Pending {
                    gen: s.gen,
                    call: Call::PowerStatus,
                    rx: mcp.call("lovense_status", json!({})),
                });
            }
            Call::PowerStatus => {
                set_panel(
                    s,
                    "Power (intensity)",
                    &power_intro(s.ceiling),
                    0,
                    &panel_actions(HEX_POWER, s.armed),
                );
                set_voice(s, HEX_POWER);
            }
            Call::Pairing => {
                let actions = panel_actions(HEX_PAIRING, s.armed);
                set_panel(
                    s,
                    "Pairing",
                    &fmt_pairing(&v),
                    0,
                    &actions
                        .iter()
                        .map(|(l, d)| (*l, *d))
                        .collect::<Vec<_>>(),
                );
                set_voice(s, HEX_PAIRING);
            }
            Call::Qr => {
                let actions = panel_actions(HEX_PAIRING, s.armed);
                set_panel(
                    s,
                    "Pairing",
                    &fmt_qr(&v),
                    0,
                    &actions
                        .iter()
                        .map(|(l, d)| (*l, *d))
                        .collect::<Vec<_>>(),
                );
                set_voice(s, HEX_PAIRING);
            }
            Call::Scan => {
                let actions = panel_actions(HEX_PAIRING, s.armed);
                set_panel(
                    s,
                    "Pairing",
                    &fmt_devices(&v),
                    0,
                    &actions
                        .iter()
                        .map(|(l, d)| (*l, *d))
                        .collect::<Vec<_>>(),
                );
            }
            Call::Output => {
                let title = s.view.title.clone();
                let actions = panel_actions(s.panel_hex, s.armed);
                set_panel(
                    s,
                    &title,
                    &fmt_output(&v, s.watchdog_secs),
                    0,
                    &actions
                        .iter()
                        .map(|(l, d)| (*l, *d))
                        .collect::<Vec<_>>(),
                );
            }
            Call::Probe => {}
        },
    }
}

pub fn panel_action(s: &mut Ui, index: i32, mcp: &McpHandle) {
    if !s.view.open {
        return;
    }
    if s.panel_hex == HEX_POWER {
        // Index 0 is the master toggle whenever the state is known
        // (panel_actions puts it first); strengths shift by one.
        let offset = if s.armed.is_some() { 1 } else { 0 };
        if offset == 1 && index == 0 {
            // The master switch lives here and only here (ruling (a)).
            let (call, tool, verb) = match s.armed {
                Some(false) => (Call::Arm, "lovense_arm", "Arming…"),
                Some(true) => (Call::Disarm, "lovense_disarm", "Disarming…"),
                None => return,
            };
            s.gen += 1;
            set_panel(s, "Power (intensity)", verb, 0, &[]);
            s.pending.push(Pending {
                gen: s.gen,
                call,
                rx: mcp.call(tool, json!({})),
            });
            return;
        }
        let Some((label, args)) = power_call(index - offset) else {
            return;
        };
        s.gen += 1;
        set_panel(
            s,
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
    if s.panel_hex == HEX_PATTERNS {
        let Some((label, tool, args)) = pattern_call(index) else {
            return;
        };
        s.gen += 1;
        set_panel(s, "Patterns", &format!("{label}: asking ache…"), 0, &[]);
        s.pending.push(Pending {
            gen: s.gen,
            call: Call::Output,
            rx: mcp.call(tool, args),
        });
        return;
    }
    if s.panel_hex == HEX_PAIRING {
        match index {
            0 => {
                // BLE discovery through the service. Denied permission
                // never reaches the service as a scan.
                if s.ble == BlePerm::Denied {
                    set_panel(s, "Pairing", BLE_REFUSAL_BODY, 2, &[]);
                    return;
                }
                s.gen += 1;
                set_panel(s, "Pairing", "Scanning through ache…", 0, &[]);
                s.pending.push(Pending {
                    gen: s.gen,
                    call: Call::Scan,
                    rx: mcp.call("ache_devices", json!({})),
                });
            }
            1 => {
                // an explicit operator act: an invitation, never device output
                s.gen += 1;
                set_panel(s, "Pairing", "Asking ache for a QR code…", 0, &[]);
                s.pending.push(Pending {
                    gen: s.gen,
                    call: Call::Qr,
                    rx: mcp.call("ache_pairing", json!({"action": "request_qr"})),
                });
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn look_follows_the_pointer_side_only_in_bloom() {
        assert!(look_target(Some(HEAD_X - 100.0), true) < 0.0);
        assert!(look_target(Some(HEAD_X + 100.0), true) > 0.0);
        assert_eq!(look_target(Some(0.0), true), -1.0);
        assert_eq!(look_target(Some(5000.0), true), 1.0);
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
        assert_eq!(ease(0.4, 1.0, -1.0), 0.4);
        assert!((ease(0.0, -1.0, 100.0) + 1.0).abs() < 1e-6);
    }

    #[test]
    fn look_stop_picks_nearest_render_with_hysteresis() {
        assert_eq!(pick_stop(0.0, LOOK_IDLE), LOOK_IDLE);
        assert_eq!(pick_stop(-1.0, LOOK_IDLE), 0);
        assert_eq!(pick_stop(1.0, LOOK_IDLE), 4);
        assert_eq!(pick_stop(0.45, LOOK_IDLE), 3);
        assert_eq!(pick_stop(0.27, LOOK_IDLE), LOOK_IDLE);
        assert_eq!(pick_stop(0.23, 3), 3);
        assert_eq!(pick_stop(0.31, LOOK_IDLE), 3);
        assert_eq!(LOOK_STOPS[LOOK_IDLE], 0.0);
    }

    #[test]
    fn output_panel_shows_what_ache_sent_not_what_was_asked() {
        let reply = json!({"sent": true, "gate": {"decision": "allow", "clamped": true},
                           "effective": {"strengths": [4, 8, 8], "time_sec": 4, "toy": ""}});
        let t = fmt_output(&reply, Some(5));
        assert!(t.starts_with("ache allowed it, clamped to the ceiling."));
        assert!(
            t.contains("strengths: [4,8,8]"),
            "server's effective values: {t}"
        );
        assert!(!t.contains("12"), "the request (12) is never shown as sent");
        assert!(t.contains("after 5 s"), "watchdog window is ache's number");
        let unclamped = json!({"gate": {"decision": "allow", "clamped": false}, "effective": {}});
        assert!(!fmt_output(&unclamped, None).contains("clamped"));
        assert!(fmt_output(&json!({}), None).starts_with("ache returned no gate decision."));
    }

    #[test]
    fn master_switch_lives_on_the_power_panel_only() {
        // Android ruling (a): no other panel carries Arm/Disarm, and the
        // bloom surface has no panel actions at all.
        for hex in [HEX_STATUS, HEX_DEVICES, HEX_PATTERNS, HEX_STOP, HEX_PAIRING] {
            for armed in [None, Some(false), Some(true)] {
                for (label, _) in panel_actions(hex, armed) {
                    assert!(
                        !label.contains("Arm") && !label.contains("Disarm"),
                        "{hex}: {label}"
                    );
                }
            }
        }
        // on Power it is present exactly when the state is known, first
        assert!(panel_actions(HEX_POWER, None)
            .iter()
            .all(|(l, _)| !l.contains("Arm")));
        assert_eq!(panel_actions(HEX_POWER, Some(false))[0].0, "Arm master");
        assert_eq!(panel_actions(HEX_POWER, Some(true))[0].0, "Disarm");
        assert_eq!(panel_actions(HEX_POWER, Some(false)).len(), 5);
        assert_eq!(panel_actions(HEX_PATTERNS, None).len(), 5);
    }

    #[test]
    fn pattern_calls_are_bounded_output_tools_only() {
        for i in 0..5 {
            let (_, tool, args) = pattern_call(i).expect("five patterns");
            assert!(tool == "lovense_preset" || tool == "lovense_pattern");
            assert_eq!(args["time_sec"], 4, "bounded run");
        }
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
        assert!(fmt_pairing(&json!({})).contains("Paired: not reported"));
    }

    #[test]
    fn qr_panel_never_invents_a_code() {
        let ok = json!({"qr": {"qr_code": "https://example.invalid/qr.png", "code": "1234"}, "note": "scan in Remote"});
        let t = fmt_qr(&ok);
        assert!(t.contains("https://example.invalid/qr.png") && t.contains("Code: 1234"));
        let t = fmt_qr(&json!({"qr": {}}));
        assert!(t.contains("carried no QR code") && !t.contains("Code:"));
        assert_eq!(
            panel_actions(HEX_PAIRING, Some(true)),
            vec![("Scan for devices", false), ("Request QR code", false)]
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
        assert!(power_call(4).is_none() && power_call(-1).is_none());
    }

    #[test]
    fn power_panel_shows_aches_ceiling_and_aches_sent_strength() {
        assert!(power_intro(Some(8))
            .contains("Intensity ceiling: 8 (set in ache's config, enforced by ache)"));
        let t = power_intro(None);
        assert!(t.contains("not reported yet") && !t.contains("20"));
        let reply = json!({"gate": {"decision": "allow", "clamped": true},
                           "effective": {"action": "Vibrate", "strength": 8, "time_sec": 4}});
        let t = fmt_output(&reply, Some(5));
        assert!(t.starts_with("ache allowed it, clamped to the ceiling."));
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
        assert!(t.contains("Power panel"), "arm's Android home is named");
    }

    #[test]
    fn ble_denied_pairing_is_a_refusal_and_queues_nothing() {
        // G3 control at the logic layer: with permission denied the
        // panel is the plain refusal state; scan is not queued. (The
        // in-APK drive of this state is the gate's own evidence.)
        let mut s = Ui::new();
        s.ble = BlePerm::Denied;
        s.view.open = true;
        s.panel_hex = HEX_PAIRING;
        panel_action(
            &mut s,
            0,
            &crate::mcp::McpHandle::spawn(Box::new(|| Err("must not be used".into()))),
        );
        assert!(s.pending.is_empty(), "no call queued behind a denial");
        assert!(s.view.body.contains("not granted"));
        assert_eq!(s.view.kind, 2);
    }
}
