//! Shell glue: Slint window + timers + Android platform services,
//! joining the panel logic (ache-companion-panel) to the in-process
//! ache service. Ported from the desktop companion's main.rs with the
//! layer-shell / input-region / hover machinery removed (fullscreen
//! activity; ruling (c) does not transfer) and touch semantics added:
//! tap her to bloom, touch-drag to steer her look (ruling (b)), lift
//! to ease her home.
//!
//! The glue holds no panel content and makes no MCP decision of its
//! own: every panel string and every call comes from the panel logic;
//! every device action is a tools/call through the in-process
//! transport. The only platform facts the glue feeds the logic are
//! the strip animation state and the Bluetooth permission state.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::mpsc::TryRecvError;
use std::time::{Duration, Instant};

use ache_companion_panel::logic::{self, Call, Pending, Ui as PanelUi, HEX_STOP};
use ache_companion_panel::mcp::{McpHandle, Reply};
use serde_json::json;
use slint::{ComponentHandle, ModelRc, VecModel};

use crate::{AppWindow, PanelAction};

const IDLE_FRAMES: i32 = 96;
const GUN_FRAMES: i32 = 48;
const GUN_FIRE_FRAME: i32 = 21;
const FRAME_MS: u128 = 42;

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Idle,
    Gesture {
        hex: i32,
        started: Instant,
        panel_fired: bool,
    },
}

struct Glue {
    bloomed: bool,
    mode: Mode,
    idle_frame: i32,
    frame: i32,
    last_frame_at: Instant,
    pointer_x: Option<f32>,
    look: f32,
    look_stop: usize,
    last_tick: Instant,
    /// view-sync cache: rebuilding the actions model every tick is waste
    last_actions: Vec<(String, bool)>,
    /// Bluetooth permission bookkeeping (Android): when a request was
    /// issued, and when the state was last re-checked.
    perm_requested_at: Option<Instant>,
    perm_checked_at: Instant,
}

impl Glue {
    fn new() -> Glue {
        Glue {
            bloomed: false,
            mode: Mode::Idle,
            idle_frame: 0,
            frame: 0,
            last_frame_at: Instant::now(),
            pointer_x: None,
            look: 0.0,
            look_stop: logic::LOOK_IDLE,
            last_tick: Instant::now(),
            last_actions: Vec::new(),
            perm_requested_at: None,
            perm_checked_at: Instant::now(),
        }
    }
}

struct Strips {
    gun: slint::Image,
    /// One strip per LOOK_STOPS entry; LOOK_IDLE is the idle strip.
    look: Vec<slint::Image>,
}

fn sync_view(ui: &AppWindow, s: &PanelUi, g: &mut Glue) {
    ui.set_panel_open(s.view.open);
    ui.set_panel_title(s.view.title.clone().into());
    ui.set_panel_body(s.view.body.clone().into());
    ui.set_panel_voice(s.view.voice.clone().into());
    ui.set_panel_kind(s.view.kind);
    if g.last_actions != s.view.actions {
        g.last_actions = s.view.actions.clone();
        let model: Vec<PanelAction> = s
            .view
            .actions
            .iter()
            .map(|(label, danger)| PanelAction {
                label: label.clone().into(),
                danger: *danger,
            })
            .collect();
        ui.set_panel_actions(ModelRc::new(VecModel::from(model)));
    }
    ui.set_status_line(s.status_line().into());
    ui.set_footer(s.footer().into());
    ui.set_bloom(if g.bloomed { 1.0 } else { 0.0 });
}

fn dismiss(ui: &AppWindow, s: &mut PanelUi, g: &mut Glue, strips: &Strips) {
    g.bloomed = false;
    s.view.open = false;
    s.panel_hex = -1;
    g.mode = Mode::Idle;
    g.look = 0.0;
    g.look_stop = logic::LOOK_IDLE;
    ui.set_strip(strips.look[logic::LOOK_IDLE].clone());
    ui.set_strip_rows(8);
}

/// The app entry: `config` is ache's own config text (None = ache's
/// documented defaults — the mock transport). Sessions open lazily on
/// the first call, inside the service, behind decide().
pub fn run(config: Option<String>) {
    let ui = AppWindow::new().expect("AppWindow");
    let mcp = Rc::new(McpHandle::spawn(crate::connector(config)));
    let panel = Rc::new(RefCell::new(PanelUi::new()));
    let glue = Rc::new(RefCell::new(Glue::new()));
    let strips = Rc::new(Strips {
        gun: ui.get_strip_gun(),
        look: vec![
            ui.get_strip_look_m1000(),
            ui.get_strip_look_m0500(),
            ui.get_strip_idle(),
            ui.get_strip_look_p0500(),
            ui.get_strip_look_p1000(),
        ],
    });
    ui.set_strip(strips.look[logic::LOOK_IDLE].clone());
    ui.set_strip_rows(8);

    {
        let mut s = panel.borrow_mut();
        s.ble = platform::ble_check();
        // Learn transport and master state from the server itself (read-only).
        s.pending.push(Pending {
            gen: 0,
            call: Call::Probe,
            rx: mcp.call("lovense_status", json!({})),
        });
        ui.set_status_line("tap Lana for the menu".into());
        sync_view(&ui, &s, &mut glue.borrow_mut());
    }

    // ---- callbacks ----
    {
        let panel = panel.clone();
        let glue = glue.clone();
        ui.on_figure_clicked(move || {
            let mut g = glue.borrow_mut();
            if g.mode == Mode::Idle {
                g.bloomed = !g.bloomed;
            }
            let _ = &panel;
        });
    }
    {
        let glue = glue.clone();
        ui.on_figure_release(move || {
            glue.borrow_mut().pointer_x = None;
        });
    }
    {
        let glue = glue.clone();
        ui.on_pointer_x(move |x| {
            glue.borrow_mut().pointer_x = Some(x);
        });
    }
    {
        let weak = ui.as_weak();
        let panel = panel.clone();
        let glue = glue.clone();
        let strips = strips.clone();
        ui.on_dismiss_clicked(move || {
            let ui = weak.unwrap();
            dismiss(
                &ui,
                &mut panel.borrow_mut(),
                &mut glue.borrow_mut(),
                &strips,
            );
        });
    }
    {
        let panel = panel.clone();
        ui.on_close_panel(move || {
            let mut s = panel.borrow_mut();
            s.view.open = false;
            s.panel_hex = -1;
        });
    }
    {
        let panel = panel.clone();
        let mcp = mcp.clone();
        ui.on_panel_action(move |i| {
            logic::panel_action(&mut panel.borrow_mut(), i, &mcp);
        });
    }
    {
        let panel = panel.clone();
        let glue = glue.clone();
        let mcp = mcp.clone();
        let strips = strips.clone();
        let weak = ui.as_weak();
        ui.on_hex_clicked(move |hex| {
            let ui = weak.unwrap();
            let mut g = glue.borrow_mut();
            if !g.bloomed || g.mode != Mode::Idle {
                return;
            }
            g.bloomed = false;
            if hex == HEX_STOP {
                // STOP goes out on the tap, before the gesture plays.
                logic::stop_now(&mut panel.borrow_mut(), &mcp);
            }
            g.mode = Mode::Gesture {
                hex,
                started: Instant::now(),
                panel_fired: hex == HEX_STOP,
            };
            ui.set_strip(strips.gun.clone());
            ui.set_strip_rows(4);
            ui.set_frame(0);
        });
    }

    // ---- 33 ms tick: strip playback, look easing, replies, BLE state ----
    let weak = ui.as_weak();
    let timer = slint::Timer::default();
    timer.start(
        slint::TimerMode::Repeated,
        Duration::from_millis(33),
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let mut s = panel.borrow_mut();
            let mut g = glue.borrow_mut();
            let now = Instant::now();

            // Bluetooth permission: while the Pairing panel is open and the
            // state is undecided, ask once and keep re-checking — the
            // system prompt's answer lands as a changed check result.
            if s.panel_hex == logic::HEX_PAIRING && s.view.open {
                if s.ble == logic::BlePerm::Unknown && g.perm_requested_at.is_none() {
                    platform::ble_request();
                    g.perm_requested_at = Some(now);
                }
                if now.duration_since(g.perm_checked_at) > Duration::from_millis(500) {
                    g.perm_checked_at = now;
                    let now_perm = platform::ble_check();
                    match (s.ble, now_perm) {
                        (logic::BlePerm::Unknown, logic::BlePerm::Granted) => {
                            s.ble = logic::BlePerm::Granted;
                        }
                        (logic::BlePerm::Unknown, p) if p != logic::BlePerm::Granted => {
                            // a request went out and the check still says no:
                            // the prompt was answered with a denial (or the
                            // adapter path is closed) — the panel must say so
                            if g.perm_requested_at.is_some_and(|t| {
                                now.duration_since(t) > Duration::from_millis(2500)
                            }) {
                                s.ble = logic::BlePerm::Denied;
                                logic::open_panel(&mut s, logic::HEX_PAIRING, &mcp);
                            }
                        }
                        (logic::BlePerm::Denied, logic::BlePerm::Granted) => {
                            // granted after all (slow prompt answer, or
                            // system settings): the scan view replaces the
                            // refusal
                            s.ble = logic::BlePerm::Granted;
                            logic::open_panel(&mut s, logic::HEX_PAIRING, &mcp);
                        }
                        _ => {}
                    }
                }
            } else if s.panel_hex != logic::HEX_PAIRING {
                g.perm_requested_at = None;
                if s.ble == logic::BlePerm::Denied {
                    // a later grant (system settings) is picked up next open
                    s.ble = platform::ble_check();
                }
            }

            // ruling (b): while bloomed, her look follows the touch; on
            // release (pointer cleared) she eases back to idle.
            let dt = now.duration_since(g.last_tick).as_secs_f32();
            g.last_tick = now;
            if g.mode == Mode::Idle {
                let target = logic::look_target(g.pointer_x, g.bloomed);
                g.look = logic::ease(g.look, target, dt);
                let stop = logic::pick_stop(g.look, g.look_stop);
                if stop != g.look_stop {
                    g.look_stop = stop;
                    ui.set_strip(strips.look[stop].clone());
                }
            }

            // strip playback
            match g.mode {
                Mode::Idle => {
                    if now.duration_since(g.last_frame_at).as_millis() >= FRAME_MS {
                        g.last_frame_at = now;
                        g.idle_frame = (g.idle_frame + 1) % IDLE_FRAMES;
                        g.frame = g.idle_frame;
                        ui.set_frame(g.frame);
                    }
                }
                Mode::Gesture {
                    hex,
                    started,
                    panel_fired,
                } => {
                    let el = now.duration_since(started).as_millis();
                    g.frame = ((el / FRAME_MS) as i32).min(GUN_FRAMES - 1);
                    ui.set_frame(g.frame);
                    if g.frame >= GUN_FIRE_FRAME && !panel_fired {
                        g.mode = Mode::Gesture {
                            hex,
                            started,
                            panel_fired: true,
                        };
                        logic::open_panel(&mut s, hex, &mcp);
                        // opening Pairing may need the permission prompt
                        if hex == logic::HEX_PAIRING
                            && s.ble == logic::BlePerm::Unknown
                            && g.perm_requested_at.is_none()
                        {
                            platform::ble_request();
                            g.perm_requested_at = Some(Instant::now());
                        }
                    }
                    if el > GUN_FRAMES as u128 * FRAME_MS + 250 {
                        g.mode = Mode::Idle;
                        g.look = 0.0;
                        g.look_stop = logic::LOOK_IDLE;
                        ui.set_strip(strips.look[logic::LOOK_IDLE].clone());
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
                        logic::apply_reply(&mut s, &p, reply, &mcp);
                    }
                    None => i += 1,
                }
            }

            sync_view(&ui, &s, &mut g);
        },
    );

    ui.run().expect("run");
}

/// ache's config text for this process. Android: `ache-config.toml`
/// in the app's external data dir when the Owner (or a gate rig) has
/// placed one there; otherwise ache's defaults. Host: `$ACHE_CONFIG`.
fn load_config() -> Option<String> {
    #[cfg(target_os = "android")]
    {
        if let Some(app) = platform::android_app() {
            if let Some(dir) = app.external_data_path() {
                if let Ok(text) = std::fs::read_to_string(dir.join("ache-config.toml")) {
                    return Some(text);
                }
            }
        }
        None
    }
    #[cfg(not(target_os = "android"))]
    {
        let path = std::env::var("ACHE_CONFIG").ok()?;
        std::fs::read_to_string(path).ok()
    }
}

#[cfg(target_os = "android")]
pub fn run_android(app: slint::android::AndroidApp) {
    platform::set_android_app(app.clone());
    slint::android::init(app).expect("slint android init");
    run(load_config());
}

#[cfg(not(target_os = "android"))]
pub fn run_host() {
    run(load_config());
}

// ---------------------------------------------------------------- platform

#[cfg(target_os = "android")]
mod platform {
    use std::sync::OnceLock;

    use ache_companion_panel::logic::BlePerm;
    use jni21::objects::{JObject, JValue};
    use jni21::JavaVM;

    static APP: OnceLock<slint::android::AndroidApp> = OnceLock::new();

    pub fn set_android_app(app: slint::android::AndroidApp) {
        let _ = APP.set(app);
    }

    pub fn android_app() -> Option<&'static slint::android::AndroidApp> {
        APP.get()
    }

    fn sdk_int(env: &mut jni21::JNIEnv) -> i32 {
        env.get_static_field("android/os/Build$VERSION", "SDK_INT", "I")
            .and_then(|v| v.i())
            .unwrap_or(0)
    }

    fn permission_names(sdk: i32) -> &'static [&'static str] {
        if sdk >= 31 {
            &[
                "android.permission.BLUETOOTH_SCAN",
                "android.permission.BLUETOOTH_CONNECT",
            ]
        } else {
            &["android.permission.ACCESS_FINE_LOCATION"]
        }
    }

    fn with_activity<R>(f: impl FnOnce(&mut jni21::JNIEnv, &JObject) -> R) -> Option<R> {
        let app = APP.get()?;
        let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr() as *mut jni21::sys::JavaVM) }.ok()?;
        let mut env = vm.attach_current_thread().ok()?;
        let activity = unsafe { JObject::from_raw(app.activity_as_ptr() as jni21::sys::jobject) };
        Some(f(&mut env, &activity))
    }

    /// Granted only when every runtime permission this build needs is
    /// granted; anything else (including any JNI failure) is Unknown —
    /// never a fabricated Granted.
    pub fn ble_check() -> BlePerm {
        let granted = with_activity(|env, activity| {
            let sdk = sdk_int(env);
            for name in permission_names(sdk) {
                let perm = env.new_string(name).ok()?;
                let r = env
                    .call_method(
                        activity,
                        "checkSelfPermission",
                        "(Ljava/lang/String;)I",
                        &[JValue::Object(&perm)],
                    )
                    .and_then(|v| v.i())
                    .unwrap_or(-1);
                if r != 0 {
                    return None;
                }
            }
            Some(())
        });
        match granted {
            Some(Some(())) => BlePerm::Granted,
            _ => BlePerm::Unknown,
        }
    }

    /// Ask Android for the Bluetooth runtime permissions. The answer
    /// is observed by re-checking (ble_check), not by a result hook.
    pub fn ble_request() {
        let _ = with_activity(|env, activity| {
            let sdk = sdk_int(env);
            let names = permission_names(sdk);
            let class = env.find_class("java/lang/String").ok()?;
            let arr = env
                .new_object_array(names.len() as i32, class, JObject::null())
                .ok()?;
            for (i, name) in names.iter().enumerate() {
                let s = env.new_string(name).ok()?;
                env.set_object_array_element(&arr, i as i32, &s).ok()?;
            }
            let _ = env.call_method(
                activity,
                "requestPermissions",
                "([Ljava/lang/String;I)V",
                &[JValue::Object(&arr), JValue::Int(0xAC1E)],
            );
            Some(())
        });
    }
}

#[cfg(not(target_os = "android"))]
mod platform {
    use ache_companion_panel::logic::BlePerm;

    #[allow(dead_code)] // read by load_config on Android only
    pub fn android_app() -> Option<&'static ()> {
        None
    }

    /// No Android runtime on the host: BLE permission is not a gate
    /// the host can deny, and the service reports its own provider
    /// state. (In-APK denial is the G3 control; it runs on Android.)
    pub fn ble_check() -> BlePerm {
        BlePerm::Granted
    }

    pub fn ble_request() {}
}
