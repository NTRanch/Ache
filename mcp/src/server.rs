//! The tool surface and dispatch core. Sixteen tools. The original eight
//! (`lovense_*`) keep their names and shapes: two read-only (status,
//! toys) and six for the output core (arm, disarm, function, pattern,
//! preset, stop). Two unified read-only tools (`ache_devices`,
//! `ache_device`) enumerate devices across every provider — the
//! Lovense Standard API provider, the embedded Buttplug provider, and
//! the opt-in Server API provider (D-1451) — with capabilities as
//! data; the output tools route to any provider when given a unified
//! `device` id. `ache_pairing` serves the Server API provider's
//! pairing surface (state, and an explicit QR request); it can cause
//! no output. The four `ache_program_*` tools (1.4.0: the KoiSync and
//! XToys landings) load frozen specs — patterns, funscripts and packs,
//! depth curves, automations, sessions — and run, stop, and feed events
//! to one program at a time; the TCode provider joins the other three.
//! Every output, on any provider, passes the one
//! `decide()` gate in `decide.rs` before anything can reach a device.
//! Protocol misuse (bad arguments) is a JSON-RPC error; an operational
//! failure (no target, unreachable app, a gate deny) is a tool result
//! with `isError: true` and the structured error as its text.
//!
//! The wire itself is no longer hand-rolled here: the era guard
//! (`guard.rs`) owns the framing contract and the rmcp service
//! (`service.rs`) owns the protocol, modern era only (2026-07-28).
//! This module owns what neither may touch: the handlers, the tool
//! definitions (served raw, unchanged), and the safety state.

use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use rmcp::model::JsonObject;

use crate::automation::{Automation, Event, TICK_MS};
use crate::config::{Config, TransportKind};
use crate::decide::{
    AllowedOutput, Decision, Feature, FunctionIntent, OutputIntent, PatternIntent, PresetIntent,
    ScorePart, TOY_ID_BYTES_MAX, decide, decide_plan, decide_score, feature_api_max, lovense_wire,
};
use crate::error::{AcheError, ErrorCode};
use crate::game::{self, GameEvent};
use crate::pattern::{EXPRESSION_TICK_MS, Function, HitSpan, Pattern, pattern_from_hits};
use crate::provider::{Device, DeviceProvider, InertProvider, LovenseProvider, ProviderId};
use crate::provider_server_api::{NoPairing, PairingProvider};
use crate::provider_tcode::TcodeProvider;
use crate::receipt::{ReceiptDraft, ReceiptIssuer};
use crate::rumble::{self, RumbleEvent};
use crate::session::{
    AxisView, CompiledSession, Emit, Gated, Library, Proposed, SESSION_FORMAT, SessionRun,
    artefact_line, gate_proposed, seed_library,
};
use crate::state::SafetyState;
use crate::transport::Transport;

/// Most specs of one kind the library holds.
const LIBRARY_ENTRIES_MAX: usize = 128;
/// Most events waiting for the next program tick.
const PROGRAM_EVENTS_QUEUED_MAX: usize = 64;

pub const SERVER_NAME: &str = "ache";
/// The one task-shaped tool (SEP-2663): the service routes a
/// tasks-capable client's call to this name onto the task path.
pub const PROGRAM_RUN_TOOL: &str = "ache_program_run";
pub const SERVER_VERSION: &str = env!("CARGO_PKG_VERSION");
/// Most unexpected argument names echoed back in a refusal.
const ARGUMENT_NAMES_REPORTED_MAX: usize = 8;
const ARGUMENT_NAME_BYTES_MAX: usize = 64;

const INVALID_PARAMS: i64 = -32602;

/// Every tool the server serves, in `tools/list` order. The original
/// eight keep their positions; the unified tools append.
pub(crate) const TOOL_NAMES: [&str; 17] = [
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
    "ache_program_from_hits",
];

pub struct Server {
    config: Config,
    /// The Lovense provider. Its transport is `None` exactly when the
    /// config names the real transport without a host; then nothing can
    /// reach the Lovense wire.
    lovense: Arc<LovenseProvider>,
    /// The Buttplug provider: embedded in production, a fixture in mock
    /// mode, or inert (disabled / not wired by a bare constructor).
    buttplug: Arc<dyn DeviceProvider>,
    /// The Server API provider (D-1451): the cloud route, inert unless
    /// the operator enabled it in config and production wiring
    /// replaced it. Inert is its default state in every sense.
    server_api: Arc<dyn DeviceProvider>,
    /// The Server API pairing surface, wired alongside the provider:
    /// a `NoPairing` (refusing, state-reporting) instance whenever the
    /// provider is disabled or unwired.
    pairing: Arc<dyn PairingProvider>,
    /// The safety state machine: arm latch, output activity, watchdog
    /// bookkeeping, session health. One state for the whole server —
    /// the master toggle and the watchdog govern every provider.
    state: Arc<Mutex<SafetyState>>,
    output_lock: Arc<Mutex<()>>,
    score: Mutex<Option<Arc<ScoreRun>>>,
    /// The `ache.rumble/v1` router (master-off unless configured on).
    rumble: Arc<Mutex<rumble::Router>>,
    /// Devices the rumble mappings resolved to, cached so a tick never
    /// waits on a discovery scan twice; cleared by every stop path.
    rumble_targets: Arc<Mutex<std::collections::BTreeMap<String, Device>>>,
    /// The `ache.game/v1` router (master-off unless configured on).
    game: Arc<Mutex<game::Router>>,
    /// Devices the game mappings resolved to; same cache discipline
    /// as `rumble_targets`.
    game_targets: Arc<Mutex<std::collections::BTreeMap<String, Device>>>,
    /// The TCode provider (KoiSync landing): disabled unless wired.
    tcode: Arc<TcodeProvider>,
    /// The XToys webhook provider (DESIGN §5.2): inert unless the
    /// operator enabled it in config and production wiring replaced
    /// it. Inert is its default state in every sense.
    xtoys: Arc<dyn DeviceProvider>,
    /// The generic-BLE provider (ble-device-profile/1): inert unless
    /// the operator enabled it in config and production wiring
    /// replaced it.
    ble: Arc<dyn DeviceProvider>,
    /// The Intiface client provider (#251 landing): inert unless
    /// the operator enabled it in config and production wiring
    /// replaced it. Inert is its default state in every sense.
    intiface: Arc<dyn DeviceProvider>,
    /// The custom-BLE `JoyAndAccelerometer` provider (#257):
    /// inert unless the operator enabled it in config and
    /// production wiring replaced it.
    joy: Arc<dyn DeviceProvider>,
    /// Loaded frozen specs, seeded with the estate library.
    library: Mutex<Library>,
    /// The current (or last) program run.
    program: Mutex<Option<Arc<ProgramRun>>>,
    /// The receipt signer, when the operator configured one
    /// (`ACHE_RECEIPT_KEY_FILE`): gate decisions on the
    /// actuation-bearing calls are issued as signed receipts for
    /// clients that negotiate the extension. `None` is the
    /// default session — no advertisement, no receipts, no
    /// changed shapes.
    receipt_issuer: Option<ReceiptIssuer>,
}

struct ScoreRun {
    cancelled: Mutex<bool>,
    wake: Condvar,
    remaining: Mutex<usize>,
}

/// One running program: a compiled session, its pending events, and
/// its run artefact (D-713: numbers from the run, not from belief).
struct ProgramRun {
    cancelled: Mutex<bool>,
    wake: Condvar,
    events: Mutex<Vec<Event>>,
    session: Arc<CompiledSession>,
    report: Mutex<ProgramReport>,
}

#[derive(Default)]
struct ProgramReport {
    t_ms: u64,
    commands: u64,
    clamps: u64,
    lines: u64,
    hasher: Sha256,
    stream_hash: Option<String>,
    stop_reason: Option<String>,
    log: Vec<String>,
    /// A3: the structured refusal artefact when the run ended on
    /// a gate refusal — the step, lane, value, and refusal code
    /// (feature-adaptation DESIGN.md §3). Emitted only when the
    /// run was refused, so unrefused runs keep their artefact
    /// shape.
    refusal: Option<Value>,
}

impl ProgramReport {
    fn record(&mut self, line: &str, clamps: u32) {
        if self.lines > 0 {
            self.hasher.update(b"\n");
        }
        self.hasher.update(line.as_bytes());
        self.lines += 1;
        self.commands += 1;
        self.clamps += u64::from(clamps);
    }

    fn finish(&mut self, reason: String, log: Vec<String>) {
        if self.stop_reason.is_none() {
            self.stop_reason = Some(reason);
        }
        let digest = std::mem::take(&mut self.hasher).finalize();
        self.stream_hash = Some(digest.iter().map(|b| format!("{b:02x}")).collect());
        self.log = log;
    }

    fn to_json(&self, session: &CompiledSession) -> Value {
        let mut value = json!({
            "session": session.id,
            "session_hash": session.hash,
            "duration_ms": session.duration_ms,
            "t_ms": self.t_ms,
            "commands": self.commands,
            "clamps": self.clamps,
            "stop_reason": self.stop_reason,
            "stream_hash": self.stream_hash,
            "log": self.log,
        });
        if let Some(refusal) = &self.refusal {
            value["refusal"] = refusal.clone();
        }
        value
    }
}

/// A started program: its start value (what the synchronous
/// surface answers) plus the run handles a task binds to.
struct ProgramStart {
    value: Value,
    run: Arc<ProgramRun>,
    session: Arc<CompiledSession>,
}

/// The spec selectors of one program start: a loaded session,
/// or one pattern / pack on one device, optionally narrowed to
/// a single function. Which combinations are live is
/// `program_run`'s to refuse; the struct only carries the five
/// picks from a call's arguments to the start, as one value.
struct ProgramSpec<'a> {
    session: Option<&'a str>,
    pattern: Option<&'a str>,
    pack: Option<&'a str>,
    device: Option<&'a str>,
    function: Option<&'a str>,
}

/// A task's binding to one program run (SEP-2663): the run, its
/// session, and the start value the synchronous surface answered.
/// The task store reads the run's terminal classification off
/// this binding; the binding owns no execution — the run is the
/// program worker's, exactly as on the synchronous surface.
pub(crate) struct ProgramTask {
    run: Arc<ProgramRun>,
    session: Arc<CompiledSession>,
    start: Value,
}

/// A finished program run, classified for a task's terminal
/// state. The classification is a pure function of the run
/// report's stop reason — the same artefact the synchronous
/// `ache_program_stop` returns is the evidence.
pub(crate) enum ProgramTaskOutcome {
    /// The session ran to its own end: the terminal result value
    /// (the start value extended with the run artefact).
    Completed(Value),
    /// A stop ended the run (a stop call, a disarm, the watchdog,
    /// a tasks/cancel): no result payload.
    Cancelled,
    /// The run was refused mid-flight by the gate or dropped:
    /// the JSON-RPC error object naming the refusal.
    Failed(JsonObject),
}

impl ProgramTask {
    /// The run's terminal outcome, or `None` while it is live.
    pub(crate) fn outcome(&self) -> Option<ProgramTaskOutcome> {
        let report = self
            .run
            .report
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let reason = report.stop_reason.as_ref()?;
        if reason == "stopped" {
            return Some(ProgramTaskOutcome::Cancelled);
        }
        if let Some(rest) = reason.strip_prefix("gate_denied: ") {
            // The worker formats the denial as `{code}: {message}`.
            let (code, message) = rest.split_once(": ").unwrap_or(("request_invalid", rest));
            return Some(ProgramTaskOutcome::Failed(
                json!({
                    "code": -32000,
                    "message": message,
                    "data": { "ache_error": code },
                })
                .as_object()
                .cloned()
                .unwrap_or_default(),
            ));
        }
        if let Some(rest) = reason.strip_prefix("session_drop: ") {
            return Some(ProgramTaskOutcome::Failed(
                json!({
                    "code": -32000,
                    "message": rest,
                    "data": { "ache_error": "session_drop" },
                })
                .as_object()
                .cloned()
                .unwrap_or_default(),
            ));
        }
        // Any other reason is the session's own end. Every ending
        // latches the master off (the state's zero_and_disarm /
        // on_session_drop both clear `armed`), so the terminal
        // value's arm state is invariantly false.
        let mut value = self.start.clone();
        if let Some(object) = value.as_object_mut() {
            object.insert("program".to_string(), report.to_json(&self.session));
            object.insert("output_active".to_string(), json!(false));
            object.insert("armed".to_string(), json!(false));
        }
        Some(ProgramTaskOutcome::Completed(value))
    }
}

/// A tool dispatch failure: protocol misuse is answered with a JSON-RPC
/// error, an operational failure with an `isError` tool result.
enum CallError {
    Protocol(i64, String),
    Operational(AcheError),
}

impl From<AcheError> for CallError {
    fn from(error: AcheError) -> CallError {
        CallError::Operational(error)
    }
}

impl From<(i64, String)> for CallError {
    fn from(error: (i64, String)) -> CallError {
        CallError::Protocol(error.0, error.1)
    }
}

/// How a task-shaped program start was refused. The task path
/// never invents a refusal: each variant is the synchronous
/// surface's own outcome, in its own channel.
pub(crate) enum TaskStartRefusal {
    /// An operational refusal: the exact tool-result value the
    /// synchronous `dispatch_call` answers (an `isError` result).
    /// No task exists.
    Outcome(Value),
    /// A protocol refusal: the `(code, message)` the synchronous
    /// surface answers as a JSON-RPC error. No task exists.
    Protocol(i64, String),
}

impl Server {
    /// A server with the Lovense provider wired; the Buttplug and
    /// Server API providers are present in the surface but inert
    /// until [`Server::with_buttplug`] / [`Server::with_server_api`]
    /// replace them (production wiring in `main` always does).
    pub fn new(config: Config, transport: Option<Box<dyn Transport>>) -> Server {
        let lovense = LovenseProvider::new(&config, transport);
        let rumble = rumble::Router::new(config.rumble.clone());
        let game = game::Router::new(config.game.clone());
        Server {
            config,
            lovense: Arc::new(lovense),
            buttplug: Arc::new(InertProvider::unavailable(
                ProviderId::Buttplug,
                "no buttplug provider is wired in this server",
            )),
            server_api: Arc::new(InertProvider::disabled(
                ProviderId::ServerApi,
                "server api provider is disabled by configuration \
                 ([server_api] enabled = false); local routes remain the default",
            )),
            pairing: Arc::new(NoPairing::disabled(
                "server api provider is disabled by configuration \
                 ([server_api] enabled = false); local routes remain the default",
            )),
            xtoys: Arc::new(InertProvider::disabled(
                ProviderId::Xtoys,
                "xtoys provider is disabled by configuration \
                 ([xtoys] enabled = false); local routes remain the default",
            )),
            ble: Arc::new(InertProvider::disabled(
                ProviderId::Ble,
                "ble provider is disabled by configuration \
                 ([ble] enabled = false); local routes remain the default",
            )),
            intiface: Arc::new(InertProvider::disabled(
                ProviderId::Intiface,
                "intiface client provider is disabled by configuration \
                 ([intiface] enabled = false); the embedded buttplug provider \
                 remains the default buttplug route",
            )),
            joy: Arc::new(InertProvider::disabled(
                ProviderId::Joy,
                "joy provider is disabled by configuration \
                 ([joy] enabled = false); local routes remain the default",
            )),
            state: Arc::new(Mutex::new(SafetyState::new())),
            output_lock: Arc::new(Mutex::new(())),
            score: Mutex::new(None),
            rumble: Arc::new(Mutex::new(rumble)),
            rumble_targets: Arc::new(Mutex::new(std::collections::BTreeMap::new())),
            game: Arc::new(Mutex::new(game)),
            game_targets: Arc::new(Mutex::new(std::collections::BTreeMap::new())),
            tcode: Arc::new(TcodeProvider::disabled()),
            library: Mutex::new(
                seed_library().expect("the seed library validates (session::tests gate it)"),
            ),
            program: Mutex::new(None),
            receipt_issuer: None,
        }
    }

    /// Wire the TCode provider behind the seam (KoiSync landing).
    #[must_use]
    pub fn with_tcode(mut self, tcode: TcodeProvider) -> Server {
        self.tcode = Arc::new(tcode);
        self
    }

    /// Wire the Buttplug provider behind the seam.
    #[must_use]
    pub fn with_buttplug(mut self, buttplug: Box<dyn DeviceProvider>) -> Server {
        self.buttplug = Arc::from(buttplug);
        self
    }

    /// Wire the Server API provider behind the seam (D-1451).
    #[must_use]
    pub fn with_server_api(mut self, server_api: Box<dyn DeviceProvider>) -> Server {
        self.server_api = Arc::from(server_api);
        self
    }

    /// Wire the Server API pairing surface alongside its provider.
    #[must_use]
    pub fn with_pairing(mut self, pairing: Box<dyn PairingProvider>) -> Server {
        self.pairing = Arc::from(pairing);
        self
    }

    /// Wire the XToys webhook provider behind the seam (DESIGN §5.2).
    #[must_use]
    pub fn with_xtoys(mut self, xtoys: Box<dyn DeviceProvider>) -> Server {
        self.xtoys = Arc::from(xtoys);
        self
    }

    /// Wire the generic-BLE provider behind the seam.
    #[must_use]
    pub fn with_ble(mut self, ble: Box<dyn DeviceProvider>) -> Server {
        self.ble = Arc::from(ble);
        self
    }

    /// Wire the Intiface client provider behind the seam (#251).
    #[must_use]
    pub fn with_intiface(mut self, intiface: Box<dyn DeviceProvider>) -> Server {
        self.intiface = Arc::from(intiface);
        self
    }

    /// Wire the custom-BLE JoyAndAccelerometer provider (#257).
    #[must_use]
    pub fn with_joy(mut self, joy: Box<dyn DeviceProvider>) -> Server {
        self.joy = Arc::from(joy);
        self
    }

    /// Wire the receipt signer behind the seam (production wiring
    /// in `lib.rs` builds it from the operator's key file).
    #[must_use]
    pub fn with_receipt_issuer(mut self, issuer: ReceiptIssuer) -> Server {
        self.receipt_issuer = Some(issuer);
        self
    }

    /// The receipt signer, when the operator configured one.
    pub(crate) fn receipt_issuer(&self) -> Option<&ReceiptIssuer> {
        self.receipt_issuer.as_ref()
    }

    /// Issue the receipt for a recorded gate decision, when a
    /// signer is configured and a decision was recorded.
    pub(crate) fn issue_receipt(&self, draft: Option<&ReceiptDraft>) -> Option<Value> {
        let issuer = self.receipt_issuer.as_ref()?;
        let draft = draft?;
        Some(issuer.issue(draft, now_unix_secs()))
    }

    /// Attach the receipt for a recorded decision to a dispatch
    /// outcome value's `_meta`, when a signer is configured and a
    /// decision was recorded. The service moves the `_meta` into
    /// the wire result; in every other case the value is
    /// untouched, byte for byte.
    pub(crate) fn attach_receipt(&self, value: &mut Value, draft: Option<ReceiptDraft>) {
        let Some(receipt) = self.issue_receipt(draft.as_ref()) else {
            return;
        };
        let mut meta = Map::new();
        meta.insert(crate::receipt::EXTENSION_ID.to_string(), receipt);
        if let Some(object) = value.as_object_mut() {
            object.insert("_meta".to_string(), Value::Object(meta));
        }
    }

    fn lock_state(&self) -> MutexGuard<'_, SafetyState> {
        // A poisoned lock only means a thread panicked mid-update; the
        // state value is still coherent, so keep serving.
        self.state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    /// Whether output could reach a target at all: any provider
    /// can accept output. The Lovense half is the original rule (a
    /// transport exists and the config gate permits it); the other
    /// providers answer with their probes.
    fn target_configured(&self) -> bool {
        self.lovense.target_configured()
            || self.buttplug.probe().available
            || self.server_api.probe().available
            || self.tcode.probe().available
            || self.xtoys.probe().available
            || self.ble.probe().available
            || self.intiface.probe().available
            || self.joy.probe().available
    }

    fn snapshot(&self) -> crate::decide::GateSnapshot {
        self.lock_state()
            .snapshot(self.target_configured(), self.config.intensity_ceiling)
    }

    /// Dispatch one shape-validated tool call. The era guard has
    /// already answered the envelope questions (params shape, name,
    /// known tool) with the historical messages; what remains is the
    /// handler contract: a tool result value, or a protocol refusal
    /// `(code, message)` for field-level misuse.
    ///
    /// A tool call is a sign of life: fire the watchdog first if the
    /// window already elapsed in silence, then count this call as
    /// the latest heartbeat.
    // `#[allow(dead_code)]`: dead in the plain lib target only —
    // every in-crate caller is the test battery, which drives the
    // historical unreceipted path through this handle. Production
    // dispatch enters via `dispatch_call_receipted` with the
    // session's negotiated flag. Not gated to test builds: the
    // gate-invariant battery delimits this file's production code
    // by the test-module marker, which must stay below the
    // battery it protects.
    #[allow(dead_code)]
    pub(crate) fn dispatch_call(
        &self,
        name: &str,
        arguments: Option<Value>,
    ) -> Result<Value, (i64, String)> {
        self.dispatch_call_receipted(name, arguments, false)
    }

    /// Dispatch one call, issuing a decision receipt onto the
    /// outcome when the session negotiated the receipt extension.
    /// The receipt is carriage only: it is attached after the
    /// dispatch has fully decided and acted, and can change
    /// nothing about the outcome. Protocol refusals (an earlier
    /// layer than the gate) carry no receipt.
    pub(crate) fn dispatch_call_receipted(
        &self,
        name: &str,
        arguments: Option<Value>,
        receipt_negotiated: bool,
    ) -> Result<Value, (i64, String)> {
        self.trip_watchdog();
        self.lock_state().note_activity();
        let mut draft: Option<ReceiptDraft> = None;
        let outcome = self.dispatch(name, arguments.as_ref(), &mut draft);
        let mut result = match outcome {
            Ok(value) => Ok(tool_result(&value, false)),
            Err(CallError::Operational(error)) => Ok(tool_result(&error.to_json(), true)),
            Err(CallError::Protocol(code, message)) => Err((code, message)),
        };
        if receipt_negotiated && let Ok(value) = result.as_mut() {
            self.attach_receipt(value, draft);
        }
        result
    }

    /// Start a program for the task surface (SEP-2663): the same
    /// watchdog/heartbeat preamble and the same validation and
    /// gate checks as the synchronous `ache_program_run` arm, in
    /// the same order — so a refusal is the synchronous refusal,
    /// byte for byte, in its own channel, and no task is created
    /// for it. On success the caller binds the returned run as a
    /// task; the run itself is the program worker's, unchanged.
    pub(crate) fn dispatch_program_run_task(
        &self,
        arguments: Option<Value>,
        draft: &mut Option<ReceiptDraft>,
    ) -> Result<ProgramTask, TaskStartRefusal> {
        self.trip_watchdog();
        self.lock_state().note_activity();
        let args = match arguments_object(arguments.as_ref()) {
            Ok(args) => args,
            Err((code, message)) => return Err(TaskStartRefusal::Protocol(code, message)),
        };
        if let Err((code, message)) =
            check_fields_allowed(&args, &["session", "pattern", "pack", "device", "function"])
        {
            return Err(TaskStartRefusal::Protocol(code, message));
        }
        let pick = |name: &str| -> Result<Option<String>, TaskStartRefusal> {
            optional_string(&args, name)
                .map_err(|(code, message)| TaskStartRefusal::Protocol(code, message))
        };
        let session = pick("session")?;
        let pattern = pick("pattern")?;
        let pack = pick("pack")?;
        let device = pick("device")?;
        let function = pick("function")?;
        match self.program_run(
            ProgramSpec {
                session: session.as_deref(),
                pattern: pattern.as_deref(),
                pack: pack.as_deref(),
                device: device.as_deref(),
                function: function.as_deref(),
            },
            &Value::Object(args),
            draft,
        ) {
            Ok(start) => Ok(ProgramTask {
                run: start.run,
                session: start.session,
                start: start.value,
            }),
            Err(error) => Err(TaskStartRefusal::Outcome(tool_result(
                &error.to_json(),
                true,
            ))),
        }
    }

    /// A task-surface call is a sign of life, exactly as a tool
    /// call is: fire the watchdog first if the window already
    /// elapsed in silence, then count this call as the latest
    /// heartbeat. This is what makes polling a task a valid way
    /// to keep its program alive — and silence still trips the
    /// watchdog, on either surface.
    pub(crate) fn note_task_activity(&self) {
        self.trip_watchdog();
        self.lock_state().note_activity();
    }

    /// The synchronous program stop, for a `tasks/cancel`: every
    /// output zeroed on the wire and the master latched off
    /// before the cancel answers — never a lazy flag the worker
    /// might notice later.
    pub(crate) fn stop_program_for_task(&self) {
        let _ = self.program_stop();
    }

    fn dispatch(
        &self,
        name: &str,
        arguments: Option<&Value>,
        draft: &mut Option<ReceiptDraft>,
    ) -> Result<Value, CallError> {
        match name {
            "ache_program_load" => {
                let args = arguments_object(arguments)?;
                check_fields_allowed(&args, &["kind", "spec", "id", "function"])?;
                let kind = required_string(&args, "kind")?;
                let spec = args
                    .get("spec")
                    .filter(|v| v.is_object())
                    .cloned()
                    .ok_or((INVALID_PARAMS, "`spec` must be an object".to_string()))?;
                let id = optional_string(&args, "id")?;
                let function = optional_string(&args, "function")?;
                Ok(self.program_load(&kind, &spec, id.as_deref(), function.as_deref())?)
            }
            "ache_program_run" => {
                let args = arguments_object(arguments)?;
                check_fields_allowed(&args, &["session", "pattern", "pack", "device", "function"])?;
                let pick = |name: &str| optional_string(&args, name);
                Ok(self
                    .program_run(
                        ProgramSpec {
                            session: pick("session")?.as_deref(),
                            pattern: pick("pattern")?.as_deref(),
                            pack: pick("pack")?.as_deref(),
                            device: pick("device")?.as_deref(),
                            function: pick("function")?.as_deref(),
                        },
                        &Value::Object(args.clone()),
                        draft,
                    )?
                    .value)
            }
            "ache_program_stop" => {
                check_no_arguments(arguments)?;
                Ok(self.program_stop()?)
            }
            "ache_program_event" => {
                let args = arguments_object(arguments)?;
                check_fields_allowed(&args, &["kind", "name", "value"])?;
                let kind = required_string(&args, "kind")?;
                let name = required_string(&args, "name")?;
                let value = match args.get("value") {
                    None | Some(Value::Null) => None,
                    Some(v) => Some(
                        v.as_f64()
                            .ok_or((INVALID_PARAMS, "`value` must be a number".to_string()))?,
                    ),
                };
                Ok(self.program_event(&kind, &name, value)?)
            }
            "ache_program_from_hits" => {
                let args = arguments_object(arguments)?;
                check_fields_allowed(&args, &["id", "function", "fps", "hits"])?;
                let id = required_string(&args, "id")?;
                let function = match optional_string(&args, "function")? {
                    Some(name) => Function::parse(&name)?,
                    None => Function::Vibrate,
                };
                let fps = required_int(&args, "fps")?;
                let fps = u32::try_from(fps).map_err(|_| {
                    (INVALID_PARAMS, "`fps` must be an integer in 1..=240".to_string())
                })?;
                let hits: Vec<HitSpan> =
                    serde_json::from_value(args.get("hits").cloned().unwrap_or(Value::Null))
                        .map_err(|e| (INVALID_PARAMS, format!("invalid hits: {e}")))?;
                let pattern = pattern_from_hits(&id, function, fps, &hits)?;
                Ok(json!({
                    "spec": serde_json::to_value(pattern.spec())
                        .expect("a typed spec always serializes"),
                    "hash": pattern.hash(),
                    "total_ms": pattern.total_ms(),
                }))
            }
            "ache_score_start" => {
                let args = arguments_object(arguments)?;
                check_fields_allowed(&args, &["parts"])?;
                let parts: Vec<ScorePart> =
                    serde_json::from_value(args.get("parts").cloned().unwrap_or(Value::Null))
                        .map_err(|e| (INVALID_PARAMS, format!("invalid score parts: {e}")))?;
                Ok(self.start_score(&parts)?)
            }
            "lovense_status" => {
                check_no_arguments(arguments)?;
                Ok(self.status())
            }
            "lovense_toys" => {
                check_no_arguments(arguments)?;
                Ok(self.toys()?)
            }
            "lovense_arm" => {
                check_no_arguments(arguments)?;
                Ok(self.arm(&json!({}), draft)?)
            }
            "lovense_disarm" => {
                check_no_arguments(arguments)?;
                Ok(self.disarm()?)
            }
            "lovense_stop" => {
                check_no_arguments(arguments)?;
                Ok(self.stop()?)
            }
            "ache_devices" => {
                check_no_arguments(arguments)?;
                Ok(self.devices()?)
            }
            "ache_device" => {
                let args = arguments_object(arguments)?;
                check_fields_allowed(&args, &["device"])?;
                let device = required_string(&args, "device")?;
                Ok(self.device(&device)?)
            }
            "ache_pairing" => {
                let args = arguments_object(arguments)?;
                check_fields_allowed(&args, &["action"])?;
                let action = required_string(&args, "action")?;
                Ok(self.pairing(&action)?)
            }
            "lovense_function" => {
                let args = arguments_object(arguments)?;
                check_fields_allowed(&args, &["feature", "strength", "time_sec", "toy", "device"])?;
                let device = optional_string(&args, "device")?;
                let intent = FunctionIntent {
                    feature: required_string(&args, "feature")?,
                    strength: required_int(&args, "strength")?,
                    time_ms: required_int(&args, "time_sec")?.saturating_mul(1_000),
                    toy: optional_string(&args, "toy")?,
                };
                Ok(self.run_output(
                    OutputIntent::Function(intent),
                    device.as_deref(),
                    name,
                    &Value::Object(args.clone()),
                    draft,
                )?)
            }
            "lovense_pattern" => {
                let args = arguments_object(arguments)?;
                check_fields_allowed(
                    &args,
                    &[
                        "features",
                        "interval_ms",
                        "strengths",
                        "time_sec",
                        "toy",
                        "device",
                    ],
                )?;
                let device = optional_string(&args, "device")?;
                let intent = PatternIntent {
                    features: optional_string(&args, "features")?.unwrap_or_default(),
                    interval_ms: required_int(&args, "interval_ms")?,
                    strengths: required_int_list(&args, "strengths")?,
                    time_ms: required_int(&args, "time_sec")?.saturating_mul(1_000),
                    toy: optional_string(&args, "toy")?,
                };
                Ok(self.run_output(
                    OutputIntent::Pattern(intent),
                    device.as_deref(),
                    name,
                    &Value::Object(args.clone()),
                    draft,
                )?)
            }
            "lovense_preset" => {
                let args = arguments_object(arguments)?;
                check_fields_allowed(&args, &["name", "time_sec", "toy", "device"])?;
                let device = optional_string(&args, "device")?;
                let intent = PresetIntent {
                    name: required_string(&args, "name")?,
                    time_ms: required_int(&args, "time_sec")?.saturating_mul(1_000),
                    toy: optional_string(&args, "toy")?,
                };
                Ok(self.run_output(
                    OutputIntent::Preset(intent),
                    device.as_deref(),
                    name,
                    &Value::Object(args.clone()),
                    draft,
                )?)
            }
            _ => unreachable!("tool names are validated before dispatch"),
        }
    }

    fn status(&self) -> Value {
        let probe = self.lovense.transport_probe();
        let (state, note) = match (self.config.transport, &probe) {
            (TransportKind::Mock, _) => (
                "mock",
                "mock transport: fixture toys only; no device or app is contacted",
            ),
            (TransportKind::Real, None) => (
                "unconfigured",
                "real transport with no host configured; nothing can reach the wire",
            ),
            (TransportKind::Real, Some(_)) => (
                "ready",
                "target configured but not verified; lovense_toys contacts it",
            ),
        };
        let target = probe.and_then(|probe| probe.target);
        let score_running = self.score.lock().unwrap().as_ref().is_some_and(|run| {
            !*run.cancelled.lock().unwrap() && *run.remaining.lock().unwrap() > 0
        });
        let program = self.program.lock().unwrap().as_ref().map(|run| {
            let report = run.report.lock().unwrap();
            let mut value = report.to_json(&run.session);
            value["running"] = json!(report.stop_reason.is_none());
            value
        });
        let safety = self.lock_state();
        json!({
            "program": program,
            "score_running": score_running,
            "state": state,
            "transport": self.config.transport.as_str(),
            "target": target,
            "armed": safety.armed(),
            "output_active": safety.output_active(),
            "session_health": safety.session_health(),
            "watchdog_trips": safety.watchdog_trips(),
            "last_event": safety.last_event(),
            "intensity_ceiling": self.config.intensity_ceiling,
            "watchdog_secs": self.config.watchdog_secs,
            "output_path": "gated: every output on every provider passes the one \
                decide() gate; stop, disarm, the watchdog, a session drop, and \
                shutdown each zero output on every provider and latch the master off",
            "note": note,
            "providers": {
                "lovense": self.lovense.probe().to_json(),
                "buttplug": self.buttplug.probe().to_json(),
                "serverapi": self.server_api.probe().to_json(),
                "tcode": self.tcode.probe().to_json(),
                "xtoys": self.xtoys.probe().to_json(),
                "ble": self.ble.probe().to_json(),
                "intiface": self.intiface.probe().to_json(),
                "joy": self.joy.probe().to_json(),
            },
            "server": { "name": SERVER_NAME, "version": SERVER_VERSION },
        })
    }

    /// The MCP Apps status board's snapshot (SEP-1865): the same
    /// read-only state the status tools serve, gathered at read
    /// time for `app::render_board`. Read-only in shape — it arms
    /// nothing and causes no output; a provider that cannot
    /// enumerate contributes its typed error as data, exactly as
    /// `ache_devices` reports it, and the board renders that
    /// honestly instead of failing the read.
    pub(crate) fn app_snapshot(&self) -> Value {
        let devices = match self.devices() {
            Ok(value) => value,
            Err(error) => error.to_json(),
        };
        let toys = match self.toys() {
            Ok(value) => value,
            Err(error) => error.to_json(),
        };
        let library = self.library.lock().unwrap();
        json!({
            "status": self.status(),
            "devices": devices,
            "toys": toys,
            "library": {
                "patterns": library.patterns.keys().collect::<Vec<_>>(),
                "packs": library.packs.keys().collect::<Vec<_>>(),
                "automations": library.automations.keys().collect::<Vec<_>>(),
                "sessions": library.sessions.keys().collect::<Vec<_>>(),
            },
        })
    }

    fn toys(&self) -> Result<Value, AcheError> {
        // The provider applies the config gate first, so a real
        // transport without a host never reaches any transport,
        // whatever was injected.
        let toys = self.lovense.toys()?;
        let source = match self.config.transport {
            TransportKind::Mock => "mock_fixture",
            TransportKind::Real => "live_discovery",
        };
        Ok(json!({
            "transport": self.config.transport.as_str(),
            "source": source,
            "count": toys.len(),
            "toys": toys,
        }))
    }

    /// Unified discovery: every device either provider can see, in
    /// the unified model, with a per-provider account of what
    /// happened. A provider that cannot enumerate contributes its
    /// typed error to its entry — never silence — and the call itself
    /// fails only when NO provider could enumerate at all.
    fn devices(&self) -> Result<Value, AcheError> {
        let mut all: Vec<Device> = Vec::new();
        let mut providers = Map::new();
        let mut enumerated = false;
        let mut first_error: Option<AcheError> = None;
        for provider in [
            self.lovense.as_ref() as &dyn DeviceProvider,
            self.buttplug.as_ref() as &dyn DeviceProvider,
            self.server_api.as_ref() as &dyn DeviceProvider,
            self.tcode.as_ref() as &dyn DeviceProvider,
            self.xtoys.as_ref() as &dyn DeviceProvider,
            self.ble.as_ref() as &dyn DeviceProvider,
            self.intiface.as_ref() as &dyn DeviceProvider,
            self.joy.as_ref() as &dyn DeviceProvider,
        ] {
            let probe = provider.probe();
            let mut entry = Map::new();
            entry.insert("state".into(), json!(probe.state));
            entry.insert("available".into(), json!(probe.available));
            match provider.discover() {
                Ok(devices) => {
                    enumerated = true;
                    entry.insert("count".into(), json!(devices.len()));
                    all.extend(devices);
                }
                Err(error) => {
                    entry.insert("error".into(), error.to_json()["error"].clone());
                    if first_error.is_none() {
                        first_error = Some(error);
                    }
                }
            }
            providers.insert(probe.provider.as_str().into(), Value::Object(entry));
        }
        if !enumerated {
            return Err(first_error.expect("no provider enumerated and none errored"));
        }
        Ok(json!({
            "count": all.len(),
            "devices": all.iter().map(Device::to_json).collect::<Vec<_>>(),
            "providers": Value::Object(providers),
        }))
    }

    /// One device by unified id, with its capabilities as data.
    fn device(&self, id: &str) -> Result<Value, AcheError> {
        Ok(self.resolve_device(id)?.to_json())
    }

    /// The Server API pairing surface (D-1451). `status` presents
    /// pairing state — presence only, never a credential value.
    /// `request_qr` is the explicit operator act that asks Lovense
    /// for a QR code for the Owner to scan in the Remote app; it
    /// pairs nothing itself and can cause no device output. The
    /// provider's config enablement is the approval boundary: a
    /// disabled provider's pairing surface refuses both actions.
    fn pairing(&self, action: &str) -> Result<Value, AcheError> {
        match action {
            "status" => Ok(self.pairing.pairing_state().to_json()),
            "request_qr" => {
                let qr = self.pairing.request_qr()?;
                Ok(json!({
                    "qr": qr.to_json(),
                    "note": "scan this code in Lovense Remote to pair; pairing \
                        completes in the app, and the resulting user id is placed \
                        in the password store at the configured uid entry as the \
                        final step",
                }))
            }
            other => Err(AcheError::new(
                ErrorCode::RequestInvalid,
                format!("pairing action {other:?} must be `status` or `request_qr`"),
            )),
        }
    }

    /// Resolve a unified device id to the device, asking only the
    /// provider the id names. A provider that cannot enumerate
    /// surfaces its own typed error — absence is never claimed on the
    /// word of a provider that could not look.
    fn resolve_device(&self, id: &str) -> Result<Device, AcheError> {
        if id.len() > TOY_ID_BYTES_MAX || id.chars().any(char::is_control) {
            return Err(AcheError::new(
                ErrorCode::RequestInvalid,
                format!(
                    "device id must be at most {TOY_ID_BYTES_MAX} bytes with no control characters"
                ),
            ));
        }
        let provider: &dyn DeviceProvider = if id.starts_with("lovense:") {
            self.lovense.as_ref()
        } else if id.starts_with("buttplug:") {
            self.buttplug.as_ref()
        } else if id.starts_with("serverapi:") {
            self.server_api.as_ref()
        } else if id.starts_with("tcode:") {
            self.tcode.as_ref()
        } else if id.starts_with("xtoys:") {
            self.xtoys.as_ref()
        } else if id.starts_with("ble:") {
            self.ble.as_ref()
        } else if id.starts_with("intiface:") {
            self.intiface.as_ref()
        } else if id.starts_with("joy:") {
            self.joy.as_ref()
        } else {
            return Err(AcheError::new(
                ErrorCode::RequestInvalid,
                format!(
                    "device id {id:?} must start with `lovense:`, `buttplug:`, `serverapi:`, `tcode:`, `xtoys:`, `ble:`, `intiface:`, or `joy:`"
                ),
            ));
        };
        let devices = provider.discover()?;
        devices
            .into_iter()
            .find(|device| device.id == id)
            .ok_or_else(|| {
                AcheError::new(
                    ErrorCode::DeviceNotFound,
                    format!("no device {id:?} is present"),
                )
            })
    }

    /// Arm the master toggle. Explicit, always: nothing else in the
    /// server arms, and arming refuses without a target. The arm
    /// precondition is itself a gate decision (gate `"arm"`): its
    /// outcome is recorded as a receipt draft, allow or deny.
    fn arm(&self, arguments: &Value, draft: &mut Option<ReceiptDraft>) -> Result<Value, AcheError> {
        if !self.target_configured() {
            *draft = Some(ReceiptDraft::deny(
                "arm",
                "lovense_arm",
                arguments,
                ErrorCode::TargetUnconfigured.as_str(),
                self.snapshot().armed,
            ));
            return Err(AcheError::new(
                ErrorCode::TargetUnconfigured,
                "no target is configured; arming is refused",
            ));
        }
        let output_active = {
            let mut state = self.lock_state();
            state.arm();
            state.output_active()
        };
        *draft = Some(ReceiptDraft::allow(
            "arm",
            "lovense_arm",
            arguments,
            json!({ "armed": true }),
            true,
        ));
        Ok(json!({
            "armed": true,
            "output_active": output_active,
            "intensity_ceiling": self.config.intensity_ceiling,
            "watchdog_secs": self.config.watchdog_secs,
        }))
    }

    /// Master off. If output is active it is zeroed on the wire first,
    /// synchronously, before this call answers.
    fn disarm(&self) -> Result<Value, AcheError> {
        let stop_sent = self.zero_output("disarm: output zeroed")?;
        Ok(json!({
            "armed": false,
            "output_active": false,
            "stop_sent": stop_sent,
        }))
    }

    /// The panic zero. The gate allows it in every state; it zeroes
    /// output on the wire synchronously and latches the master off, so
    /// recovery is always a fresh explicit arm.
    fn stop(&self) -> Result<Value, AcheError> {
        let stop_sent = self.zero_output("stop: output zeroed")?;
        Ok(json!({
            "armed": false,
            "output_active": false,
            "stop_sent": stop_sent,
            "effective": { "action": "Stop", "strength": 0, "time_ms": 0, "toy": "" },
        }))
    }

    /// Zero output and latch the master off. The wire zero is sent
    /// whenever a target exists — even when our state believes nothing
    /// is active, because a panic stop must not trust a possibly stale
    /// belief over a harmless redundant zero — and the state flips in
    /// the same call, so the zero is synchronous either way. A failed
    /// send is a session drop (state still zeroes; the error surfaces).
    /// Returns whether a stop body was actually sent.
    fn zero_output(&self, event: &str) -> Result<bool, AcheError> {
        let _output = self.output_lock.lock().unwrap();
        let sent = self.send_stop_strict()?;
        self.lock_state().zero_and_disarm(event);
        Ok(sent)
    }

    /// Zero every provider. All providers are ALWAYS attempted, even
    /// when the first fails: a panic stop that leaves another
    /// provider running because the first one's send failed is not a
    /// stop. `Ok(false)` means no provider had a target to zero: the
    /// local zero still stands. A zero failure on any provider
    /// marks the session dropped; the first failure is the error.
    fn send_stop_strict(&self) -> Result<bool, AcheError> {
        self.cancel_score();
        self.reset_rumble();
        self.reset_game();
        self.cancel_program();
        let lovense = self.lovense.zero();
        let buttplug = self.buttplug.zero();
        let server_api = self.server_api.zero();
        let tcode = self.tcode.zero();
        let xtoys = self.xtoys.zero();
        let ble = self.ble.zero();
        let intiface = self.intiface.zero();
        let joy = self.joy.zero();
        match (
            lovense, buttplug, server_api, tcode, xtoys, ble, intiface, joy,
        ) {
            (
                Ok(lovense_sent),
                Ok(buttplug_sent),
                Ok(server_api_sent),
                Ok(tcode_sent),
                Ok(xtoys_sent),
                Ok(ble_sent),
                Ok(intiface_sent),
                Ok(joy_sent),
            ) => Ok(lovense_sent
                || buttplug_sent
                || server_api_sent
                || tcode_sent
                || xtoys_sent
                || ble_sent
                || intiface_sent
                || joy_sent),
            (Err(error), _, _, _, _, _, _, _)
            | (_, Err(error), _, _, _, _, _, _)
            | (_, _, Err(error), _, _, _, _, _)
            | (_, _, _, Err(error), _, _, _, _)
            | (_, _, _, _, Err(error), _, _, _)
            | (_, _, _, _, _, Err(error), _, _)
            | (_, _, _, _, _, _, Err(error), _)
            | (_, _, _, _, _, _, _, Err(error)) => {
                self.lock_state().on_session_drop();
                Err(error)
            }
        }
    }

    /// Best-effort zero on every provider, for the paths that must
    /// never fail: a watchdog trip, shutdown, recovery after a drop.
    /// All are attempted even when one fails (never short-circuited).
    /// State has already been zeroed by the caller; a failure here
    /// means the session is gone and is recorded as a drop.
    fn send_stop_best_effort(&self) {
        self.cancel_score();
        self.reset_rumble();
        self.reset_game();
        self.cancel_program();
        let lovense_failed = self.lovense.zero().is_err();
        let buttplug_failed = self.buttplug.zero().is_err();
        let server_api_failed = self.server_api.zero().is_err();
        let tcode_failed = self.tcode.zero().is_err();
        let xtoys_failed = self.xtoys.zero().is_err();
        let ble_failed = self.ble.zero().is_err();
        let intiface_failed = self.intiface.zero().is_err();
        let joy_failed = self.joy.zero().is_err();
        if lovense_failed
            || buttplug_failed
            || server_api_failed
            || tcode_failed
            || xtoys_failed
            || ble_failed
            || intiface_failed
            || joy_failed
        {
            self.lock_state().on_session_drop();
        }
    }

    /// Run one gated output intent (function, pattern, preset). Without
    /// a `device` argument this is the original Lovense path, unchanged:
    /// `decide()` against the Lovense caps, the gate's body onto the
    /// transport. With a unified `device` id, the intent is planned by
    /// the same gate against that device's own capabilities
    /// (`decide_plan`) and executed by the device's provider. A deny is
    /// final and sends nothing, on either path. A send failure is a
    /// session drop: output state zeroes, the master latches off, and a
    /// best-effort zero on every provider follows the failed command.
    fn run_output(
        &self,
        intent: OutputIntent,
        device: Option<&str>,
        tool: &str,
        arguments: &Value,
        draft: &mut Option<ReceiptDraft>,
    ) -> Result<Value, AcheError> {
        let _output = self.output_lock.lock().unwrap();
        if self.score_running() {
            return Err(AcheError::new(
                ErrorCode::RequestInvalid,
                "stop the running score before other output",
            ));
        }
        if self.program_running() {
            return Err(AcheError::new(
                ErrorCode::RequestInvalid,
                "stop the running program before other output",
            ));
        }
        let snapshot = self.snapshot();
        let Some(device_id) = device else {
            let (body, effective, clamped) = match decide(&snapshot, &intent) {
                Decision::Allow {
                    body,
                    effective,
                    clamped,
                } => {
                    *draft = Some(ReceiptDraft::allow(
                        "decide",
                        tool,
                        arguments,
                        effective.clone(),
                        snapshot.armed,
                    ));
                    (body, effective, clamped)
                }
                Decision::Deny(error) => {
                    *draft = Some(ReceiptDraft::deny(
                        "decide",
                        tool,
                        arguments,
                        error.code.as_str(),
                        snapshot.armed,
                    ));
                    return Err(error);
                }
            };
            return self.finish_output(
                self.lovense.send_gate_body(&body),
                json!({
                    "sent": true,
                    "gate": { "decision": "allow", "clamped": clamped },
                    "effective": effective,
                    "command": body,
                }),
            );
        };
        // Unified routing: resolve the device (its provider enumerates;
        // a provider that cannot look surfaces its own typed error),
        // plan against its capabilities, execute through its provider.
        let target = self.resolve_device(device_id)?;
        let intent = retarget(intent, &target);
        let plan = match decide_plan(&snapshot, &intent, &target.caps()) {
            Ok(plan) => {
                // The gate's authorised values for this plan, in
                // the same shape the result below carries.
                let authorised = match target.provider {
                    ProviderId::Lovense => lovense_wire(&plan).1,
                    _ => plan_effective(&plan),
                };
                *draft = Some(ReceiptDraft::allow(
                    "decide",
                    tool,
                    arguments,
                    authorised,
                    snapshot.armed,
                ));
                plan
            }
            Err(error) => {
                *draft = Some(ReceiptDraft::deny(
                    "decide",
                    tool,
                    arguments,
                    error.code.as_str(),
                    snapshot.armed,
                ));
                return Err(error);
            }
        };
        let clamped = plan.clamped();
        match target.provider {
            ProviderId::Lovense => {
                let (body, effective) = lovense_wire(&plan);
                self.finish_output(
                    self.lovense.send_gate_body(&body),
                    json!({
                        "sent": true,
                        "provider": "lovense",
                        "device": target.id,
                        "gate": { "decision": "allow", "clamped": clamped },
                        "effective": effective,
                        "command": body,
                    }),
                )
            }
            ProviderId::Buttplug => {
                let effective = plan_effective(&plan);
                self.finish_output(
                    self.buttplug.execute(&plan),
                    json!({
                        "sent": true,
                        "provider": "buttplug",
                        "device": target.id,
                        "gate": { "decision": "allow", "clamped": clamped },
                        "effective": effective,
                    }),
                )
            }
            ProviderId::ServerApi => {
                let effective = plan_effective(&plan);
                self.finish_output(
                    self.server_api.execute(&plan),
                    json!({
                        "sent": true,
                        "provider": "serverapi",
                        "device": target.id,
                        "gate": { "decision": "allow", "clamped": clamped },
                        "effective": effective,
                    }),
                )
            }
            // The gate already refuses every function/pattern/preset on
            // a TCode device (its capabilities are axes); this arm is a
            // second refusal, never a session drop.
            ProviderId::Tcode => Err(AcheError::new(
                ErrorCode::CapabilityUnsupported,
                "tcode devices take axis frames from ache_program_run only",
            )),
            ProviderId::Xtoys => {
                let effective = plan_effective(&plan);
                self.finish_output(
                    self.xtoys.execute(&plan),
                    json!({
                        "sent": true,
                        "provider": "xtoys",
                        "device": target.id,
                        "gate": { "decision": "allow", "clamped": clamped },
                        "effective": effective,
                    }),
                )
            }
            ProviderId::Ble => {
                let effective = plan_effective(&plan);
                self.finish_output(
                    self.ble.execute(&plan),
                    json!({
                        "sent": true,
                        "provider": "ble",
                        "device": target.id,
                        "gate": { "decision": "allow", "clamped": clamped },
                        "effective": effective,
                    }),
                )
            }
            ProviderId::Intiface => {
                let effective = plan_effective(&plan);
                self.finish_output(
                    self.intiface.execute(&plan),
                    json!({
                        "sent": true,
                        "provider": "intiface",
                        "device": target.id,
                        "gate": { "decision": "allow", "clamped": clamped },
                        "effective": effective,
                    }),
                )
            }
            ProviderId::Joy => {
                let effective = plan_effective(&plan);
                self.finish_output(
                    self.joy.execute(&plan),
                    json!({
                        "sent": true,
                        "provider": "joy",
                        "device": target.id,
                        "gate": { "decision": "allow", "clamped": clamped },
                        "effective": effective,
                    }),
                )
            }
        }
    }

    fn cancel_score(&self) {
        if let Some(run) = self.score.lock().unwrap().take() {
            *run.cancelled.lock().unwrap() = true;
            run.wake.notify_all();
        }
    }

    fn score_running(&self) -> bool {
        self.score.lock().unwrap().as_ref().is_some_and(|run| {
            !*run.cancelled.lock().unwrap() && *run.remaining.lock().unwrap() > 0
        })
    }

    fn start_score(&self, parts: &[ScorePart]) -> Result<Value, AcheError> {
        let _output = self.output_lock.lock().unwrap();
        if self.lock_state().output_active() || self.program_running() {
            return Err(AcheError::new(
                ErrorCode::RequestInvalid,
                "stop active output before starting a score",
            ));
        }
        let mut targets = Vec::new();
        let mut devices = Vec::new();
        for part in parts {
            if let Ok(device) = self.resolve_device(&part.device) {
                let selector = match device.provider {
                    ProviderId::Lovense => device.id.strip_prefix("lovense:").unwrap().to_string(),
                    ProviderId::ServerApi => {
                        device.id.strip_prefix("serverapi:").unwrap().to_string()
                    }
                    ProviderId::Buttplug
                    | ProviderId::Tcode
                    | ProviderId::Xtoys
                    | ProviderId::Ble
                    | ProviderId::Intiface
                    | ProviderId::Joy => device.id.clone(),
                };
                targets.push((device.id.clone(), selector, device.caps()));
                devices.push(device);
            }
        }
        let plans = decide_score(&self.snapshot(), parts, &targets)?;
        let verdict: Vec<Value> = plans
            .iter()
            .map(|part| {
                json!({
                    "device": part.device,
                    "segments": part.segments.iter().map(|p| json!({
                        "effective": plan_effective(p), "clamped": p.clamped()
                    })).collect::<Vec<_>>()
                })
            })
            .collect();
        let run = Arc::new(ScoreRun {
            cancelled: Mutex::new(false),
            wake: Condvar::new(),
            remaining: Mutex::new(plans.len()),
        });
        *self.score.lock().unwrap() = Some(run.clone());
        self.lock_state().mark_output_started();
        for part in plans {
            let provider: Arc<dyn DeviceProvider> = match devices
                .iter()
                .find(|d| d.id == part.device)
                .unwrap()
                .provider
            {
                ProviderId::Lovense => self.lovense.clone(),
                ProviderId::Buttplug => self.buttplug.clone(),
                ProviderId::ServerApi => self.server_api.clone(),
                ProviderId::Tcode => self.tcode.clone(),
                ProviderId::Xtoys => self.xtoys.clone(),
                ProviderId::Ble => self.ble.clone(),
                ProviderId::Intiface => self.intiface.clone(),
                ProviderId::Joy => self.joy.clone(),
            };
            let run = run.clone();
            let output_lock = self.output_lock.clone();
            let state = self.state.clone();
            let lovense = self.lovense.clone();
            let buttplug = self.buttplug.clone();
            let server_api = self.server_api.clone();
            let tcode = self.tcode.clone();
            let xtoys = self.xtoys.clone();
            let ble = self.ble.clone();
            let intiface = self.intiface.clone();
            let joy = self.joy.clone();
            let rumble = Arc::clone(&self.rumble);
            let rumble_targets = Arc::clone(&self.rumble_targets);
            let game = Arc::clone(&self.game);
            let game_targets = Arc::clone(&self.game_targets);
            // One independently waiting stream per device. Only sends are
            // serialized; no stream owns the lock during its duration.
            let spawned = std::thread::Builder::new()
                .name("ache-score".into())
                .spawn(move || {
                    for (index, plan) in part.segments.iter().enumerate() {
                        {
                            let _output = output_lock.lock().unwrap();
                            if *run.cancelled.lock().unwrap() {
                                return;
                            }
                            let previous_zero = if index > 0 {
                                let mut zero = part.segments[index - 1].clone();
                                if let AllowedOutput::Function { strength, .. } = &mut zero {
                                    *strength = 0;
                                }
                                provider.execute(&zero)
                            } else {
                                Ok(())
                            };
                            if previous_zero.and_then(|()| provider.execute(plan)).is_err() {
                                *run.cancelled.lock().unwrap() = true;
                                run.wake.notify_all();
                                state.lock().unwrap().on_session_drop();
                                let _ = lovense.zero();
                                let _ = buttplug.zero();
                                let _ = server_api.zero();
                                let _ = tcode.zero();
                                let _ = xtoys.zero();
                                let _ = ble.zero();
                                let _ = intiface.zero();
                                let _ = joy.zero();
                                drain_input_routers(&rumble, &rumble_targets, &game, &game_targets);
                                return;
                            }
                        }
                        let AllowedOutput::Function { time_ms, .. } = plan else {
                            unreachable!()
                        };
                        let cancelled = run.cancelled.lock().unwrap();
                        let (cancelled, _) = run
                            .wake
                            .wait_timeout_while(
                                cancelled,
                                Duration::from_millis(*time_ms as u64),
                                |cancelled| !*cancelled,
                            )
                            .unwrap();
                        if *cancelled {
                            return;
                        }
                    }
                    let _output = output_lock.lock().unwrap();
                    if *run.cancelled.lock().unwrap() {
                        return;
                    }
                    // Explicit per-device zero on completion, through an already
                    // approved action and selector; never a broadcast part stop.
                    let mut zero = part.segments.last().unwrap().clone();
                    if let AllowedOutput::Function { strength, .. } = &mut zero {
                        *strength = 0;
                    }
                    if provider.execute(&zero).is_err() {
                        *run.cancelled.lock().unwrap() = true;
                        run.wake.notify_all();
                        state.lock().unwrap().on_session_drop();
                        let _ = lovense.zero();
                        let _ = buttplug.zero();
                        let _ = server_api.zero();
                        let _ = tcode.zero();
                        let _ = xtoys.zero();
                        let _ = ble.zero();
                        let _ = intiface.zero();
                        let _ = joy.zero();
                        drain_input_routers(&rumble, &rumble_targets, &game, &game_targets);
                        return;
                    }
                    drain_input_routers(&rumble, &rumble_targets, &game, &game_targets);
                    let mut remaining = run.remaining.lock().unwrap();
                    *remaining -= 1;
                    if *remaining == 0 {
                        state
                            .lock()
                            .unwrap()
                            .zero_and_disarm("score completed; re-arm required");
                    }
                });
            if let Err(error) = spawned {
                self.lock_state().on_session_drop();
                self.send_stop_best_effort();
                return Err(AcheError::new(
                    ErrorCode::RequestInvalid,
                    format!("score worker failed: {error}"),
                ));
            }
        }
        Ok(json!({"gate": {"decision": "allow"}, "parts": verdict, "started": true}))
    }

    // ------------------------------------------------ program engine

    fn cancel_program(&self) {
        if let Some(run) = self.program.lock().unwrap().as_ref() {
            *run.cancelled.lock().unwrap() = true;
            run.wake.notify_all();
        }
    }

    fn program_running(&self) -> bool {
        self.program.lock().unwrap().as_ref().is_some_and(|run| {
            !*run.cancelled.lock().unwrap() && run.report.lock().unwrap().stop_reason.is_none()
        })
    }

    /// Every device any provider reports now; a provider that cannot
    /// enumerate contributes nothing (the session then names a device
    /// that is absent, which refuses by name).
    fn all_devices(&self) -> Vec<Device> {
        [
            self.lovense.as_ref() as &dyn DeviceProvider,
            self.buttplug.as_ref() as &dyn DeviceProvider,
            self.server_api.as_ref() as &dyn DeviceProvider,
            self.tcode.as_ref() as &dyn DeviceProvider,
            self.intiface.as_ref() as &dyn DeviceProvider,
        ]
        .iter()
        .filter_map(|p| p.discover().ok())
        .flatten()
        .collect()
    }

    /// Load one frozen spec into the library. Loading validates and
    /// hashes; it can cause no output and is safe while disarmed.
    fn program_load(
        &self,
        kind: &str,
        spec: &Value,
        id: Option<&str>,
        function: Option<&str>,
    ) -> Result<Value, AcheError> {
        let refuse = |m: &str| Err(AcheError::new(ErrorCode::RequestInvalid, m.to_string()));
        if (id.is_some() || function.is_some()) && kind != "funscript" {
            return refuse("`id` and `function` apply to kind funscript only");
        }
        let mut library = self.library.lock().unwrap();
        let full = |n: usize| n >= LIBRARY_ENTRIES_MAX;
        let ceiling = self.config.intensity_ceiling;
        let pattern_entry = |library: &mut Library, p: Pattern| -> Result<Value, AcheError> {
            if full(library.patterns.len()) && !library.patterns.contains_key(p.id()) {
                return Err(AcheError::new(
                    ErrorCode::RequestInvalid,
                    "the pattern library is full",
                ));
            }
            let mut value = json!({"kind": "pattern", "id": p.id(), "hash": p.hash(),
                "function": p.function().as_str(), "total_ms": p.total_ms()});
            // A3 load-time advisory (feature-adaptation DESIGN.md
            // §3): advisory ONLY — it neither refuses the load nor
            // pre-approves the run. Each step whose implied
            // strength at the function's gate maximum exceeds the
            // CURRENT config ceiling is named, so the operator
            // sees at load the step a run would stop at. The
            // play-time law still decides at emission, against
            // live state.
            if let Some(feature) = p.function().gate_feature()
                && let Some(api_max) = feature_api_max(feature)
            {
                let advisories: Vec<Value> = p
                    .sample(EXPRESSION_TICK_MS, 0)
                    .iter()
                    .enumerate()
                    .filter_map(|(step, percent)| {
                        let strength = (u32::from(*percent) * u32::from(api_max) + 50) / 100;
                        (strength > u32::from(ceiling)).then(|| {
                            json!({"step": step, "t_ms": step as u64 * EXPRESSION_TICK_MS,
                                "percent": percent, "strength": strength})
                        })
                    })
                    .collect();
                if !advisories.is_empty() {
                    value["advisories"] = Value::Array(advisories);
                }
            }
            library.patterns.insert(p.id().to_string(), p);
            Ok(value)
        };
        match kind {
            "pattern" => pattern_entry(&mut library, Pattern::from_json(spec)?),
            "depth" => pattern_entry(&mut library, crate::provider_tcode::depth_pattern(spec)?),
            "funscript" => {
                let (Some(id), Some(function)) = (id, function) else {
                    return refuse("kind funscript needs `id` and `function`");
                };
                let function = Function::parse(function)?;
                pattern_entry(&mut library, crate::funscript::import(id, function, spec)?)
            }
            "pack" => {
                let pack = crate::funscript::import_pack(spec)?;
                if full(library.packs.len()) && !library.packs.contains_key(&pack.id) {
                    return refuse("the pack library is full");
                }
                let value = json!({"kind": "pack", "id": pack.id, "hash": pack.hash,
                    "total_ms": pack.total_ms,
                    "channels": pack.channels.iter().map(|c| c.function.as_str()).collect::<Vec<_>>()});
                library.packs.insert(pack.id.clone(), pack);
                Ok(value)
            }
            "automation" => {
                let a = Automation::from_json(spec)?;
                if full(library.automations.len()) && !library.automations.contains_key(a.id()) {
                    return refuse("the automation library is full");
                }
                let value = json!({"kind": "automation", "id": a.id(), "hash": a.hash(),
                    "controls": a.control_ids()});
                library.automations.insert(a.id().to_string(), a);
                Ok(value)
            }
            "session" => {
                drop(library);
                let devices = self.all_devices();
                let library_guard = self.library.lock().unwrap();
                let compiled = CompiledSession::compile(spec, &library_guard, &devices)?;
                drop(library_guard);
                let mut library = self.library.lock().unwrap();
                if full(library.sessions.len()) && !library.sessions.contains_key(&compiled.id) {
                    return refuse("the session library is full");
                }
                library.sessions.insert(compiled.id.clone(), spec.clone());
                library
                    .session_hashes
                    .insert(compiled.id.clone(), compiled.hash.clone());
                Ok(
                    json!({"kind": "session", "id": compiled.id, "hash": compiled.hash,
                    "duration_ms": compiled.duration_ms,
                    "lanes": compiled.lanes.iter().map(|l| l.binding.clone()).collect::<Vec<_>>()}),
                )
            }
            other => Err(AcheError::new(
                ErrorCode::RequestInvalid,
                format!(
                    "kind {other:?} must be pattern, funscript, pack, depth, automation, or session"
                ),
            )),
        }
    }

    /// Start one program: a loaded session, or one pattern / pack on one
    /// device (a one-binding session). Requires the armed state; the
    /// program then runs until its bound, a stop, a watchdog trip (the
    /// heartbeat is required, as for scores), or a session drop.
    ///
    /// The start's gate checks (the state half of the gate) record a
    /// receipt draft: a denial at either check, and the allow at a
    /// successful start. Refusals before the gate (unknown spec,
    /// compile failure, busy) record none — no decision was made.
    fn program_run(
        &self,
        selectors: ProgramSpec<'_>,
        arguments: &Value,
        draft: &mut Option<ReceiptDraft>,
    ) -> Result<ProgramStart, AcheError> {
        let ProgramSpec {
            session,
            pattern,
            pack,
            device,
            function,
        } = selectors;
        let refuse = |m: String| Err(AcheError::new(ErrorCode::RequestInvalid, m));
        let mut load_hash: Option<String> = None;
        let spec = {
            let library = self.library.lock().unwrap();
            match (session, pattern, pack, device) {
                (Some(id), None, None, None) if function.is_none() => {
                    match library.sessions.get(id) {
                        Some(spec) => {
                            load_hash = library.session_hashes.get(id).cloned();
                            spec.clone()
                        }
                        None => return refuse(format!("session {id:?} is not loaded")),
                    }
                }
                (None, Some(id), None, Some(device)) => {
                    let Some(p) = library.patterns.get(id) else {
                        return refuse(format!("pattern {id:?} is not loaded"));
                    };
                    let bound = match function {
                        Some(f) => Function::parse(f)?,
                        None if p.function() == Function::Generic => {
                            return refuse("a Generic pattern needs `function`".into());
                        }
                        None => p.function(),
                    };
                    json!({"format": SESSION_FORMAT, "id": format!("run.{id}"), "duration_ms": p.total_ms(),
                        "bindings": [{"id": "main", "device": device, "function": bound, "source": {"pattern": id}}]})
                }
                (None, None, Some(id), Some(device)) if function.is_none() => {
                    let Some(p) = library.packs.get(id) else {
                        return refuse(format!("pack {id:?} is not loaded"));
                    };
                    json!({"format": SESSION_FORMAT, "id": format!("run.{id}"), "duration_ms": p.total_ms,
                        "bindings": [{"id": "main", "device": device, "source": {"pack": id}}]})
                }
                _ => {
                    return refuse(
                        "give `session`, or `pattern` + `device` (+ `function`), or `pack` + `device`".into(),
                    );
                }
            }
        };
        let devices = self.all_devices();
        let compiled = {
            let library = self.library.lock().unwrap();
            Arc::new(CompiledSession::compile(&spec, &library, &devices)?)
        };
        // A3 freeze binding (feature-adaptation DESIGN.md §3): a
        // session run binds the freeze it was loaded under. If a
        // member document changed after load — one byte is
        // enough — the recompiled hash differs and the run
        // refuses here, before any state changes or emissions.
        if let Some(expected) = &load_hash
            && *expected != compiled.hash
        {
            return refuse(format!(
                "freeze_mismatch: session {session:?} was loaded under freeze {expected} \
                 but its members now compile to {}; a run binds the load-time freeze — \
                 reload the session to run the changed members \
                 (feature-adaptation DESIGN.md §3)",
                compiled.hash
            ));
        }
        let _output = self.output_lock.lock().unwrap();
        if self.score_running() || self.program_running() || self.lock_state().output_active() {
            return refuse("stop active output before starting a program".into());
        }
        // The state half of the gate, up front: the same refusal every
        // command would meet, before a thread exists.
        let snapshot = self.snapshot();
        if !snapshot.target_configured {
            *draft = Some(ReceiptDraft::deny(
                "decide",
                PROGRAM_RUN_TOOL,
                arguments,
                ErrorCode::TargetUnconfigured.as_str(),
                snapshot.armed,
            ));
            return Err(AcheError::new(
                ErrorCode::TargetUnconfigured,
                "no target is configured; output is impossible",
            ));
        }
        if !snapshot.armed {
            *draft = Some(ReceiptDraft::deny(
                "decide",
                PROGRAM_RUN_TOOL,
                arguments,
                ErrorCode::NotArmed.as_str(),
                snapshot.armed,
            ));
            return Err(AcheError::new(
                ErrorCode::NotArmed,
                "the master toggle is off; call lovense_arm first (arming is always explicit)",
            ));
        }
        let run = Arc::new(ProgramRun {
            cancelled: Mutex::new(false),
            wake: Condvar::new(),
            events: Mutex::new(Vec::new()),
            session: Arc::clone(&compiled),
            report: Mutex::new(ProgramReport::default()),
        });
        *self.program.lock().unwrap() = Some(Arc::clone(&run));
        self.lock_state().mark_output_started();
        let worker = ProgramWorker {
            run: Arc::clone(&run),
            output_lock: Arc::clone(&self.output_lock),
            state: Arc::clone(&self.state),
            ceiling: self.config.intensity_ceiling,
            lovense: Arc::clone(&self.lovense),
            buttplug: Arc::clone(&self.buttplug),
            server_api: Arc::clone(&self.server_api),
            tcode: Arc::clone(&self.tcode),
            xtoys: Arc::clone(&self.xtoys),
            ble: Arc::clone(&self.ble),
            intiface: Arc::clone(&self.intiface),
            joy: Arc::clone(&self.joy),
            rumble: Arc::clone(&self.rumble),
            rumble_targets: Arc::clone(&self.rumble_targets),
            game: Arc::clone(&self.game),
            game_targets: Arc::clone(&self.game_targets),
        };
        if let Err(error) = std::thread::Builder::new()
            .name("ache-program".into())
            .spawn(move || worker.run())
        {
            run.report
                .lock()
                .unwrap()
                .finish(format!("worker failed: {error}"), Vec::new());
            self.lock_state().on_session_drop();
            self.send_stop_best_effort();
            return refuse(format!("program worker failed: {error}"));
        }
        let value = json!({
            "started": true,
            "gate": {"decision": "allow"},
            "session": compiled.id,
            "session_hash": compiled.hash,
            "duration_ms": compiled.duration_ms,
            "lanes": compiled.lanes.iter().map(|l| json!({
                "binding": l.binding, "device": compiled.devices[l.device].id,
                "function": l.function.as_str()})).collect::<Vec<_>>(),
            "note": "heartbeat required: any tool call within the watchdog window keeps the \
                program alive; silence trips the watchdog and zeroes every output",
        });
        *draft = Some(ReceiptDraft::allow(
            "decide",
            PROGRAM_RUN_TOOL,
            arguments,
            json!({
                "session": value["session"],
                "session_hash": value["session_hash"],
                "duration_ms": value["duration_ms"],
                "lanes": value["lanes"],
            }),
            snapshot.armed,
        ));
        Ok(ProgramStart {
            value,
            run,
            session: compiled,
        })
    }

    /// Stop the program: ache's synchronous stop (every output zeroed,
    /// master latched off), then the run artefact.
    fn program_stop(&self) -> Result<Value, AcheError> {
        let stop_sent = self.zero_output("program stop: output zeroed")?;
        let run = self.program.lock().unwrap().clone();
        Ok(json!({
            "armed": false,
            "output_active": false,
            "stop_sent": stop_sent,
            "program": run.map(|run| run.report.lock().unwrap().to_json(&run.session)),
        }))
    }

    /// Feed one named event to the running program. A stop input or the
    /// stop button is ache's synchronous stop, here and now — it never
    /// waits for a tick and no program can intercept it.
    fn program_event(
        &self,
        kind: &str,
        name: &str,
        value: Option<f64>,
    ) -> Result<Value, AcheError> {
        let run = self.program.lock().unwrap().clone();
        let Some(run) = run.filter(|_| self.program_running()) else {
            return Err(AcheError::new(
                ErrorCode::RequestInvalid,
                "no program is running",
            ));
        };
        let stop = (kind == "external" && value.is_none() && run.session.is_stop_input(name))
            || (kind == "press" && value.is_none() && run.session.is_stop_control(name));
        if stop {
            let stop_sent = self.zero_output("stop input: output zeroed")?;
            return Ok(json!({"stopped": true, "stop_sent": stop_sent, "armed": false}));
        }
        let event = run.session.event(kind, name, value)?;
        let mut events = run.events.lock().unwrap();
        if events.len() >= PROGRAM_EVENTS_QUEUED_MAX {
            return Err(AcheError::new(
                ErrorCode::RequestInvalid,
                "too many events are waiting for the next tick",
            ));
        }
        events.push(event);
        Ok(json!({"queued": true, "delivered_at": "the next 250 ms program tick"}))
    }

    /// The shared tail of every output path: on success the output is
    /// active; on failure the session drops (state zeroes, the master
    /// latches off, a best-effort zero follows).
    fn finish_output(
        &self,
        sent: Result<(), AcheError>,
        result: Value,
    ) -> Result<Value, AcheError> {
        match sent {
            Ok(()) => {
                self.lock_state().mark_output_started();
                Ok(result)
            }
            Err(error) => {
                self.lock_state().on_session_drop();
                self.send_stop_best_effort();
                Err(error)
            }
        }
    }

    /// Fire the watchdog if its window elapsed with output active:
    /// zero the state, latch off, then send the wire zero. Returns
    /// true exactly when it tripped.
    pub fn trip_watchdog(&self) -> bool {
        let _output = self.output_lock.lock().unwrap();
        let tripped = self
            .lock_state()
            .trip_watchdog_if_expired(self.config.watchdog_secs);
        if tripped {
            eprintln!("ache: watchdog expired with output active; output zeroed, re-arm required");
            self.send_stop_best_effort();
        }
        tripped
    }

    pub fn output_active(&self) -> bool {
        self.lock_state().output_active()
    }

    /// Every stop path forgets held rumble: after a stop, a source
    /// must send again (and the master be re-armed) before anything
    /// moves.
    fn reset_rumble(&self) {
        reset_rumble_state(&self.rumble, &self.rumble_targets);
    }

    /// Accept one `ache.rumble/v1` event line at receive time
    /// `now_ms`, or refuse it by name. Ingesting never sends: output
    /// happens only at the tick.
    pub fn rumble_ingest(&self, line: &str, now_ms: u64) -> Result<(), AcheError> {
        let event = RumbleEvent::parse(line).map_err(|refusal| refusal.to_error())?;
        self.rumble
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .ingest(&event, now_ms)
            .map_err(|refusal| refusal.to_error())
    }

    /// The rumble session tick: the router decides what to emit, and
    /// every emission passes the same `decide_plan` gate as any tool
    /// output — armed, a target, the ceiling, the device's own range —
    /// before its provider sees it. A deny sends nothing. Returns one
    /// report entry per emission.
    pub fn rumble_tick(&self, now_ms: u64) -> Result<Vec<Value>, AcheError> {
        let (epoch, outputs) = {
            let mut router = self
                .rumble
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            let outputs = router.tick(now_ms).map_err(|refusal| refusal.to_error())?;
            (router.epoch(), outputs)
        };
        let mut report = Vec::with_capacity(outputs.len());
        for output in outputs {
            let (entry, dropped) = self.rumble_emit(&output, epoch);
            report.push(entry);
            if dropped {
                // A failed send is a session drop: stop this tick.
                break;
            }
        }
        Ok(report)
    }

    fn rumble_target(&self, id: &str) -> Result<Device, AcheError> {
        if let Some(device) = self
            .rumble_targets
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .get(id)
        {
            return Ok(device.clone());
        }
        let device = self.resolve_device(id)?;
        self.rumble_targets
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .insert(id.to_string(), device.clone());
        Ok(device)
    }

    /// Gate and send one rumble emission. Returns the report entry and
    /// whether the send failed (a session drop).
    fn rumble_emit(&self, output: &rumble::RumbleOutput, epoch: u64) -> (Value, bool) {
        let denied = |error: AcheError| {
            json!({
                "device": output.device,
                "function": output.function,
                "requested": output.strength,
                "gate": { "decision": "deny" },
                "error": error.to_json()["error"],
            })
        };
        let target = match self.rumble_target(&output.device) {
            Ok(target) => target,
            Err(error) => return (denied(error), false),
        };
        let _output = self.output_lock.lock().unwrap();
        if self
            .rumble
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .epoch()
            != epoch
        {
            let error = AcheError::new(
                ErrorCode::RequestInvalid,
                "stale_proposal: this rumble proposal was extracted before a stop and is no longer current",
            );
            return (denied(error), false);
        }
        if self.score_running() {
            let error = AcheError::new(
                ErrorCode::RequestInvalid,
                "stop the running score before rumble output",
            );
            return (denied(error), false);
        }
        let intent = retarget(
            OutputIntent::Function(FunctionIntent {
                feature: output.function.clone(),
                strength: output.strength,
                time_ms: rumble::OUTPUT_TIME_MS,
                toy: None,
            }),
            &target,
        );
        let plan = match decide_plan(&self.snapshot(), &intent, &target.caps()) {
            Ok(plan) => plan,
            Err(error) => return (denied(error), false),
        };
        let sent = match target.provider {
            ProviderId::Lovense => self.lovense.send_gate_body(&lovense_wire(&plan).0),
            ProviderId::Buttplug => self.buttplug.execute(&plan),
            ProviderId::ServerApi => self.server_api.execute(&plan),
            ProviderId::Tcode => self.tcode.execute(&plan),
            ProviderId::Xtoys => self.xtoys.execute(&plan),
            ProviderId::Ble => self.ble.execute(&plan),
            ProviderId::Intiface => self.intiface.execute(&plan),
            ProviderId::Joy => self.joy.execute(&plan),
        };
        let allowed = json!({
            "device": output.device,
            "function": output.function,
            "requested": output.strength,
            "gate": { "decision": "allow", "clamped": plan.clamped() },
            "effective": plan_effective(&plan),
        });
        match self.finish_output(sent, allowed) {
            Ok(entry) => (entry, false),
            Err(error) => {
                let mut entry = denied(error);
                entry["gate"] = json!({ "decision": "allow", "sent": false });
                (entry, true)
            }
        }
    }

    /// Every stop path forgets held game state, exactly as it does
    /// for rumble: after a stop, a game must send again (and the
    /// master be re-armed) before anything moves.
    fn reset_game(&self) {
        reset_game_state(&self.game, &self.game_targets);
    }

    /// Accept one `ache.game/v1` event line at receive time `now_ms`,
    /// or refuse it by name. Ingesting never sends: output happens
    /// only at the tick.
    pub fn game_ingest(&self, line: &str, now_ms: u64) -> Result<(), AcheError> {
        let event = GameEvent::parse(line).map_err(|refusal| refusal.to_error())?;
        self.game
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .ingest(&event, now_ms)
            .map_err(|refusal| refusal.to_error())
    }

    /// The game session tick: the router decides what to emit, and
    /// every emission passes the same `decide_plan` gate as any tool
    /// output before its provider sees it. A deny sends nothing.
    pub fn game_tick(&self, now_ms: u64) -> Result<Vec<Value>, AcheError> {
        let (epoch, outputs) = {
            let mut router = self
                .game
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            let outputs = router.tick(now_ms).map_err(|refusal| refusal.to_error())?;
            (router.epoch(), outputs)
        };
        let mut report = Vec::with_capacity(outputs.len());
        for output in outputs {
            let (entry, dropped) = self.game_emit(&output, epoch);
            report.push(entry);
            if dropped {
                break;
            }
        }
        Ok(report)
    }

    fn game_target(&self, id: &str) -> Result<Device, AcheError> {
        if let Some(device) = self
            .game_targets
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .get(id)
        {
            return Ok(device.clone());
        }
        let device = self.resolve_device(id)?;
        self.game_targets
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .insert(id.to_string(), device.clone());
        Ok(device)
    }

    /// Gate and send one game emission. Returns the report entry and
    /// whether the send failed (a session drop). A twin of
    /// `rumble_emit`: the gate path is identical by construction.
    fn game_emit(&self, output: &game::GameOutput, epoch: u64) -> (Value, bool) {
        let denied = |error: AcheError| {
            json!({
                "device": output.device,
                "function": output.function,
                "requested": output.strength,
                "gate": { "decision": "deny" },
                "error": error.to_json()["error"],
            })
        };
        let target = match self.game_target(&output.device) {
            Ok(target) => target,
            Err(error) => return (denied(error), false),
        };
        let _output = self.output_lock.lock().unwrap();
        if self
            .game
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .epoch()
            != epoch
        {
            let error = AcheError::new(
                ErrorCode::RequestInvalid,
                "stale_proposal: this game proposal was extracted before a stop and is no longer current",
            );
            return (denied(error), false);
        }
        if self.score_running() {
            let error = AcheError::new(
                ErrorCode::RequestInvalid,
                "stop the running score before game output",
            );
            return (denied(error), false);
        }
        let intent = retarget(
            OutputIntent::Function(FunctionIntent {
                feature: output.function.clone(),
                strength: output.strength,
                time_ms: output.duration_ms,
                toy: None,
            }),
            &target,
        );
        let plan = match decide_plan(&self.snapshot(), &intent, &target.caps()) {
            Ok(plan) => plan,
            Err(error) => return (denied(error), false),
        };
        let sent = match target.provider {
            ProviderId::Lovense => self.lovense.send_gate_body(&lovense_wire(&plan).0),
            ProviderId::Buttplug => self.buttplug.execute(&plan),
            ProviderId::ServerApi => self.server_api.execute(&plan),
            ProviderId::Tcode => self.tcode.execute(&plan),
            ProviderId::Xtoys => self.xtoys.execute(&plan),
            ProviderId::Ble => self.ble.execute(&plan),
            ProviderId::Intiface => self.intiface.execute(&plan),
            ProviderId::Joy => self.joy.execute(&plan),
        };
        let allowed = json!({
            "device": output.device,
            "function": output.function,
            "requested": output.strength,
            "gate": { "decision": "allow", "clamped": plan.clamped() },
            "effective": plan_effective(&plan),
        });
        match self.finish_output(sent, allowed) {
            Ok(entry) => (entry, false),
            Err(error) => {
                let mut entry = denied(error);
                entry["gate"] = json!({ "decision": "allow", "sent": false });
                (entry, true)
            }
        }
    }

    /// The explicit shutdown path: input ended while output is active.
    /// Zero it and say so on stderr — no skipped cleanup.
    pub fn zero_on_shutdown(&self) -> bool {
        let _output = self.output_lock.lock().unwrap();
        if !self.output_active() {
            return false;
        }
        self.lock_state().zero_and_disarm("shutdown: output zeroed");
        self.send_stop_best_effort();
        true
    }
}

/// Forget the held rumble state and drop its resolved-target cache:
/// the router half of every stop path, shared by the `Server` method
/// and the score/program workers, which cannot borrow `&self`.
/// Poison-tolerant, matching every other lock on these routers.
fn reset_rumble_state(
    rumble: &Mutex<rumble::Router>,
    targets: &Mutex<std::collections::BTreeMap<String, Device>>,
) {
    rumble
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .reset();
    targets
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .clear();
}

/// The game twin of [`reset_rumble_state`].
fn reset_game_state(
    game: &Mutex<game::Router>,
    targets: &Mutex<std::collections::BTreeMap<String, Device>>,
) {
    game.lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .reset();
    targets
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .clear();
}

/// Every worker teardown drains both input routers: held game or
/// rumble state must never survive a teardown into the next arm.
fn drain_input_routers(
    rumble: &Mutex<rumble::Router>,
    rumble_targets: &Mutex<std::collections::BTreeMap<String, Device>>,
    game: &Mutex<game::Router>,
    game_targets: &Mutex<std::collections::BTreeMap<String, Device>>,
) {
    reset_rumble_state(rumble, rumble_targets);
    reset_game_state(game, game_targets);
}

/// The live executor of one program. It walks the pure `SessionRun` on
/// the wall clock (deadline-based, so it does not drift), and for every
/// proposal takes the output lock, re-reads the safety state, passes
/// the proposal through the gate, and only then hands the plan to its
/// provider. A stop takes the same lock, so once a stop returns no
/// program command can follow it.
struct ProgramWorker {
    run: Arc<ProgramRun>,
    output_lock: Arc<Mutex<()>>,
    state: Arc<Mutex<SafetyState>>,
    ceiling: u8,
    lovense: Arc<LovenseProvider>,
    buttplug: Arc<dyn DeviceProvider>,
    server_api: Arc<dyn DeviceProvider>,
    tcode: Arc<TcodeProvider>,
    xtoys: Arc<dyn DeviceProvider>,
    ble: Arc<dyn DeviceProvider>,
    intiface: Arc<dyn DeviceProvider>,
    joy: Arc<dyn DeviceProvider>,
    rumble: Arc<Mutex<rumble::Router>>,
    rumble_targets: Arc<Mutex<std::collections::BTreeMap<String, Device>>>,
    game: Arc<Mutex<game::Router>>,
    game_targets: Arc<Mutex<std::collections::BTreeMap<String, Device>>>,
}

enum Halt {
    Stopped,
    Finished(String),
    Denied(AcheError, Value),
    Dropped(AcheError),
}

/// The A3 refusal artefact for one gate-denied proposal: when
/// (t_ms), which step of the lane (counting the lane's prior
/// emissions), which lane and device, the percent and the gate
/// strength it implied, and the refusal code. Names the step the
/// play-time law stopped at — never a clamp, never a skip.
fn refusal_artefact(
    session: &CompiledSession,
    proposed: &Proposed,
    t_ms: u64,
    lane_steps: &HashMap<String, u64>,
    error: &AcheError,
) -> Value {
    match proposed {
        Proposed::Feature {
            device,
            feature,
            percent,
            max,
        } => {
            let device_id = &session.devices[*device].id;
            let lane = session
                .lanes
                .iter()
                .find(|l| {
                    l.device == *device
                        && matches!(l.emit, Emit::Feature { feature: f, .. } if f == *feature)
                })
                .map(|l| l.binding.clone());
            let step = lane_steps
                .get(&format!("{device_id}:{feature}"))
                .copied()
                .unwrap_or(0);
            json!({
                "t_ms": t_ms,
                "step": step,
                "lane": lane,
                "device": device_id,
                "feature": feature,
                "percent": percent,
                "value": (u32::from(*percent) * u32::from(*max) + 50) / 100,
                "code": error.code.as_str(),
            })
        }
        Proposed::Axes { device, values } => {
            json!({
                "t_ms": t_ms,
                "device": session.devices[*device].id,
                "axes": values
                    .iter()
                    .map(|(axis, percent)| json!({"axis": axis, "percent": percent}))
                    .collect::<Vec<_>>(),
                "code": error.code.as_str(),
            })
        }
    }
}

impl ProgramWorker {
    fn cancelled(&self) -> bool {
        *self.run.cancelled.lock().unwrap()
    }

    /// Drain both input routers, as every stop path does: a program
    /// ending must not leave held game/rumble state for the next arm.
    fn reset_input_routers(&self) {
        drain_input_routers(
            &self.rumble,
            &self.rumble_targets,
            &self.game,
            &self.game_targets,
        );
    }

    fn zero_all(&self) -> bool {
        let failed = [
            self.lovense.zero().is_err(),
            self.buttplug.zero().is_err(),
            self.server_api.zero().is_err(),
            self.tcode.zero().is_err(),
            self.xtoys.zero().is_err(),
            self.ble.zero().is_err(),
            self.intiface.zero().is_err(),
            self.joy.zero().is_err(),
        ];
        failed.iter().any(|f| *f)
    }

    fn execute(&self, gated: &Gated) -> Result<(), AcheError> {
        match gated {
            Gated::Output { provider, plan, .. } => match provider {
                ProviderId::Lovense => self.lovense.send_gate_body(&lovense_wire(plan).0),
                ProviderId::Buttplug => self.buttplug.execute(plan),
                ProviderId::ServerApi => self.server_api.execute(plan),
                ProviderId::Tcode => self.tcode.execute(plan),
                ProviderId::Xtoys => self.xtoys.execute(plan),
                ProviderId::Ble => self.ble.execute(plan),
                ProviderId::Intiface => self.intiface.execute(plan),
                ProviderId::Joy => self.joy.execute(plan),
            },
            Gated::Axes { frame, .. } => self.tcode.execute_axes(frame),
        }
    }

    fn run(self) {
        let session = Arc::clone(&self.run.session);
        let mut run = SessionRun::new(&session);
        // A3: per-lane emission counts, so a refusal artefact can
        // name the refused step (the lane's next step index).
        let mut lane_steps: HashMap<String, u64> = HashMap::new();
        let start = Instant::now();
        let halt = loop {
            // Wait for this quantum's deadline, waking at once on a stop.
            let due = start + Duration::from_millis(run.time_ms());
            {
                let mut cancelled = self.run.cancelled.lock().unwrap();
                while !*cancelled {
                    let now = Instant::now();
                    if now >= due {
                        break;
                    }
                    cancelled = self.run.wake.wait_timeout(cancelled, due - now).unwrap().0;
                }
            }
            let _output = self.output_lock.lock().unwrap();
            if self.cancelled() {
                break Halt::Stopped;
            }
            let t = run.time_ms();
            let events = if t.is_multiple_of(TICK_MS) {
                std::mem::take(&mut *self.run.events.lock().unwrap())
            } else {
                Vec::new()
            };
            let Some(proposals) = run.step(&events) else {
                break Halt::Finished(run.stop_reason.clone().unwrap_or_else(|| "complete".into()));
            };
            let snapshot = self.state.lock().unwrap().snapshot(true, self.ceiling);
            let mut halt = None;
            for proposed in &proposals {
                let view = AxisView {
                    supported: self.tcode.kind().axes(),
                    limits: self.tcode.limits(),
                    last: self.tcode.last(),
                };
                let gated = match gate_proposed(&session, proposed, &snapshot, Some(&view)) {
                    Ok(gated) => gated,
                    Err(error) => {
                        let artefact = refusal_artefact(&session, proposed, t, &lane_steps, &error);
                        halt = Some(Halt::Denied(error, artefact));
                        break;
                    }
                };
                if let Err(error) = self.execute(&gated) {
                    halt = Some(Halt::Dropped(error));
                    break;
                }
                let clamps = match &gated {
                    Gated::Output { plan, .. } => u32::from(plan.clamped()),
                    Gated::Axes { frame, .. } => frame.clamps,
                };
                self.run
                    .report
                    .lock()
                    .unwrap()
                    .record(&artefact_line(&session, t, &gated), clamps);
                if let Gated::Output {
                    device,
                    plan: AllowedOutput::Function { feature, .. },
                    ..
                } = &gated
                {
                    *lane_steps
                        .entry(format!("{}:{feature}", session.devices[*device].id))
                        .or_insert(0) += 1;
                }
            }
            self.run.report.lock().unwrap().t_ms = t;
            if let Some(halt) = halt {
                break halt;
            }
        };
        // Whoever stopped us already zeroed every provider under the
        // output lock; every other ending zeroes here, under it.
        let reason = match halt {
            Halt::Stopped => "stopped".to_string(),
            Halt::Finished(reason) => {
                let _output = self.output_lock.lock().unwrap();
                if !self.cancelled() {
                    let zero_failed = self.zero_all();
                    self.reset_input_routers();
                    if zero_failed {
                        self.state.lock().unwrap().on_session_drop();
                    } else {
                        self.state
                            .lock()
                            .unwrap()
                            .zero_and_disarm("program completed; re-arm required");
                    }
                }
                reason
            }
            Halt::Denied(error, artefact) => {
                let _output = self.output_lock.lock().unwrap();
                self.zero_all();
                self.reset_input_routers();
                self.state
                    .lock()
                    .unwrap()
                    .zero_and_disarm("program halted by the gate; re-arm required");
                self.run.report.lock().unwrap().refusal = Some(artefact);
                format!("gate_denied: {}: {}", error.code.as_str(), error.message)
            }
            Halt::Dropped(error) => {
                let _output = self.output_lock.lock().unwrap();
                self.state.lock().unwrap().on_session_drop();
                self.zero_all();
                self.reset_input_routers();
                format!("session_drop: {}", error.message)
            }
        };
        *self.run.cancelled.lock().unwrap() = true;
        self.run.report.lock().unwrap().finish(reason, run.log());
    }
}

/// Aim an intent at a resolved unified device: the gate's target
/// selector becomes the device's own id space — the raw toy id for a
/// Lovense device (what its wire expects), the unified id for a
/// Buttplug device (what its provider resolves). A caller-supplied
/// `toy` is replaced: when `device` is given, it is the target.
fn retarget(intent: OutputIntent, device: &Device) -> OutputIntent {
    let selector = match device.provider {
        ProviderId::Lovense => device
            .id
            .strip_prefix("lovense:")
            .unwrap_or(&device.id)
            .to_string(),
        ProviderId::ServerApi => device
            .id
            .strip_prefix("serverapi:")
            .unwrap_or(&device.id)
            .to_string(),
        ProviderId::Buttplug
        | ProviderId::Tcode
        | ProviderId::Xtoys
        | ProviderId::Ble
        | ProviderId::Intiface
        | ProviderId::Joy => device.id.clone(),
    };
    match intent {
        OutputIntent::Function(mut intent) => {
            intent.toy = Some(selector);
            OutputIntent::Function(intent)
        }
        OutputIntent::Pattern(mut intent) => {
            intent.toy = Some(selector);
            OutputIntent::Pattern(intent)
        }
        OutputIntent::Preset(mut intent) => {
            intent.toy = Some(selector);
            OutputIntent::Preset(intent)
        }
        OutputIntent::Stop => OutputIntent::Stop,
    }
}

/// The effective-values report for a plan executed by a non-Lovense
/// provider (the Lovense path reports through `lovense_wire`, whose
/// report the original tools have always carried).
fn plan_effective(plan: &AllowedOutput) -> Value {
    match plan {
        AllowedOutput::Function {
            feature,
            strength,
            time_ms,
            toy,
            ..
        } => json!({
            "feature": feature,
            "strength": strength,
            "time_ms": time_ms,
            "device": toy,
        }),
        AllowedOutput::Pattern {
            features,
            interval_ms,
            strengths,
            time_ms,
            toy,
            ..
        } => json!({
            "features": features,
            "interval_ms": interval_ms,
            "strengths": strengths,
            "time_ms": time_ms,
            "device": toy,
        }),
        AllowedOutput::Preset { name, time_ms, toy } => json!({
            "name": name,
            "time_ms": time_ms,
            "device": toy,
        }),
        AllowedOutput::Stop => json!({
            "action": "Stop",
            "strength": 0,
            "time_ms": 0,
            "device": "",
        }),
    }
}

pub(crate) fn tool_list() -> Value {
    let no_arguments = json!({ "type": "object", "properties": {}, "additionalProperties": false });
    let toy_argument = json!({
        "type": "string",
        "description": "Toy id from lovense_toys; omit to target every toy."
    });
    let device_argument = json!({
        "type": "string",
        "description": "Unified device id from ache_devices (e.g. \"buttplug:0\" or \
            \"lovense:<toy id>\"). When given, it selects the target device and its \
            provider, the gate plans against that device's reported capabilities, \
            and `toy` is ignored."
    });
    let time_argument = json!({
        "type": "integer",
        "minimum": 1,
        "maximum": 3600,
        "description": "Duration in seconds. Bounded: indefinite output does not exist here."
    });
    let score_tool = json!({
        "name": "ache_score_start",
        "description": "Atomically plan every part, then start concurrent per-device streams. Any refused part refuses the whole score. Stop with lovense_stop; heartbeat required. Stop active output before starting.",
        "inputSchema": {
            "type": "object", "additionalProperties": false, "required": ["parts"],
            "properties": {"parts": {"type": "array", "minItems": 1, "maxItems": 32,
                "items": {"type": "object", "additionalProperties": false,
                    "required": ["device", "segments"], "properties": {
                        "device": {"type": "string"},
                        "segments": {"type": "array", "minItems": 1, "maxItems": 128,
                            "items": {"type": "object", "additionalProperties": false,
                                "required": ["action", "level", "duration"], "properties": {
                                    "action": {"type": "string"},
                                    "level": {"type": "integer", "minimum": 0},
                                    "duration": {"type": "integer", "minimum": 1, "maximum": 3600}
                                }}}
                    }}}}
        },
        "annotations": {"title": "Start score", "readOnlyHint": false,
            "destructiveHint": false, "idempotentHint": false, "openWorldHint": true}
    });
    let program_load = json!({
        "name": "ache_program_load",
        "description": "Load one frozen spec into the program library: validated whole, \
            hashed, never executed. kind: pattern (ache.pattern/v1: Square/Linear/Sine \
            blocks or a bounded scripted expression), funscript (a .funscript document, \
            with `id` and `function`), pack (ache.pack/v1: the KoiSync six-axis funscript \
            pack), depth (ache.depth/v1: a depth curve and calibration, compiled to an L0 \
            pattern), automation (ache.automation/v1: closed triggers/actions, bounded \
            jobs and queues, typed clamped variables, a mandatory stop button), or \
            session (ache.session/v1: device/function/source bindings, checked against \
            the devices present now). Any rule violation refuses the whole spec. Causes \
            no output; safe while disarmed.",
        "inputSchema": {"type": "object", "additionalProperties": false, "required": ["kind", "spec"],
            "properties": {
                "kind": {"type": "string", "enum": ["pattern", "funscript", "pack", "depth", "automation", "session"]},
                "spec": {"type": "object", "description": "The spec document."},
                "id": {"type": "string", "description": "funscript only: the pattern id to create."},
                "function": {"type": "string",
                    "enum": Function::ALL.iter().map(|f| f.as_str()).collect::<Vec<_>>(),
                    "description": "funscript only: the function the pattern drives."}
            }},
        "annotations": {"title": "Load program spec", "readOnlyHint": false,
            "destructiveHint": false, "idempotentHint": true, "openWorldHint": false}
    });
    let program_run = json!({
        "name": "ache_program_run",
        "description": "Run one program: a loaded `session`, or a loaded `pattern` on one \
            `device` (+ `function` for a Generic pattern), or a loaded `pack` on one TCode \
            `device`. Requires the armed state. Every command the program proposes passes \
            the decide() gate at emission time (ceiling refusal, per-axis windows and slew); \
            feature lanes evaluate every 250 ms, TCode axes stream at 50 Hz. Heartbeat \
            required: tool-call silence past the watchdog window zeroes everything. One \
            program at a time; stop active output first. Stop with ache_program_stop or \
            lovense_stop.",
        "inputSchema": {"type": "object", "additionalProperties": false, "properties": {
            "session": {"type": "string"}, "pattern": {"type": "string"}, "pack": {"type": "string"},
            "device": {"type": "string", "description": "Unified device id, e.g. \"buttplug:0\" or \"tcode:0\"."},
            "function": {"type": "string", "enum": Function::ALL.iter().map(|f| f.as_str()).collect::<Vec<_>>()}
        }},
        "annotations": {"title": "Run program", "readOnlyHint": false,
            "destructiveHint": false, "idempotentHint": false, "openWorldHint": true}
    });
    let program_stop = json!({
        "name": "ache_program_stop",
        "description": "Stop the running program with ache's synchronous stop: every output \
            on every provider zeroed (TCode devices get DSTOP), the master latched off, then \
            the run artefact (commands, clamps, stop reason, stream hash). Always available.",
        "inputSchema": no_arguments.clone(),
        "annotations": {"title": "Stop program", "readOnlyHint": false,
            "destructiveHint": false, "idempotentHint": true, "openWorldHint": true}
    });
    let program_event = json!({
        "name": "ache_program_event",
        "description": "Send one named event to the running program: a control (kind \
            press/release/toggle, or slider with `value`, clamped to the variable's range) \
            or an external input (kind external) the session pre-registered, or a device \
            presence report (toy_connected / toy_disconnected, by kind name) — a name and \
            no value; intensities never arrive from outside. A session stop input or the \
            automation's stop button is ache's synchronous stop, applied at once. Other \
            events are delivered at the next 250 ms tick.",
        "inputSchema": {"type": "object", "additionalProperties": false, "required": ["kind", "name"],
            "properties": {
                "kind": {"type": "string", "enum": ["press", "release", "toggle", "slider", "external", "toy_connected", "toy_disconnected"]},
                "name": {"type": "string"},
                "value": {"type": "number", "description": "slider only."}
            }},
        "annotations": {"title": "Program event", "readOnlyHint": false,
            "destructiveHint": false, "idempotentHint": false, "openWorldHint": true}
    });
    let program_from_hits = json!({
        "name": "ache_program_from_hits",
        "description": "Compile a production's declared hit spans into one frozen \
            ache.pattern/v1 spec and return it: each hit (impact_frame, freeze_frames, \
            settle_frames at the production `fps`, 1..=240) becomes a one-frame pulse \
            at full intensity on its frame's millisecond position (frame × 1000 / fps, \
            rounded half up), a hold through the freeze, and a falling ramp through \
            the settle, with rest between hits. Hits must be monotonic and \
            non-overlapping. Spec-only: nothing is loaded, started, or executed — \
            pass the returned spec to ache_program_load to load it. Causes no \
            output; safe while disarmed.",
        "inputSchema": {"type": "object", "additionalProperties": false, "required": ["id", "fps", "hits"],
            "properties": {
                "id": {"type": "string", "description": "The pattern id to create."},
                "function": {"type": "string",
                    "enum": Function::ALL.iter().map(|f| f.as_str()).collect::<Vec<_>>(),
                    "description": "The function the pattern drives. Default Vibrate."},
                "fps": {"type": "integer", "minimum": 1, "maximum": 240,
                    "description": "The production's frame rate."},
                "hits": {"type": "array", "minItems": 1,
                    "items": {"type": "object", "additionalProperties": false,
                        "required": ["impact_frame", "freeze_frames", "settle_frames"], "properties": {
                            "impact_frame": {"type": "integer", "minimum": 0},
                            "freeze_frames": {"type": "integer", "minimum": 0},
                            "settle_frames": {"type": "integer", "minimum": 0}
                        }},
                    "description": "Declared hit spans, in frame order."}
            }},
        "annotations": {"title": "Compile program from hits", "readOnlyHint": true,
            "destructiveHint": false, "idempotentHint": true, "openWorldHint": false}
    });
    let mut list = json!([
        {
            "name": "lovense_status",
            "description": "Report the server state (unconfigured, mock, or ready), transport, \
                target, arm state, output activity, session health, intensity ceiling, \
                watchdog window, and version. Makes no network call; `ready` means a target \
                is configured, not that it answered.",
            "inputSchema": no_arguments.clone(),
            "annotations": {
                "title": "Lovense status",
                "readOnlyHint": true,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": false,
            },
        },
        {
            "name": "lovense_toys",
            "description": "Discover connected toys. Mock transport: the fixture toys. Real \
                transport: one GetToys request to the configured app; an unreachable app is \
                an error, never an empty list. Real with no host: target_unconfigured, and \
                no request is made. Discovery is safe while disarmed and arms nothing.",
            "inputSchema": no_arguments.clone(),
            "annotations": {
                "title": "Lovense toys",
                "readOnlyHint": true,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": true,
            },
        },
        {
            "name": "lovense_arm",
            "description": "Arm the master toggle — the explicit act that makes output \
                possible. Refuses without a configured target. Arming starts no output by \
                itself, and nothing else arms: not connecting, not discovering, not a \
                previous session.",
            "inputSchema": no_arguments.clone(),
            "annotations": {
                "title": "Lovense arm",
                "readOnlyHint": false,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": false,
            },
        },
        {
            "name": "lovense_disarm",
            "description": "Master off. If output is active it is zeroed on the wire \
                synchronously before this call answers. Afterwards every output is denied \
                until lovense_arm is called again.",
            "inputSchema": no_arguments.clone(),
            "annotations": {
                "title": "Lovense disarm",
                "readOnlyHint": false,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": true,
            },
        },
        {
            "name": "lovense_function",
            "description": "Run one function at one strength for a bounded duration. \
                Requires the armed state. A strength above the configured ceiling is \
                refused outright — nothing is sent; within the ceiling the strength is \
                clamped in code to the feature's own range, and the result reports the \
                effective values actually sent.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "feature": {
                        "type": "string",
                        "enum": Feature::action_names(),
                        "description": "The function to run."
                    },
                    "strength": {
                        "type": "integer",
                        "minimum": 0,
                        "description": "Requested strength; refused if above the ceiling, \
                            otherwise clamped to the feature range before the wire."
                    },
                    "time_sec": time_argument.clone(),
                    "toy": toy_argument.clone(),
                    "device": device_argument.clone(),
                },
                "required": ["feature", "strength", "time_sec"],
                "additionalProperties": false,
            },
            "annotations": {
                "title": "Lovense function",
                "readOnlyHint": false,
                "destructiveHint": false,
                "idempotentHint": false,
                "openWorldHint": true,
            },
        },
        {
            "name": "lovense_pattern",
            "description": "Run a pattern: a strength sequence stepped at a fixed interval. \
                Requires the armed state. The rule is built by the server from validated \
                parts — feature letters from v r p t f s d o, an interval strictly above \
                100 ms, at most 50 strengths; any strength above the ceiling refuses \
                the whole pattern in code.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "features": {
                        "type": "string",
                        "description": "Feature letters (v r p t f s d o). Omit or empty \
                            for all functions."
                    },
                    "interval_ms": {
                        "type": "integer",
                        "minimum": 101,
                        "maximum": 3600000,
                        "description": "Step interval in milliseconds, strictly above 100."
                    },
                    "strengths": {
                        "type": "array",
                        "items": { "type": "integer", "minimum": 0 },
                        "minItems": 1,
                        "maxItems": 50,
                        "description": "One strength per step; any step above the ceiling refuses the pattern."
                    },
                    "time_sec": time_argument.clone(),
                    "toy": toy_argument.clone(),
                    "device": device_argument.clone(),
                },
                "required": ["interval_ms", "strengths", "time_sec"],
                "additionalProperties": false,
            },
            "annotations": {
                "title": "Lovense pattern",
                "readOnlyHint": false,
                "destructiveHint": false,
                "idempotentHint": false,
                "openWorldHint": true,
            },
        },
        {
            "name": "lovense_preset",
            "description": "Run a built-in Remote app preset (pulse, wave, fireworks, \
                earthquake) for a bounded duration. Requires the armed state. Names outside \
                the built-in list are refused; the server does not guess at presets.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "name": {
                        "type": "string",
                        "enum": crate::decide::PRESET_NAMES,
                        "description": "The built-in preset to run."
                    },
                    "time_sec": time_argument,
                    "toy": toy_argument,
                    "device": device_argument,
                },
                "required": ["name", "time_sec"],
                "additionalProperties": false,
            },
            "annotations": {
                "title": "Lovense preset",
                "readOnlyHint": false,
                "destructiveHint": false,
                "idempotentHint": false,
                "openWorldHint": true,
            },
        },
        {
            "name": "lovense_stop",
            "description": "Panic zero: stop every function on every device on every \
                provider, synchronously, and latch the master off so recovery is a \
                fresh explicit arm. Always available — disarmed, unconfigured, \
                mid-pattern — and never gated.",
            "inputSchema": no_arguments.clone(),
            "annotations": {
                "title": "Lovense stop",
                "readOnlyHint": false,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": true,
            },
        },
        {
            "name": "ache_devices",
            "description": "Discover every device across every provider (Lovense \
                Standard API, embedded Buttplug, and the opt-in Server API), in one unified model: id, \
                provider, name, battery, and capabilities as data — each capability \
                carries its maximum on the unified 0..=20 strength scale, or null \
                when the capability is reported but not mapped. A provider that \
                cannot enumerate reports its typed error in its entry; the call \
                fails only when no provider could enumerate. Discovery is safe \
                while disarmed and arms nothing.",
            "inputSchema": no_arguments.clone(),
            "_meta": {"ui": {"resourceUri": "ui://ache/status-board"}},
            "annotations": {
                "title": "All devices (unified)",
                "readOnlyHint": true,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": true,
            },
        },
        {
            "name": "ache_device",
            "description": "One device by its unified id (from ache_devices), with \
                its full capability list as data. A device no provider can see is a \
                typed device_not_found; a provider that cannot enumerate surfaces \
                its own typed error rather than a claimed absence.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "device": {
                        "type": "string",
                        "description": "Unified device id, e.g. \"buttplug:0\" or \"lovense:<toy id>\"."
                    }
                },
                "required": ["device"],
                "additionalProperties": false,
            },
            "annotations": {
                "title": "One device (unified)",
                "readOnlyHint": true,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": true,
            },
        },
        score_tool,
        {
            "name": "ache_pairing",
            "description": "Server API pairing surface (D-1451). action \"status\": report \
                pairing state — whether the developer token and the paired user id are \
                present in the password store (presence only, never a value). action \
                \"request_qr\": ask Lovense for a QR code for the Owner to scan in the \
                Remote app — an explicit act that pairs nothing by itself and can cause \
                no device output. Pairing completes in the app; the resulting user id \
                is placed in the password store as the final step. A disabled Server \
                API provider refuses with provider_unavailable.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["status", "request_qr"],
                        "description": "The pairing action."
                    }
                },
                "required": ["action"],
                "additionalProperties": false,
            },
            "annotations": {
                "title": "Server API pairing",
                "readOnlyHint": false,
                "destructiveHint": false,
                "idempotentHint": false,
                "openWorldHint": true,
            },
        },
        program_load,
        program_run,
        program_stop,
        program_event,
        program_from_hits,
    ]);
    if let Some(tools) = list.as_array_mut() {
        for tool in tools.iter_mut() {
            if let (Some(name), Some(object)) = (
                tool.get("name").and_then(Value::as_str).map(str::to_string),
                tool.as_object_mut(),
            ) {
                object.insert("outputSchema".to_string(), output_schema(&name));
            }
        }
    }
    list
}

/// The `outputSchema` of one tool, pinned from its handler's actual
/// return value in this file (capability doc §5): every success
/// payload is an object, and the required lists name only fields
/// present on every success path of that handler. Optional fields
/// are the handler's conditional fields (per-provider routing,
/// advisories, class marks). Error results declare nothing — they
/// stay text, by design.
fn output_schema(name: &str) -> Value {
    let schemas: serde_json::Map<String, Value> =
        serde_json::from_str(OUTPUT_SCHEMAS_JSON).expect("output schemas are valid JSON");
    schemas
        .get(name)
        .cloned()
        .unwrap_or_else(|| json!({"type": "object"}))
}

const OUTPUT_SCHEMAS_JSON: &str = r###"{"lovense_status": {"type": "object", "properties": {"program": {"type": ["object", "null"]}, "score_running": {"type": "boolean"}, "state": {"type": "string"}, "transport": {"type": "string"}, "target": {"type": ["object", "null"]}, "armed": {"type": "boolean"}, "output_active": {"type": "boolean"}, "session_health": {"type": "string"}, "watchdog_trips": {"type": "integer"}, "last_event": {"type": ["string", "null"]}, "intensity_ceiling": {"type": "integer"}, "watchdog_secs": {"type": "integer"}, "output_path": {"type": "string"}, "note": {"type": "string"}, "providers": {"type": "object"}, "server": {"type": "object", "properties": {"name": {"type": "string"}, "version": {"type": "string"}}, "required": ["name", "version"]}}, "required": ["armed", "intensity_ceiling", "state", "transport", "output_active", "watchdog_secs", "providers", "server"]}, "lovense_toys": {"type": "object", "properties": {"transport": {"type": "string"}, "source": {"type": "string"}, "count": {"type": "integer"}, "toys": {"type": "array", "items": {"type": "object", "properties": {"id": {"type": "string"}, "name": {"type": "string"}, "type": {"type": ["string", "null"]}, "battery": {"type": ["integer", "null"]}, "functions": {"type": ["array", "null"], "items": {"type": "string"}}}, "required": ["id", "name"]}}}, "required": ["transport", "source", "count", "toys"]}, "lovense_arm": {"type": "object", "properties": {"armed": {"type": "boolean"}, "output_active": {"type": "boolean"}, "intensity_ceiling": {"type": "integer"}, "watchdog_secs": {"type": "integer"}}, "required": ["armed", "output_active", "intensity_ceiling", "watchdog_secs"]}, "lovense_disarm": {"type": "object", "properties": {"armed": {"type": "boolean"}, "output_active": {"type": "boolean"}, "stop_sent": {"type": "boolean"}}, "required": ["armed", "output_active", "stop_sent"]}, "lovense_function": {"type": "object", "properties": {"sent": {"type": "boolean"}, "gate": {"type": "object", "properties": {"decision": {"type": "string"}, "clamped": {"type": "boolean"}}, "required": ["decision"]}, "effective": {"type": "object"}, "provider": {"type": "string"}, "device": {"type": "string"}, "command": {}}, "required": ["sent", "gate", "effective"]}, "lovense_pattern": {"type": "object", "properties": {"sent": {"type": "boolean"}, "gate": {"type": "object", "properties": {"decision": {"type": "string"}, "clamped": {"type": "boolean"}}, "required": ["decision"]}, "effective": {"type": "object"}, "provider": {"type": "string"}, "device": {"type": "string"}, "command": {}}, "required": ["sent", "gate", "effective"]}, "lovense_preset": {"type": "object", "properties": {"sent": {"type": "boolean"}, "gate": {"type": "object", "properties": {"decision": {"type": "string"}, "clamped": {"type": "boolean"}}, "required": ["decision"]}, "effective": {"type": "object"}, "provider": {"type": "string"}, "device": {"type": "string"}, "command": {}}, "required": ["sent", "gate", "effective"]}, "lovense_stop": {"type": "object", "properties": {"armed": {"type": "boolean"}, "output_active": {"type": "boolean"}, "stop_sent": {"type": "boolean"}, "effective": {"type": "object", "properties": {"action": {"type": "string"}, "strength": {"type": "integer"}, "time_ms": {"type": "integer"}, "toy": {"type": "string"}}, "required": ["action", "strength"]}}, "required": ["armed", "output_active", "stop_sent", "effective"]}, "ache_devices": {"type": "object", "properties": {"count": {"type": "integer"}, "devices": {"type": "array", "items": {"type": "object", "properties": {"id": {"type": "string"}, "provider": {"type": "string"}, "name": {"type": "string"}, "kind": {"type": ["string", "null"]}, "battery": {"type": ["integer", "null"]}, "capabilities": {"type": "array", "items": {"type": "object", "properties": {"feature": {"type": "string"}, "max": {"type": ["integer", "null"]}, "native": {"type": "string"}, "steps": {"type": ["integer", "null"]}}, "required": ["feature", "max", "native", "steps"]}}, "capability_source": {"type": "string"}, "action_bindings": {"type": "array"}, "route_reductions": {"type": "array"}, "class_marks": {"type": "array"}, "diagnostics": {}}, "required": ["id", "provider", "name", "capabilities"]}}, "providers": {"type": "object"}}, "required": ["count", "devices", "providers"]}, "ache_device": {"type": "object", "properties": {"id": {"type": "string"}, "provider": {"type": "string"}, "name": {"type": "string"}, "kind": {"type": ["string", "null"]}, "battery": {"type": ["integer", "null"]}, "capabilities": {"type": "array", "items": {"type": "object", "properties": {"feature": {"type": "string"}, "max": {"type": ["integer", "null"]}, "native": {"type": "string"}, "steps": {"type": ["integer", "null"]}}, "required": ["feature", "max", "native", "steps"]}}, "capability_source": {"type": "string"}, "action_bindings": {"type": "array"}, "route_reductions": {"type": "array"}, "class_marks": {"type": "array"}, "diagnostics": {}}, "required": ["id", "provider", "name", "capabilities"]}, "ache_score_start": {"type": "object", "properties": {"gate": {"type": "object", "properties": {"decision": {"type": "string"}}, "required": ["decision"]}, "parts": {"type": "array", "items": {"type": "object", "properties": {"device": {"type": "string"}, "segments": {"type": "array", "items": {"type": "object", "properties": {"effective": {"type": "object"}, "clamped": {"type": "boolean"}}, "required": ["effective", "clamped"]}}}, "required": ["device", "segments"]}}, "started": {"type": "boolean"}}, "required": ["gate", "parts", "started"]}, "ache_pairing": {"type": "object", "properties": {"provider": {"type": "string"}, "enabled": {"type": "boolean"}, "token_present": {"type": "boolean"}, "uid_present": {"type": "boolean"}, "paired": {"type": "boolean"}, "qr_issued": {"type": "boolean"}, "note": {"type": "string"}, "qr": {"type": "object", "properties": {"qr_code": {"type": "string"}, "code": {"type": ["string", "null"]}}, "required": ["qr_code"]}}, "required": ["note"]}, "ache_program_load": {"type": "object", "properties": {"kind": {"type": "string"}, "id": {"type": "string"}, "hash": {"type": "string"}, "function": {"type": "string"}, "total_ms": {"type": "integer"}, "channels": {"type": "array", "items": {"type": "string"}}, "controls": {"type": "array"}, "duration_ms": {"type": "integer"}, "lanes": {"type": "array"}, "advisories": {"type": "array"}}, "required": ["kind", "id", "hash"]}, "ache_program_run": {"type": "object", "properties": {"started": {"type": "boolean"}, "gate": {"type": "object", "properties": {"decision": {"type": "string"}}, "required": ["decision"]}, "session": {"type": "string"}, "session_hash": {"type": "string"}, "duration_ms": {"type": "integer"}, "lanes": {"type": "array", "items": {"type": "object", "properties": {"binding": {"type": "string"}, "device": {"type": "string"}, "function": {"type": "string"}}, "required": ["binding", "device"]}}, "note": {"type": "string"}}, "required": ["started", "session", "session_hash", "duration_ms", "lanes"]}, "ache_program_stop": {"type": "object", "properties": {"armed": {"type": "boolean"}, "output_active": {"type": "boolean"}, "stop_sent": {"type": "boolean"}, "program": {"type": ["object", "null"], "properties": {"session": {"type": "string"}, "session_hash": {"type": "string"}, "duration_ms": {"type": "integer"}, "t_ms": {"type": "integer"}, "commands": {"type": "integer"}, "clamps": {"type": "integer"}, "stop_reason": {"type": ["string", "null"]}, "stream_hash": {"type": ["string", "null"]}, "log": {"type": "array", "items": {"type": "string"}}, "refusal": {"type": "object"}}, "required": ["session", "commands", "clamps"]}}, "required": ["armed", "output_active", "stop_sent", "program"]}, "ache_program_event": {"type": "object", "properties": {"stopped": {"type": "boolean"}, "stop_sent": {"type": "boolean"}, "armed": {"type": "boolean"}, "queued": {"type": "boolean"}, "delivered_at": {"type": "string"}}}, "ache_program_from_hits": {"type": "object", "properties": {"spec": {"type": "object"}, "hash": {"type": "string"}, "total_ms": {"type": "integer"}}, "required": ["spec", "hash", "total_ms"]}}"###;

/// Tools that take no arguments accept absent, null, and `{}`; any
/// field is refused, naming (a bounded list of) the fields.
fn check_no_arguments(arguments: Option<&Value>) -> Result<(), (i64, String)> {
    match arguments {
        None | Some(Value::Null) => Ok(()),
        Some(Value::Object(fields)) if fields.is_empty() => Ok(()),
        Some(Value::Object(fields)) => Err((INVALID_PARAMS, unexpected_fields(fields))),
        Some(_) => Err((INVALID_PARAMS, "arguments must be an object".into())),
    }
}

fn unexpected_fields(fields: &Map<String, Value>) -> String {
    let names: Vec<String> = fields
        .keys()
        .take(ARGUMENT_NAMES_REPORTED_MAX)
        .map(|name| format!("`{}`", clip(name)))
        .collect();
    format!(
        "unexpected argument fields: {}; this tool takes none",
        names.join(", ")
    )
}

/// The argument object of an output tool: absent or null means an
/// empty object (whose missing required fields are then refused by
/// name); anything else non-object is refused.
fn arguments_object(arguments: Option<&Value>) -> Result<Map<String, Value>, (i64, String)> {
    match arguments {
        None | Some(Value::Null) => Ok(Map::new()),
        Some(Value::Object(fields)) => Ok(fields.clone()),
        Some(_) => Err((INVALID_PARAMS, "arguments must be an object".into())),
    }
}

/// Refuse argument fields outside a tool's accepted set.
fn check_fields_allowed(
    fields: &Map<String, Value>,
    allowed: &[&str],
) -> Result<(), (i64, String)> {
    let unexpected: Vec<String> = fields
        .keys()
        .filter(|name| !allowed.contains(&name.as_str()))
        .take(ARGUMENT_NAMES_REPORTED_MAX)
        .map(|name| format!("`{}`", clip(name)))
        .collect();
    if unexpected.is_empty() {
        return Ok(());
    }
    Err((
        INVALID_PARAMS,
        format!(
            "unexpected argument fields: {}; this tool accepts: {}",
            unexpected.join(", "),
            allowed.join(", ")
        ),
    ))
}

fn required_string(fields: &Map<String, Value>, name: &str) -> Result<String, (i64, String)> {
    match fields.get(name) {
        Some(Value::String(text)) => Ok(text.clone()),
        Some(_) => Err((INVALID_PARAMS, format!("`{name}` must be a string"))),
        None => Err((INVALID_PARAMS, format!("`{name}` is required"))),
    }
}

fn optional_string(
    fields: &Map<String, Value>,
    name: &str,
) -> Result<Option<String>, (i64, String)> {
    match fields.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.clone())),
        Some(_) => Err((INVALID_PARAMS, format!("`{name}` must be a string"))),
    }
}

fn required_int(fields: &Map<String, Value>, name: &str) -> Result<i64, (i64, String)> {
    match fields.get(name) {
        Some(value) => value
            .as_i64()
            .ok_or_else(|| (INVALID_PARAMS, format!("`{name}` must be an integer"))),
        None => Err((INVALID_PARAMS, format!("`{name}` is required"))),
    }
}

fn required_int_list(fields: &Map<String, Value>, name: &str) -> Result<Vec<i64>, (i64, String)> {
    match fields.get(name) {
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| {
                item.as_i64()
                    .ok_or_else(|| (INVALID_PARAMS, format!("`{name}` entries must be integers")))
            })
            .collect(),
        Some(_) => Err((INVALID_PARAMS, format!("`{name}` must be an array"))),
        None => Err((INVALID_PARAMS, format!("`{name}` is required"))),
    }
}

fn tool_result(value: &Value, is_error: bool) -> Value {
    let text = serde_json::to_string_pretty(value).unwrap_or_else(|cause| {
        json!({ "error": { "code": "output_write_failed", "message": cause.to_string() } })
            .to_string()
    });
    json!({ "content": [{ "type": "text", "text": text }], "isError": is_error })
}

/// The current time in Unix seconds, for receipt issuance.
fn now_unix_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0)
}

/// Whether `name` is one of the seventeen served tools. The era guard
/// asks before forwarding a `tools/call`; dispatch trusts it.
pub(crate) fn is_known_tool(name: &str) -> bool {
    TOOL_NAMES.contains(&name)
}

pub(crate) fn clip(text: &str) -> &str {
    let mut cut = text.len().min(ARGUMENT_NAME_BYTES_MAX);
    while !text.is_char_boundary(cut) {
        cut -= 1;
    }
    &text[..cut]
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::test_stub::{AppStub, closed_port};
    use crate::transport::{MockTransport, ReadRequest, from_config};

    fn server_for(config: Config) -> Server {
        let transport = from_config(&config);
        Server::new(config, transport)
    }

    fn real(host: &str, port: u16) -> Config {
        Config {
            transport: TransportKind::Real,
            host: host.into(),
            port,
            ..Config::default()
        }
    }

    /// Call a tool through the dispatch entry the rmcp service
    /// uses, wrapped in the response envelope the assertions were
    /// written against. (Envelope-level behavior — framing, era
    /// refusal, unknown tools — is gated in `guard.rs` and the stdio
    /// integration tests, where it now lives.)
    fn call(server: &Server, name: &str, arguments: Value) -> Value {
        match server.dispatch_call(name, Some(arguments)) {
            Ok(result) => json!({"jsonrpc": "2.0", "id": 7, "result": result}),
            Err((code, message)) => {
                json!({"jsonrpc": "2.0", "id": 7, "error": {"code": code, "message": message}})
            }
        }
    }

    /// The tool payload and its isError flag.
    fn payload(response: &Value) -> (Value, bool) {
        let result = &response["result"];
        let text = result["content"][0]["text"].as_str().expect("text content");
        (
            serde_json::from_str(text).unwrap(),
            result["isError"].as_bool().unwrap(),
        )
    }

    fn status_of(server: &Server) -> Value {
        payload(&call(server, "lovense_status", json!({}))).0
    }

    fn arm(server: &Server) {
        let (_, is_error) = payload(&call(server, "lovense_arm", json!({})));
        assert!(!is_error, "arm must succeed here");
    }

    fn function_args(strength: i64) -> Value {
        json!({"feature": "Vibrate", "strength": strength, "time_sec": 10})
    }

    // --- validation ---------------------------------------------------

    #[test]
    fn tools_list_is_exactly_the_served_tools_with_full_schemas() {
        let listed = tool_list();
        let tools = listed.as_array().unwrap();
        let names: Vec<&str> = tools
            .iter()
            .map(|tool| tool["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, TOOL_NAMES);
        for tool in tools {
            assert_eq!(tool["inputSchema"]["type"], "object", "{}", tool["name"]);
            assert!(tool["inputSchema"]["properties"].is_object());
            assert_eq!(tool["inputSchema"]["additionalProperties"], false);
            assert_eq!(tool["annotations"]["destructiveHint"], false);
            let read_only = tool["annotations"]["readOnlyHint"].as_bool().unwrap();
            let expected = matches!(
                tool["name"].as_str().unwrap(),
                "lovense_status"
                    | "lovense_toys"
                    | "ache_devices"
                    | "ache_device"
                    | "ache_program_from_hits"
            );
            assert_eq!(read_only, expected, "{}", tool["name"]);
        }
        // Output tools declare their required arguments in the schema.
        let function = &tools[4];
        assert_eq!(function["name"], "lovense_function");
        assert_eq!(
            function["inputSchema"]["required"],
            json!(["feature", "strength", "time_sec"])
        );
        assert_eq!(
            function["inputSchema"]["properties"]["feature"]["enum"]
                .as_array()
                .unwrap()
                .len(),
            10
        );
    }

    #[test]
    fn program_from_hits_compiles_a_spec_and_loads_nothing() {
        let server = server_for(Config::default());
        let (body, is_error) = payload(&call(
            &server,
            "ache_program_from_hits",
            json!({"id": "hits", "fps": 24, "hits": [
                {"impact_frame": 10, "freeze_frames": 6, "settle_frames": 17}
            ]}),
        ));
        assert!(!is_error, "{body}");
        assert_eq!(body["spec"]["format"], "ache.pattern/v1");
        assert_eq!(body["spec"]["id"], "hits");
        assert_eq!(body["total_ms"], 1417);
        assert_eq!(body["hash"].as_str().unwrap().len(), 64);
        // The pulse block (after the 417 ms rest) is one frame at 24 fps.
        let blocks = &body["spec"]["sections"][0]["blocks"];
        assert_eq!(blocks[0]["duration_ms"], 417);
        assert_eq!(blocks[1]["duration_ms"], 41);
        // Spec-only: nothing was loaded into the program library.
        assert_eq!(status_of(&server)["program"], Value::Null);
        // Non-monotonic hits are refused, and nothing is loaded then either.
        let (_, is_error) = payload(&call(
            &server,
            "ache_program_from_hits",
            json!({"id": "hits", "fps": 24, "hits": [
                {"impact_frame": 48, "freeze_frames": 4, "settle_frames": 8},
                {"impact_frame": 10, "freeze_frames": 6, "settle_frames": 17}
            ]}),
        ));
        assert!(is_error);
        assert_eq!(status_of(&server)["program"], Value::Null);
    }

    #[test]
    fn mock_status_is_labeled_mock_never_connected() {
        let (status, is_error) = payload(&call(
            &server_for(Config::default()),
            "lovense_status",
            json!({}),
        ));
        assert!(!is_error);
        assert_eq!(status["state"], "mock");
        assert_eq!(status["transport"], "mock");
        assert_eq!(status["target"], Value::Null);
        assert_eq!(status["armed"], false);
        assert_eq!(status["output_active"], false);
        assert_eq!(status["session_health"], "ok");
        assert_eq!(status["intensity_ceiling"], 20);
        assert_eq!(status["watchdog_secs"], 5);
        assert_eq!(status["server"]["version"], "1.6.1");
        assert!(!status.to_string().contains("connected"));
    }

    #[test]
    fn real_status_reports_unconfigured_or_ready_with_target() {
        let (status, _) = payload(&call(
            &server_for(real("", 20010)),
            "lovense_status",
            Value::Null,
        ));
        assert_eq!(status["state"], "unconfigured");
        assert_eq!(status["target"], Value::Null);
        let config = Config {
            use_https: true,
            intensity_ceiling: 7,
            watchdog_secs: 9,
            ..real("10.1.2.3", 30010)
        };
        let (status, _) = payload(&call(&server_for(config), "lovense_status", json!({})));
        assert_eq!(status["state"], "ready");
        assert_eq!(
            status["target"],
            json!({"scheme": "https", "host": "10.1.2.3", "port": 30010})
        );
        assert_eq!(
            (
                status["intensity_ceiling"].clone(),
                status["watchdog_secs"].clone()
            ),
            (json!(7), json!(9))
        );
    }

    #[test]
    fn mock_toys_returns_the_fixture() {
        let (toys, is_error) = payload(&call(
            &server_for(Config::default()),
            "lovense_toys",
            json!({}),
        ));
        assert!(!is_error);
        assert_eq!(toys["source"], "mock_fixture");
        assert_eq!(toys["count"], 2);
        assert_eq!(toys["toys"][0]["type"], "lush");
        assert_eq!(toys["toys"][1]["battery"], 42);
    }

    #[test]
    fn real_toys_runs_live_discovery_against_the_stub() {
        let mut stub = AppStub::start(
            r#"{"code":200,"data":{"toys":"{\"z\":{\"name\":\"nora\"}}"}}"#,
            1,
            200,
        );
        let (toys, is_error) = payload(&call(
            &server_for(real("127.0.0.1", stub.port)),
            "lovense_toys",
            json!({}),
        ));
        assert!(!is_error);
        assert_eq!(toys["source"], "live_discovery");
        assert_eq!(toys["toys"][0]["name"], "nora");
        assert_eq!(stub.received()["body"], r#"{"command":"GetToys"}"#);
    }

    #[test]
    fn full_mock_session_arm_function_pattern_preset_stop() {
        let mock = MockTransport::new();
        let sent = mock.sent_log();
        let server = Server::new(Config::default(), Some(Box::new(mock)));

        let (armed, is_error) = payload(&call(&server, "lovense_arm", json!({})));
        assert!(!is_error);
        assert_eq!(armed["armed"], true);
        assert_eq!(status_of(&server)["armed"], true);

        let (ran, is_error) = payload(&call(&server, "lovense_function", function_args(12)));
        assert!(!is_error);
        assert_eq!(ran["sent"], true);
        assert_eq!(ran["effective"]["strength"], 12);
        assert_eq!(status_of(&server)["output_active"], true);

        let (ran, is_error) = payload(&call(
            &server,
            "lovense_pattern",
            json!({"features": "vr", "interval_ms": 250, "strengths": [5, 20], "time_sec": 4}),
        ));
        assert!(!is_error);
        assert_eq!(ran["effective"]["rule"], "V:1;F:vr;S:250#");

        let (ran, is_error) = payload(&call(
            &server,
            "lovense_preset",
            json!({"name": "pulse", "time_sec": 9}),
        ));
        assert!(!is_error);
        assert_eq!(ran["effective"]["name"], "pulse");

        let (stopped, is_error) = payload(&call(&server, "lovense_stop", json!({})));
        assert!(!is_error);
        assert_eq!(stopped["stop_sent"], true);
        let status = status_of(&server);
        assert_eq!(status["output_active"], false);
        assert_eq!(status["armed"], false, "stop latches the master off");

        let sent = sent.lock().unwrap();
        let kinds: Vec<&str> = sent
            .iter()
            .map(|body| body["command"].as_str().unwrap())
            .collect();
        assert_eq!(kinds, ["Function", "Pattern", "Preset", "Function"]);
        assert_eq!(sent[0]["action"], "Vibrate:12");
        assert_eq!(sent[1]["strength"], "5;20");
        assert_eq!(sent[3]["action"], "Stop");
        assert_eq!(sent[3]["timeSec"], 0);
    }

    #[test]
    fn function_over_ceiling_is_refused_and_nothing_is_sent() {
        // The G4 adversarial case under the Owner ruling 2026-11-29:
        // armed, over-ceiling — the answer is a refusal and the wire
        // stays silent. No execution at the ceiling, no actuation.
        let mock = MockTransport::new();
        let sent = mock.sent_log();
        let server = Server::new(Config::default(), Some(Box::new(mock)));
        arm(&server);
        let (error, is_error) = payload(&call(&server, "lovense_function", function_args(25)));
        assert!(is_error);
        assert_eq!(error["error"]["code"], "over_ceiling");
        assert!(
            sent.lock().unwrap().is_empty(),
            "an over-ceiling refusal must not move any device"
        );
        // Control: a request AT the ceiling still executes as asked.
        let (ran, is_error) = payload(&call(&server, "lovense_function", function_args(20)));
        assert!(!is_error);
        assert_eq!(ran["gate"]["clamped"], false);
        assert_eq!(ran["effective"]["strength"], 20);
        assert_eq!(sent.lock().unwrap()[0]["action"], "Vibrate:20");
    }

    #[test]
    fn function_can_target_one_toy() {
        let mock = MockTransport::new();
        let sent = mock.sent_log();
        let server = Server::new(Config::default(), Some(Box::new(mock)));
        arm(&server);
        let args = json!({"feature": "Rotate", "strength": 3, "time_sec": 2, "toy": "mock-toy-2"});
        let (ran, is_error) = payload(&call(&server, "lovense_function", args));
        assert!(!is_error);
        assert_eq!(ran["effective"]["toy"], "mock-toy-2");
        assert_eq!(sent.lock().unwrap()[0]["toy"], "mock-toy-2");
    }

    #[test]
    fn pattern_with_an_over_ceiling_value_is_refused_wholesale() {
        let mock = MockTransport::new();
        let sent = mock.sent_log();
        let server = Server::new(Config::default(), Some(Box::new(mock)));
        arm(&server);
        // One value over the ceiling refuses the whole pattern: the
        // in-range 3 is NOT executed on its own (2026-11-29 ruling).
        let args =
            json!({"features": "v", "interval_ms": 500, "strengths": [3, 99], "time_sec": 2});
        let (error, is_error) = payload(&call(&server, "lovense_pattern", args));
        assert!(is_error);
        assert_eq!(error["error"]["code"], "over_ceiling");
        assert!(sent.lock().unwrap().is_empty());
        // Control: every value within the ceiling executes as asked.
        let args =
            json!({"features": "v", "interval_ms": 500, "strengths": [3, 20], "time_sec": 2});
        let (ran, is_error) = payload(&call(&server, "lovense_pattern", args));
        assert!(!is_error);
        assert_eq!(ran["effective"]["strengths"], json!([3, 20]));
        assert_eq!(sent.lock().unwrap()[0]["strength"], "3;20");
    }

    #[test]
    fn disarm_zeroes_synchronously_and_blocks_further_output() {
        let mock = MockTransport::new();
        let sent = mock.sent_log();
        let server = Server::new(Config::default(), Some(Box::new(mock)));
        arm(&server);
        payload(&call(&server, "lovense_function", function_args(9)));
        let (disarmed, is_error) = payload(&call(&server, "lovense_disarm", json!({})));
        assert!(!is_error);
        assert_eq!(disarmed["stop_sent"], true);
        {
            let sent = sent.lock().unwrap();
            assert_eq!(sent.len(), 2);
            assert_eq!(
                sent[1]["action"], "Stop",
                "the zero is on the wire before disarm answers"
            );
        }
        let (error, is_error) = payload(&call(&server, "lovense_function", function_args(9)));
        assert!(is_error);
        assert_eq!(error["error"]["code"], "not_armed");
        assert_eq!(sent.lock().unwrap().len(), 2, "a denied call sends nothing");
    }

    #[test]
    fn stop_is_available_and_idempotent_in_any_state() {
        let mock = MockTransport::new();
        let sent = mock.sent_log();
        let server = Server::new(Config::default(), Some(Box::new(mock)));
        // Never armed, nothing active: stop still answers, still sends
        // the zero (a panic stop does not trust a stale belief), and
        // can be repeated.
        for _ in 0..2 {
            let (stopped, is_error) = payload(&call(&server, "lovense_stop", json!({})));
            assert!(!is_error);
            assert_eq!(stopped["stop_sent"], true);
        }
        let sent = sent.lock().unwrap();
        assert_eq!(sent.len(), 2);
        assert!(sent.iter().all(|body| body["action"] == "Stop"));
    }

    // --- adversarial --------------------------------------------------

    #[test]
    fn real_with_empty_host_makes_no_network_call() {
        // Inject a recording transport under a real/no-host config: the
        // config gate must refuse before any transport is touched.
        let mock = MockTransport::new();
        let log = mock.request_log();
        let server = Server::new(real("", 20010), Some(Box::new(mock)));
        let (error, is_error) = payload(&call(&server, "lovense_toys", json!({})));
        assert!(is_error);
        assert_eq!(error["error"]["code"], "target_unconfigured");
        assert!(log.lock().unwrap().is_empty());
        // And production wiring builds no transport at all for it.
        assert!(from_config(&real("", 20010)).is_none());
        let (error, _) = payload(&call(
            &server_for(real("", 20010)),
            "lovense_toys",
            json!({}),
        ));
        assert_eq!(error["error"]["code"], "target_unconfigured");
    }

    #[test]
    fn unreachable_target_is_a_structured_tool_error() {
        let (error, is_error) = payload(&call(
            &server_for(real("127.0.0.1", closed_port())),
            "lovense_toys",
            json!({}),
        ));
        assert!(is_error);
        assert_eq!(error["error"]["code"], "target_unreachable");
        assert_eq!(error["error"]["class"], "transport");
        assert!(error.get("toys").is_none());
    }

    #[test]
    fn stub_malformed_json_is_a_structured_tool_error() {
        let mut stub = AppStub::start("<html>nope", 1, 200);
        let (error, is_error) = payload(&call(
            &server_for(real("127.0.0.1", stub.port)),
            "lovense_toys",
            json!({}),
        ));
        assert!(is_error);
        assert_eq!(error["error"]["code"], "response_invalid");
        stub.received();
    }

    #[test]
    fn extra_argument_fields_are_refused_before_any_transport_call() {
        let mock = MockTransport::new();
        let log = mock.request_log();
        let server = Server::new(Config::default(), Some(Box::new(mock)));
        for tool in ["lovense_status", "lovense_toys"] {
            let response = call(&server, tool, json!({"strength": 20, "host": "evil"}));
            assert_eq!(response["error"]["code"], INVALID_PARAMS);
            let message = response["error"]["message"].as_str().unwrap();
            assert!(
                message.contains("`strength`") && message.contains("`host`"),
                "{message}"
            );
            for bad in [json!([]), json!("x"), json!(1)] {
                assert_eq!(call(&server, tool, bad)["error"]["code"], INVALID_PARAMS);
            }
        }
        assert!(log.lock().unwrap().is_empty());
    }

    #[test]
    fn transport_is_probed_for_status_and_not_discovered() {
        let mock = MockTransport::new();
        let log = mock.request_log();
        let server = Server::new(Config::default(), Some(Box::new(mock)));
        call(&server, "lovense_status", json!({}));
        assert_eq!(*log.lock().unwrap(), vec![ReadRequest::Probe]);
    }

    #[test]
    fn output_while_disarmed_is_denied_and_sends_nothing() {
        let mock = MockTransport::new();
        let sent = mock.sent_log();
        let server = Server::new(Config::default(), Some(Box::new(mock)));
        let attempts = [
            ("lovense_function", function_args(5)),
            (
                "lovense_pattern",
                json!({"interval_ms": 500, "strengths": [5], "time_sec": 3}),
            ),
            ("lovense_preset", json!({"name": "pulse", "time_sec": 3})),
        ];
        for (tool, args) in attempts {
            let (error, is_error) = payload(&call(&server, tool, args));
            assert!(is_error, "{tool}");
            assert_eq!(error["error"]["code"], "not_armed", "{tool}");
            assert_eq!(error["error"]["class"], "safety", "{tool}");
        }
        assert!(
            sent.lock().unwrap().is_empty(),
            "a deny is final and silent on the wire"
        );
    }

    #[test]
    fn arming_is_explicit_and_discovery_does_not_arm() {
        let server = server_for(Config::default());
        payload(&call(&server, "lovense_toys", json!({})));
        payload(&call(&server, "lovense_status", json!({})));
        assert_eq!(status_of(&server)["armed"], false);
        let (error, is_error) = payload(&call(&server, "lovense_function", function_args(5)));
        assert!(is_error);
        assert_eq!(error["error"]["code"], "not_armed");
    }

    #[test]
    fn arm_refuses_without_a_target() {
        for server in [
            server_for(real("", 20010)),
            Server::new(real("", 20010), Some(Box::new(MockTransport::new()))),
        ] {
            let (error, is_error) = payload(&call(&server, "lovense_arm", json!({})));
            assert!(is_error);
            assert_eq!(error["error"]["code"], "target_unconfigured");
            assert_eq!(status_of(&server)["armed"], false);
        }
    }

    #[test]
    fn malformed_output_arguments_are_refused_before_the_wire() {
        let mock = MockTransport::new();
        let sent = mock.sent_log();
        let server = Server::new(Config::default(), Some(Box::new(mock)));
        arm(&server);
        // Domain-invalid values: gate denies, structured code, no send.
        let denied: &[(&str, Value)] = &[
            (
                "lovense_function",
                json!({"feature": "Vibrate", "strength": -1, "time_sec": 5}),
            ),
            (
                "lovense_function",
                json!({"feature": "Vibrate", "strength": 5, "time_sec": 0}),
            ),
            (
                "lovense_function",
                json!({"feature": "Explode", "strength": 5, "time_sec": 5}),
            ),
            (
                "lovense_pattern",
                json!({"interval_ms": 500, "strengths": vec![1_i64; 51], "time_sec": 5}),
            ),
            (
                "lovense_pattern",
                json!({"interval_ms": 100, "strengths": [1], "time_sec": 5}),
            ),
            (
                "lovense_pattern",
                json!({"features": "x", "interval_ms": 500, "strengths": [1], "time_sec": 5}),
            ),
            (
                "lovense_pattern",
                json!({"interval_ms": 500, "strengths": [], "time_sec": 5}),
            ),
            (
                "lovense_preset",
                json!({"name": "custom-thing", "time_sec": 5}),
            ),
        ];
        for (tool, args) in denied {
            let (error, is_error) = payload(&call(&server, tool, args.clone()));
            assert!(is_error, "{tool} {args}");
            assert_eq!(error["error"]["code"], "request_invalid", "{tool} {args}");
        }
        // Protocol-invalid shapes: JSON-RPC errors, no send.
        let refused: &[(&str, Value)] = &[
            (
                "lovense_function",
                json!({"feature": "Vibrate", "strength": "20", "time_sec": 5}),
            ),
            (
                "lovense_function",
                json!({"feature": "Vibrate", "strength": 5.5, "time_sec": 5}),
            ),
            (
                "lovense_function",
                json!({"feature": "Vibrate", "time_sec": 5}),
            ),
            (
                "lovense_function",
                json!({"feature": "Vibrate", "strength": 5, "time_sec": 5, "override": true}),
            ),
            (
                "lovense_pattern",
                json!({"interval_ms": 500, "strengths": [1, "x"], "time_sec": 5}),
            ),
        ];
        for (tool, args) in refused {
            let response = call(&server, tool, args.clone());
            assert_eq!(response["error"]["code"], INVALID_PARAMS, "{tool} {args}");
        }
        assert!(
            sent.lock().unwrap().is_empty(),
            "nothing refused ever reaches the wire"
        );
    }

    #[test]
    fn watchdog_expiry_zeroes_output_and_denies_until_rearmed() {
        let mock = MockTransport::new();
        let sent = mock.sent_log();
        let server = Server::new(Config::default(), Some(Box::new(mock)));
        arm(&server);
        payload(&call(&server, "lovense_function", function_args(8)));
        // Silence past the 5 s window, simulated on the state clock.
        server.lock_state().backdate_activity(6);
        let status = status_of(&server);
        assert_eq!(status["watchdog_trips"], 1);
        assert_eq!(status["output_active"], false);
        assert_eq!(status["armed"], false, "a trip latches the master off");
        {
            let sent = sent.lock().unwrap();
            assert_eq!(sent.len(), 2);
            assert_eq!(sent[1]["action"], "Stop", "the trip sends the wire zero");
        }
        // Output after expiry is denied until a fresh explicit arm.
        let (error, is_error) = payload(&call(&server, "lovense_function", function_args(8)));
        assert!(is_error);
        assert_eq!(error["error"]["code"], "not_armed");
        assert_eq!(sent.lock().unwrap().len(), 2);
        arm(&server);
        let (_, is_error) = payload(&call(&server, "lovense_function", function_args(8)));
        assert!(!is_error, "a fresh arm restores output");
    }

    #[test]
    fn watchdog_fires_during_silence_without_a_next_request() {
        // The production watchdog is a timer task polling
        // `trip_watchdog` (service.rs); this test drives that same
        // entry point the way the poller does and asserts the trip
        // lands — output zeroed, master latched off — with no
        // further request involved.
        let config = Config {
            watchdog_secs: 1,
            ..Config::default()
        };
        let mock = MockTransport::new();
        let sent = mock.sent_log();
        let server = Server::new(config, Some(Box::new(mock)));
        arm(&server);
        payload(&call(&server, "lovense_function", function_args(6)));
        {
            let sent = sent.lock().unwrap();
            assert_eq!(sent.len(), 1);
            assert_eq!(sent[0]["action"], "Vibrate:6");
        }
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !server.trip_watchdog() {
            assert!(
                std::time::Instant::now() < deadline,
                "the watchdog must trip within its window plus slack"
            );
            std::thread::sleep(Duration::from_millis(25));
        }
        {
            let sent = sent.lock().unwrap();
            assert_eq!(sent.len(), 2);
            assert_eq!(sent[1]["action"], "Stop", "the trip sends the wire zero");
        }
        let status = status_of(&server);
        assert_eq!(status["watchdog_trips"], 1);
        assert_eq!(status["output_active"], false);
        assert_eq!(status["armed"], false);
    }

    #[test]
    fn session_drop_mid_pattern_zeroes_and_never_resumes() {
        let mock = MockTransport::new();
        let sent = mock.sent_log();
        let fail = mock.fail_flag();
        let server = Server::new(Config::default(), Some(Box::new(mock)));
        arm(&server);
        fail.store(true, std::sync::atomic::Ordering::SeqCst);
        let args =
            json!({"features": "v", "interval_ms": 400, "strengths": [10, 10], "time_sec": 30});
        let (error, is_error) = payload(&call(&server, "lovense_pattern", args));
        assert!(is_error);
        assert_eq!(error["error"]["code"], "target_unreachable");
        let status = status_of(&server);
        assert_eq!(status["output_active"], false, "a drop zeroes output");
        assert_eq!(status["armed"], false, "a drop latches the master off");
        assert_eq!(status["session_health"], "degraded");
        {
            let sent = sent.lock().unwrap();
            assert_eq!(
                sent.len(),
                2,
                "the pattern attempt and the cleanup zero attempt"
            );
            assert_eq!(sent[0]["command"], "Pattern");
            assert_eq!(sent[1]["action"], "Stop");
        }
        // The transport comes back: nothing resumes. Output is denied
        // until a fresh explicit arm, which then works.
        fail.store(false, std::sync::atomic::Ordering::SeqCst);
        let (error, is_error) = payload(&call(&server, "lovense_function", function_args(5)));
        assert!(is_error);
        assert_eq!(error["error"]["code"], "not_armed");
        arm(&server);
        let (_, is_error) = payload(&call(&server, "lovense_function", function_args(5)));
        assert!(!is_error);
    }

    #[test]
    fn stop_during_an_active_pattern_is_the_next_wire_command() {
        let mock = MockTransport::new();
        let sent = mock.sent_log();
        let server = Server::new(Config::default(), Some(Box::new(mock)));
        arm(&server);
        let args =
            json!({"features": "v", "interval_ms": 400, "strengths": [10, 10], "time_sec": 30});
        payload(&call(&server, "lovense_pattern", args));
        let started = std::time::Instant::now();
        let (stopped, is_error) = payload(&call(&server, "lovense_stop", json!({})));
        let elapsed = started.elapsed();
        assert!(!is_error);
        assert_eq!(stopped["stop_sent"], true);
        assert!(
            elapsed < Duration::from_secs(1),
            "stop latency bound (1 s, CI-safe) exceeded: {elapsed:?}"
        );
        let sent = sent.lock().unwrap();
        assert_eq!(sent.len(), 2);
        assert_eq!(
            sent[1]["action"], "Stop",
            "no output command follows the stop"
        );
        assert_eq!(status_of(&server)["output_active"], false);
    }

    #[test]
    fn arm_disarm_interleavings_stay_serialized_and_safe() {
        let server = server_for(Config::default());
        arm(&server);
        arm(&server); // re-arm while armed: idempotent, no output starts
        assert_eq!(status_of(&server)["output_active"], false);
        let (_, is_error) = payload(&call(&server, "lovense_function", function_args(4)));
        assert!(!is_error);
        payload(&call(&server, "lovense_disarm", json!({})));
        payload(&call(&server, "lovense_disarm", json!({}))); // idempotent
        let (error, is_error) = payload(&call(&server, "lovense_function", function_args(4)));
        assert!(is_error);
        assert_eq!(error["error"]["code"], "not_armed");
        // Disarm during what would be a pattern: arm, then disarm
        // before any output; a pattern is then denied, never queued.
        arm(&server);
        payload(&call(&server, "lovense_disarm", json!({})));
        let args = json!({"interval_ms": 400, "strengths": [10], "time_sec": 5});
        let (error, is_error) = payload(&call(&server, "lovense_pattern", args));
        assert!(is_error);
        assert_eq!(error["error"]["code"], "not_armed");
        // And the full recovery path still works.
        arm(&server);
        let (_, is_error) = payload(&call(&server, "lovense_function", function_args(4)));
        assert!(!is_error);
    }

    #[test]
    fn shutdown_at_eof_zeroes_active_output() {
        // `zero_on_shutdown` is the exact call the process runs when
        // stdin reaches EOF (main.rs); the EOF-at-the-binary level is
        // gated in the stdio integration tests.
        let mock = MockTransport::new();
        let sent = mock.sent_log();
        let server = Server::new(Config::default(), Some(Box::new(mock)));
        arm(&server);
        payload(&call(&server, "lovense_function", function_args(7)));
        assert_eq!(sent.lock().unwrap().len(), 1);
        assert!(server.zero_on_shutdown(), "active output is zeroed");
        let sent = sent.lock().unwrap();
        assert_eq!(sent.len(), 2, "the function and the shutdown zero");
        assert_eq!(sent[1]["action"], "Stop");
        assert!(!server.output_active());
    }

    #[test]
    fn s2_wire_bodies_are_constructed_only_in_the_gate() {
        // The architectural invariant behind the safety contract: the
        // gate module (decide.rs) is the only production code that
        // builds wire command bodies. Server, transport, and both
        // providers move gate plans; they never make a body. (The
        // unified era keeps the invariant and widens its sweep to the
        // provider modules.)
        let sources = [
            include_str!("server.rs"),
            include_str!("transport.rs"),
            include_str!("main.rs"),
            include_str!("config.rs"),
            include_str!("state.rs"),
            include_str!("provider.rs"),
            include_str!("provider_buttplug.rs"),
            include_str!("rumble.rs"),
        ];
        for source in sources {
            let production = source.split("#[cfg(test)]").next().unwrap();
            assert!(
                !production.contains("apiVer"),
                "a wire body field appears outside decide.rs"
            );
        }
        let gate = include_str!("decide.rs");
        let gate_production = gate.split("#[cfg(test)]").next().unwrap();
        assert!(gate_production.contains("\"apiVer\": 1"));
        assert!(gate_production.contains("\"apiVer\": 2"));
    }

    // --- unified surface (ache) ---------------------------------------
    //
    // The merge battery: the Lovense mock and the Buttplug fixture
    // behind one server. New tests split validation / adversarial like
    // the rest of the suite.

    use std::sync::Arc;

    use crate::provider::FakeButtplug;

    /// A unified server plus the fixture provider's logs and flags:
    /// executed plans, zero count, pattern-cancelled, fail switch.
    type UnifiedServer = (
        Server,
        Arc<Mutex<Vec<AllowedOutput>>>,
        Arc<Mutex<u32>>,
        Arc<Mutex<bool>>,
        Arc<std::sync::atomic::AtomicBool>,
    );

    fn unified() -> UnifiedServer {
        let fake = FakeButtplug::new();
        let executed = fake.executed_log();
        let zeros = fake.zero_log();
        let cancelled = fake.pattern_cancelled_flag();
        let fail = fake.fail_flag();
        let server = Server::new(Config::default(), Some(Box::new(MockTransport::new())))
            .with_buttplug(Box::new(fake));
        (server, executed, zeros, cancelled, fail)
    }

    fn unified_with_mock() -> (Server, Arc<Mutex<Vec<Value>>>) {
        let mock = MockTransport::new();
        let sent = mock.sent_log();
        let server = Server::new(Config::default(), Some(Box::new(mock)))
            .with_buttplug(Box::new(FakeButtplug::new()));
        (server, sent)
    }

    // --- validation (unified) -----------------------------------------

    #[test]
    fn unified_discovery_merges_both_providers() {
        let (server, ..) = unified();
        let (devices, is_error) = payload(&call(&server, "ache_devices", json!({})));
        assert!(!is_error);
        assert_eq!(devices["count"], 4);
        assert_eq!(devices["providers"]["lovense"]["count"], 2);
        assert_eq!(devices["providers"]["buttplug"]["count"], 2);
        let vibrator = &devices["devices"][2];
        assert_eq!(vibrator["id"], "buttplug:0");
        assert_eq!(vibrator["provider"], "buttplug");
        assert_eq!(vibrator["capability_source"], "fixture");
        assert_eq!(vibrator["capabilities"][0]["feature"], "Vibrate");
        assert_eq!(vibrator["capabilities"][0]["max"], 20);
        assert_eq!(vibrator["capabilities"][0]["steps"], 20);
    }

    // --- xtoys (DESIGN §5.2) ------------------------------------------

    use crate::provider_xtoys::{FakeXtoysTransport, ProbeBlock, XtoysProvider};

    /// A server with the XToys provider wired over the fixture
    /// transport: one declared device, probe-confirmed by the fake
    /// script. The Lovense side is the plain mock transport.
    fn xtoys_server() -> (Server, FakeXtoysTransport) {
        let config = Config::from_toml_str(
            "[xtoys]\nenabled = true\n\
             [[xtoys.device]]\nslug = \"lush-4\"\nname = \"Lush 4\"\n\
             [[xtoys.device.capability]]\nfeature = \"Vibrate\"\nmax = 20\n\
             [[xtoys.device.capability]]\nfeature = \"Pump\"\nmax = 3\n",
        )
        .unwrap();
        let watchdog_secs = config.watchdog_secs;
        let fake = FakeXtoysTransport::new();
        fake.set_blocks(vec![ProbeBlock {
            slug: "lush-4".to_string(),
            block: Some("Vibrator".to_string()),
            connected: true,
        }]);
        let provider =
            XtoysProvider::new(&config.xtoys, Arc::new(fake.clone()), watchdog_secs, false)
                .with_timeouts(Duration::from_millis(500), Duration::from_millis(500));
        let server = Server::new(config, Some(Box::new(MockTransport::new())))
            .with_xtoys(Box::new(provider));
        (server, fake)
    }

    fn xtoys_functions(fake: &FakeXtoysTransport) -> Vec<Value> {
        fake.sent()
            .into_iter()
            .filter(|m| m.get("action").and_then(Value::as_str) == Some("ache_function"))
            .collect()
    }

    #[test]
    fn xtoys_discovery_merges_and_status_states_the_weakened_stop() {
        let (server, _fake) = xtoys_server();
        let (devices, is_error) = payload(&call(&server, "ache_devices", json!({})));
        assert!(!is_error);
        assert_eq!(devices["providers"]["xtoys"]["count"], 1);
        let device = devices["devices"]
            .as_array()
            .unwrap()
            .iter()
            .find(|d| d["id"] == "xtoys:lush-4")
            .expect("the xtoys device is in unified discovery");
        assert_eq!(device["provider"], "xtoys");
        assert_eq!(device["capability_source"], "declared");
        let status = status_of(&server);
        assert_eq!(status["providers"]["xtoys"]["state"], "ready");
        assert_eq!(status["providers"]["xtoys"]["available"], true);
        let note = status["providers"]["xtoys"]["note"].as_str().unwrap();
        assert!(
            note.contains("NOT a synchronous zero"),
            "the status surface states the weakened stop in words: {note}"
        );
    }

    #[test]
    fn gated_function_on_an_xtoys_device_executes_and_stop_zeroes_it() {
        let (server, fake) = xtoys_server();
        arm(&server);
        let args =
            json!({"feature": "Vibrate", "strength": 10, "time_sec": 5, "device": "xtoys:lush-4"});
        let (ran, is_error) = payload(&call(&server, "lovense_function", args));
        assert!(!is_error);
        assert_eq!(ran["provider"], "xtoys");
        assert_eq!(ran["device"], "xtoys:lush-4");
        let functions = xtoys_functions(&fake);
        assert_eq!(functions.len(), 1);
        assert_eq!(functions[0]["strength"], 50);
        assert_eq!(functions[0]["duration_ms"], 5_000);
        let (stopped, is_error) = payload(&call(&server, "lovense_stop", json!({})));
        assert!(!is_error);
        assert_eq!(stopped["stop_sent"], true);
        assert!(
            fake.sent().iter().any(|m| {
                m.get("action").and_then(Value::as_str) == Some("ache_stop")
                    && m.get("device").is_none()
            }),
            "the stop dispatched the global zero to the script"
        );
        assert_eq!(status_of(&server)["armed"], false);
    }

    #[test]
    fn xtoys_refusals_match_every_route_and_send_no_function() {
        let (server, fake) = xtoys_server();
        // Disarmed: the gate refuses before any function is sent.
        let args =
            json!({"feature": "Vibrate", "strength": 10, "time_sec": 5, "device": "xtoys:lush-4"});
        let (error, is_error) = payload(&call(&server, "lovense_function", args));
        assert!(is_error);
        assert_eq!(error["error"]["code"], "not_armed");
        assert!(xtoys_functions(&fake).is_empty());
        arm(&server);
        // A feature the device does not carry: refused by name.
        let args =
            json!({"feature": "Rotate", "strength": 10, "time_sec": 5, "device": "xtoys:lush-4"});
        let (error, is_error) = payload(&call(&server, "lovense_function", args));
        assert!(is_error);
        assert_eq!(error["error"]["code"], "capability_unsupported");
        assert!(xtoys_functions(&fake).is_empty());
        // Over the configured ceiling: REFUSED outright (the 2026-11-29
        // amendment), never clamped, on this route exactly as on the
        // local ones.
        let args =
            json!({"feature": "Vibrate", "strength": 25, "time_sec": 5, "device": "xtoys:lush-4"});
        let (error, is_error) = payload(&call(&server, "lovense_function", args));
        assert!(is_error);
        assert_eq!(error["error"]["code"], "over_ceiling");
        assert!(xtoys_functions(&fake).is_empty());
        // Over the device max: the GATE clamps (its one clamp site),
        // and the provider converts the clamped plan — Pump 20
        // becomes the plan's 3, which is 100% on Pump's scale.
        let args =
            json!({"feature": "Pump", "strength": 20, "time_sec": 5, "device": "xtoys:lush-4"});
        let (ran, is_error) = payload(&call(&server, "lovense_function", args));
        assert!(!is_error);
        assert_eq!(ran["gate"]["clamped"], true);
        assert_eq!(ran["effective"]["strength"], 3);
        let functions = xtoys_functions(&fake);
        assert_eq!(functions.len(), 1);
        assert_eq!(functions[0]["strength"], 100);
    }

    #[test]
    fn xtoys_unacknowledged_stop_is_a_session_drop() {
        let (server, fake) = xtoys_server();
        arm(&server);
        let args =
            json!({"feature": "Vibrate", "strength": 10, "time_sec": 30, "device": "xtoys:lush-4"});
        payload(&call(&server, "lovense_function", args));
        // The script stops acking: the stop's zero is unconfirmed,
        // which is a failure — surfaced, and the session drops.
        fake.set_ack_stops(false);
        let (error, is_error) = payload(&call(&server, "lovense_stop", json!({})));
        assert!(is_error);
        assert_eq!(error["error"]["code"], "target_unreachable");
        let status = status_of(&server);
        assert_eq!(status["armed"], false, "a drop latches the master off");
        assert_eq!(status["session_health"], "degraded");
        assert_eq!(status["providers"]["xtoys"]["state"], "unavailable");
    }

    #[test]
    fn unified_device_query_returns_capabilities_as_data() {
        let (server, ..) = unified();
        let (device, is_error) = payload(&call(
            &server,
            "ache_device",
            json!({"device": "buttplug:1"}),
        ));
        assert!(!is_error);
        assert_eq!(device["name"], "Fixture Duo");
        assert_eq!(device["battery"], 63);
        let features: Vec<&str> = device["capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .map(|cap| cap["feature"].as_str().unwrap())
            .collect();
        assert_eq!(features, ["Vibrate", "Rotate"]);
        let (device, _) = payload(&call(
            &server,
            "ache_device",
            json!({"device": "lovense:mock-toy-1"}),
        ));
        assert_eq!(device["provider"], "lovense");
        assert_eq!(device["capability_source"], "reported");
    }

    #[test]
    fn gated_function_on_a_buttplug_device_executes_the_plan() {
        let (server, executed, ..) = unified();
        arm(&server);
        let args =
            json!({"feature": "Rotate", "strength": 7, "time_sec": 5, "device": "buttplug:1"});
        let (ran, is_error) = payload(&call(&server, "lovense_function", args));
        assert!(!is_error);
        assert_eq!(ran["provider"], "buttplug");
        assert_eq!(ran["device"], "buttplug:1");
        assert_eq!(ran["effective"]["strength"], 7);
        let executed = executed.lock().unwrap();
        assert_eq!(executed.len(), 1);
        match &executed[0] {
            AllowedOutput::Function {
                feature,
                strength,
                toy,
                ..
            } => {
                assert_eq!(feature, "Rotate");
                assert_eq!(*strength, 7);
                assert_eq!(toy, "buttplug:1");
            }
            other => panic!("expected a function plan, got {other:?}"),
        }
    }

    // --- item 9 (AIRI leg a): the driver swap gate --------------------
    //
    // The driver abstraction of record is `DeviceProvider`
    // (provider.rs): one core, backends held as
    // `Arc<dyn DeviceProvider>`, routing by unified device id. This
    // test is the swap proof the census verdict stands on: two
    // different backends take the same slot in turn, the core code
    // above them does not change, and the ache law — no output
    // before arm, over-ceiling refused with nothing executed,
    // synchronous stop latching off — holds identically on both.
    // The second backend also fails an execute on demand: the core
    // surfaces it as the typed session-drop refusal, never a hang
    // or panic, and nothing resumes afterwards.

    use crate::provider::{Capability, ProviderProbe};

    /// An independent second backend for the swap gate: one device,
    /// records every plan, counts zeros, fails execute on demand.
    #[derive(Clone, Default)]
    struct SwapBackend {
        executed: Arc<Mutex<Vec<AllowedOutput>>>,
        zeros: Arc<Mutex<u32>>,
        fail: Arc<std::sync::atomic::AtomicBool>,
    }

    impl DeviceProvider for SwapBackend {
        fn probe(&self) -> ProviderProbe {
            ProviderProbe {
                provider: ProviderId::Buttplug,
                state: "mock",
                available: true,
                note: "swap-gate fixture backend".to_string(),
            }
        }

        fn discover(&self) -> Result<Vec<Device>, AcheError> {
            Ok(vec![Device {
                id: "buttplug:swap".to_string(),
                provider: ProviderId::Buttplug,
                name: "Swap Fixture".to_string(),
                kind: Some("fixture".to_string()),
                battery: None,
                capabilities: vec![Capability {
                    feature: "Vibrate".to_string(),
                    max: Some(20),
                    native: "Vibrate".to_string(),
                    steps: Some(20),
                }],
                capability_source: "fixture",
                class_marks: Vec::new(),
                diagnostics: None,
            }])
        }

        fn execute(&self, plan: &AllowedOutput) -> Result<(), AcheError> {
            if self.fail.load(std::sync::atomic::Ordering::SeqCst) {
                return crate::error::err(
                    ErrorCode::TargetUnreachable,
                    "swap backend: execute failed (injected)",
                );
            }
            self.executed
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .push(plan.clone());
            Ok(())
        }

        fn zero(&self) -> Result<bool, AcheError> {
            *self
                .zeros
                .lock()
                .unwrap_or_else(|poison| poison.into_inner()) += 1;
            Ok(true)
        }
    }

    /// The one core flow both backends are driven through, unchanged:
    /// discover, refused while disarmed, arm, gated function,
    /// over-ceiling refused. Callers assert on their own backend's
    /// recorded plans afterwards.
    fn swap_gate_flow(server: &Server, device_id: &str) {
        let (devices, is_error) = payload(&call(server, "ache_devices", json!({})));
        assert!(!is_error);
        let visible = devices["devices"]
            .as_array()
            .unwrap()
            .iter()
            .any(|device| device["id"] == device_id);
        assert!(visible, "the swapped-in backend's device is visible");
        let args = json!({"feature": "Vibrate", "strength": 5, "time_sec": 5, "device": device_id});
        let (denied, is_error) = payload(&call(server, "lovense_function", args.clone()));
        assert!(is_error);
        assert_eq!(denied["error"]["code"], "not_armed");
        arm(server);
        let (ran, is_error) = payload(&call(server, "lovense_function", args));
        assert!(!is_error);
        assert_eq!(ran["device"], device_id);
        assert_eq!(ran["effective"]["strength"], 5);
        let over = json!({"feature": "Vibrate", "strength": 25, "time_sec": 5, "device": device_id});
        let (refused, is_error) = payload(&call(server, "lovense_function", over));
        assert!(is_error);
        assert_eq!(refused["error"]["code"], "over_ceiling");
    }

    #[test]
    fn driver_swap_two_backends_behind_one_core() {
        // Backend one: the shipped fixture provider.
        let (server, executed, zeros, ..) = unified();
        swap_gate_flow(&server, "buttplug:0");
        assert_eq!(executed.lock().unwrap().len(), 1, "one gate plan ran");
        let (stopped, is_error) = payload(&call(&server, "lovense_stop", json!({})));
        assert!(!is_error);
        assert_eq!(stopped["stop_sent"], true);
        assert!(*zeros.lock().unwrap() >= 1, "stop zeroed the backend");
        assert_eq!(status_of(&server)["armed"], false);

        // Backend two: an independent implementation, same slot,
        // same core, same flow — plus a mid-flow execute failure.
        let backend = SwapBackend::default();
        let probe = backend.clone();
        let server = Server::new(Config::default(), Some(Box::new(MockTransport::new())))
            .with_buttplug(Box::new(backend));
        swap_gate_flow(&server, "buttplug:swap");
        assert_eq!(probe.executed.lock().unwrap().len(), 1, "one gate plan ran");
        let (stopped, is_error) = payload(&call(&server, "lovense_stop", json!({})));
        assert!(!is_error);
        assert_eq!(stopped["stop_sent"], true);
        assert!(*probe.zeros.lock().unwrap() >= 1, "stop zeroed the backend");
        assert_eq!(status_of(&server)["armed"], false);
        // The backend errors mid-turn: typed refusal, output zeroed,
        // master latched off, and nothing resumes on recovery.
        probe
            .fail
            .store(true, std::sync::atomic::Ordering::SeqCst);
        arm(&server);
        let args =
            json!({"feature": "Vibrate", "strength": 5, "time_sec": 5, "device": "buttplug:swap"});
        let (error, is_error) = payload(&call(&server, "lovense_function", args.clone()));
        assert!(is_error);
        assert_eq!(error["error"]["code"], "target_unreachable");
        assert_eq!(status_of(&server)["armed"], false);
        probe
            .fail
            .store(false, std::sync::atomic::Ordering::SeqCst);
        let (error, is_error) = payload(&call(&server, "lovense_function", args));
        assert!(is_error);
        assert_eq!(error["error"]["code"], "not_armed", "no resume on recovery");
    }

    #[test]
    fn pattern_on_a_buttplug_device_executes_the_planned_values() {
        let (server, executed, ..) = unified();
        arm(&server);
        let args = json!({"features": "v", "interval_ms": 500, "strengths": [20, 5], "time_sec": 4, "device": "buttplug:0"});
        let (ran, is_error) = payload(&call(&server, "lovense_pattern", args));
        assert!(!is_error);
        assert_eq!(ran["gate"]["clamped"], false);
        assert_eq!(ran["effective"]["strengths"], json!([20, 5]));
        let executed = executed.lock().unwrap();
        match &executed[0] {
            AllowedOutput::Pattern { strengths, .. } => {
                assert_eq!(
                    strengths,
                    &vec![20, 5],
                    "the plan carries the gate's values only"
                );
            }
            other => panic!("expected a pattern plan, got {other:?}"),
        }
    }

    #[test]
    fn status_reports_both_providers() {
        let (server, ..) = unified();
        let status = status_of(&server);
        assert_eq!(status["providers"]["lovense"]["state"], "mock");
        assert_eq!(status["providers"]["buttplug"]["state"], "mock");
        assert_eq!(status["providers"]["buttplug"]["available"], true);
    }

    #[test]
    fn unified_lovense_device_routes_onto_the_legacy_wire() {
        let (server, sent) = unified_with_mock();
        arm(&server);
        let args = json!({"feature": "Vibrate", "strength": 3, "time_sec": 2, "device": "lovense:mock-toy-2"});
        let (ran, is_error) = payload(&call(&server, "lovense_function", args));
        assert!(!is_error);
        assert_eq!(ran["provider"], "lovense");
        assert_eq!(
            ran["command"]["toy"], "mock-toy-2",
            "the wire sees the raw toy id"
        );
        assert_eq!(ran["command"]["action"], "Vibrate:3");
        assert_eq!(sent.lock().unwrap().len(), 1);
    }

    // --- intiface client (#251 landing) ----------------------------

    use crate::provider_intiface::{FakeIntifacePeer, IntifaceProvider};

    /// A server with the Intiface client provider wired over the
    /// fixture peer: two fixture devices, no Intiface instance
    /// contacted. The Lovense side is the plain mock transport.
    fn intiface_server() -> (Server, FakeIntifacePeer) {
        let config = Config::from_toml_str("[intiface]\nenabled = true\n").unwrap();
        let (provider, fake) = IntifaceProvider::fixture(&config.intiface);
        let server = Server::new(config, Some(Box::new(MockTransport::new())))
            .with_intiface(Box::new(provider));
        (server, fake)
    }

    fn intiface_sent(fake: &FakeIntifacePeer) -> Vec<Value> {
        fake.sent_log().lock().unwrap().clone()
    }

    #[test]
    fn intiface_is_disabled_by_default() {
        let (server, ..) = unified();
        let (status, is_error) = payload(&call(&server, "lovense_status", json!({})));
        assert!(!is_error);
        assert_eq!(status["providers"]["intiface"]["state"], "disabled");
        assert_eq!(status["providers"]["intiface"]["available"], false);
    }

    #[test]
    fn intiface_discovery_merges_and_carries_nipple_unmapped() {
        let (server, _fake) = intiface_server();
        let (devices, is_error) = payload(&call(&server, "ache_devices", json!({})));
        assert!(!is_error);
        assert_eq!(devices["providers"]["intiface"]["count"], 2);
        let duo = devices["devices"]
            .as_array()
            .unwrap()
            .iter()
            .find(|d| d["id"] == "intiface:0")
            .expect("the intiface duo is in unified discovery")
            .clone();
        assert_eq!(duo["provider"], "intiface");
        assert_eq!(duo["capability_source"], "fixture");
        assert_eq!(duo["diagnostics"]["client_kind"], "engine");
        assert_eq!(duo["diagnostics"]["client_kind_value"], 0);
        assert_eq!(duo["diagnostics"]["url"], "ws://127.0.0.1:62346/buttplug");
        let nipple = duo["capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["feature"] == "Nipple")
            .expect("the nipple channel is carried as data")
            .clone();
        assert!(
            nipple["max"].is_null(),
            "nipple is carried unmapped: {nipple}"
        );
        let (status, _) = payload(&call(&server, "lovense_status", json!({})));
        assert_eq!(status["providers"]["intiface"]["state"], "ready");
        assert_eq!(status["providers"]["intiface"]["available"], true);
    }

    #[test]
    fn intiface_gated_function_executes_the_plan_with_the_measured_scalar() {
        let (server, fake) = intiface_server();
        // PLANTED CONTROL (b): while disarmed, the gate refuses and
        // nothing reaches the transport.
        let args =
            json!({"feature": "Vibrate", "strength": 10, "time_sec": 5, "device": "intiface:0"});
        let (error, is_error) = payload(&call(&server, "lovense_function", args.clone()));
        assert!(is_error);
        assert_eq!(error["error"]["code"], "not_armed");
        assert!(
            intiface_sent(&fake).is_empty(),
            "a disarmed command reaches nothing"
        );
        arm(&server);
        let (ran, is_error) = payload(&call(&server, "lovense_function", args));
        assert!(!is_error, "{ran}");
        assert_eq!(ran["provider"], "intiface");
        assert_eq!(ran["device"], "intiface:0");
        let messages = intiface_sent(&fake);
        assert_eq!(messages.len(), 1);
        // Unified strength 10 is 50 percent; the measured transport
        // conversion sends scalar 0.5.
        assert_eq!(
            messages[0]["ScalarCmd"]["Scalars"][0]["Scalar"]
                .as_f64()
                .unwrap(),
            0.5
        );
    }

    #[test]
    fn intiface_over_ceiling_is_refused_and_nothing_reaches_the_transport() {
        // PLANTED CONTROL (a): an over-ceiling request through this
        // provider is REFUSED with over_ceiling by the gate — the
        // transport's 0.99 cap never gets to act as a clamp.
        let (server, fake) = intiface_server();
        arm(&server);
        let args =
            json!({"feature": "Vibrate", "strength": 25, "time_sec": 5, "device": "intiface:0"});
        let (error, is_error) = payload(&call(&server, "lovense_function", args));
        assert!(is_error);
        assert_eq!(error["error"]["code"], "over_ceiling");
        assert!(
            intiface_sent(&fake).is_empty(),
            "an over-ceiling request reaches nothing"
        );
    }

    #[test]
    fn intiface_throttle_refuses_a_fast_second_command_and_stop_passes_at_once() {
        // PLANTED CONTROL (c): the measured 150 ms throttle. The
        // second command inside the window is refused at the
        // transport layer; a stop passes immediately regardless.
        let (server, fake) = intiface_server();
        arm(&server);
        let args =
            json!({"feature": "Vibrate", "strength": 10, "time_sec": 30, "device": "intiface:0"});
        let (ran, is_error) = payload(&call(&server, "lovense_function", args.clone()));
        assert!(!is_error, "{ran}");
        assert_eq!(intiface_sent(&fake).len(), 1);
        let (error, is_error) = payload(&call(&server, "lovense_function", args));
        assert!(is_error);
        assert_eq!(error["error"]["code"], "request_invalid");
        assert!(
            error["error"]["message"]
                .as_str()
                .unwrap()
                .contains("throttled"),
            "{error}"
        );
        // No second ScalarCmd ever reached the peer.
        let scalars = intiface_sent(&fake)
            .iter()
            .filter(|m| m.get("ScalarCmd").is_some())
            .count();
        assert_eq!(scalars, 1);
        // Stop is never throttled: it answers successfully at once,
        // and a StopAllDevices reaches the peer.
        let (stopped, is_error) = payload(&call(&server, "lovense_stop", json!({})));
        assert!(!is_error, "{stopped}");
        let messages = intiface_sent(&fake);
        assert!(
            messages.last().unwrap().get("StopAllDevices").is_some(),
            "the stop reached the peer: {messages:?}"
        );
    }

    #[test]
    fn intiface_nipple_is_refused_and_sends_nothing() {
        // The nipple channel has no gate vocabulary: refused, and
        // never folded into a motor modality.
        let (server, fake) = intiface_server();
        arm(&server);
        let args =
            json!({"feature": "Nipple", "strength": 10, "time_sec": 5, "device": "intiface:0"});
        let (error, is_error) = payload(&call(&server, "lovense_function", args));
        assert!(is_error, "{error}");
        assert!(intiface_sent(&fake).is_empty());
    }

    // --- adversarial (unified) ----------------------------------------

    #[test]
    fn cross_provider_refusal_parity() {
        // The merge's core safety obligation: an intent the contract
        // refuses on the Lovense path is refused, with the same code,
        // on the Buttplug path — because both go through the one gate.
        let (server, executed, ..) = unified();
        let battery: Vec<(Value, &str)> = vec![
            // (output-tool arguments, expected code while DISARMED)
            (function_args(5), "not_armed"),
        ];
        for (args, code) in &battery {
            let (legacy, _) = payload(&call(&server, "lovense_function", args.clone()));
            let mut unified_args = args.clone();
            unified_args["device"] = json!("buttplug:1");
            let (unified, _) = payload(&call(&server, "lovense_function", unified_args));
            assert_eq!(legacy["error"]["code"], *code);
            assert_eq!(unified["error"]["code"], *code, "parity for {args}");
        }
        arm(&server);
        // Armed refusals: same malformed intents, both paths.
        let denied: Vec<Value> = vec![
            json!({"feature": "Vibrate", "strength": 5, "time_sec": 0}),
            json!({"feature": "Vibrate", "strength": -1, "time_sec": 5}),
            json!({"feature": "Explode", "strength": 5, "time_sec": 5}),
            json!({"feature": "Vibrate", "strength": 5, "time_sec": 3601}),
        ];
        for args in denied {
            let (legacy, _) = payload(&call(&server, "lovense_function", args.clone()));
            let mut unified_args = args.clone();
            unified_args["device"] = json!("buttplug:1");
            let (unified, _) = payload(&call(&server, "lovense_function", unified_args));
            assert_eq!(
                legacy["error"]["code"], unified["error"]["code"],
                "refusal parity for {args}"
            );
            assert_eq!(legacy["error"]["code"], "request_invalid");
        }
        // Pattern refusals: interval floor and strength count, both paths.
        for args in [
            json!({"features": "v", "interval_ms": 100, "strengths": [5], "time_sec": 5}),
            json!({"features": "v", "interval_ms": 500, "strengths": vec![1_i64; 51], "time_sec": 5}),
        ] {
            let (legacy, _) = payload(&call(&server, "lovense_pattern", args.clone()));
            let mut unified_args = args.clone();
            unified_args["device"] = json!("buttplug:1");
            let (unified, _) = payload(&call(&server, "lovense_pattern", unified_args));
            assert_eq!(legacy["error"]["code"], "request_invalid");
            assert_eq!(unified["error"]["code"], "request_invalid");
        }
        // Ceiling parity (2026-11-29 ruling): 25 is refused with the
        // same code on both paths, and neither path executes anything.
        let (legacy, _) = payload(&call(&server, "lovense_function", function_args(25)));
        let (unified, _) = payload(&call(
            &server,
            "lovense_function",
            json!({"feature": "Vibrate", "strength": 25, "time_sec": 5, "device": "buttplug:1"}),
        ));
        assert_eq!(legacy["error"]["code"], "over_ceiling");
        assert_eq!(unified["error"]["code"], "over_ceiling");
        // Nothing in this whole battery ever executed anywhere.
        assert_eq!(executed.lock().unwrap().len(), 0);
    }

    #[test]
    fn preset_on_a_buttplug_device_is_refused_and_executes_nothing() {
        let (server, executed, ..) = unified();
        arm(&server);
        let args = json!({"name": "pulse", "time_sec": 5, "device": "buttplug:0"});
        let (error, is_error) = payload(&call(&server, "lovense_preset", args));
        assert!(is_error);
        assert_eq!(error["error"]["code"], "capability_unsupported");
        assert_eq!(error["error"]["class"], "target");
        assert!(executed.lock().unwrap().is_empty());
    }

    #[test]
    fn no_provider_available_is_typed_never_a_fake_success() {
        // Lovense: real transport, no host, no transport at all.
        // Buttplug: inert (start failure / not wired).
        let server =
            Server::new(real("", 20010), None).with_buttplug(Box::new(InertProvider::unavailable(
                ProviderId::Buttplug,
                "embedded buttplug failed to start: no bluetooth",
            )));
        let (error, is_error) = payload(&call(&server, "ache_devices", json!({})));
        assert!(is_error, "no provider could enumerate: the call must fail");
        assert_eq!(error["error"]["code"], "target_unconfigured");
        let (error, is_error) = payload(&call(
            &server,
            "ache_device",
            json!({"device": "buttplug:0"}),
        ));
        assert!(is_error);
        assert_eq!(error["error"]["code"], "provider_unavailable");
        let (error, is_error) = payload(&call(&server, "lovense_arm", json!({})));
        assert!(is_error);
        assert_eq!(error["error"]["code"], "target_unconfigured");
        let (error, is_error) = payload(&call(&server, "lovense_function", function_args(5)));
        assert!(is_error);
        assert_eq!(error["error"]["code"], "target_unconfigured");
    }

    #[test]
    fn unknown_and_malformed_device_ids_are_refused() {
        let (server, executed, ..) = unified();
        arm(&server);
        let (error, is_error) = payload(&call(
            &server,
            "ache_device",
            json!({"device": "buttplug:99"}),
        ));
        assert!(is_error);
        assert_eq!(error["error"]["code"], "device_not_found");
        let (error, is_error) = payload(&call(&server, "ache_device", json!({"device": "wat:1"})));
        assert!(is_error);
        assert_eq!(error["error"]["code"], "request_invalid");
        let args =
            json!({"feature": "Vibrate", "strength": 5, "time_sec": 5, "device": "buttplug:99"});
        let (error, is_error) = payload(&call(&server, "lovense_function", args));
        assert!(is_error);
        assert_eq!(error["error"]["code"], "device_not_found");
        assert!(
            executed.lock().unwrap().is_empty(),
            "a refused route executes nothing"
        );
    }

    #[test]
    fn stop_zeroes_both_providers_and_cancels_the_pattern() {
        let (server, _e, zeros, cancelled, _f) = unified();
        arm(&server);
        let args = json!({"features": "v", "interval_ms": 400, "strengths": [10, 10], "time_sec": 30, "device": "buttplug:1"});
        payload(&call(&server, "lovense_pattern", args));
        let (stopped, is_error) = payload(&call(&server, "lovense_stop", json!({})));
        assert!(!is_error);
        assert_eq!(stopped["stop_sent"], true);
        assert!(
            *zeros.lock().unwrap() >= 1,
            "the buttplug provider was zeroed"
        );
        assert!(
            *cancelled.lock().unwrap(),
            "the running pattern was cancelled by the zero"
        );
        assert_eq!(status_of(&server)["armed"], false);
    }

    #[test]
    fn buttplug_execute_failure_is_a_session_drop() {
        let (server, _e, _z, _c, fail) = unified();
        arm(&server);
        fail.store(true, std::sync::atomic::Ordering::SeqCst);
        let args =
            json!({"feature": "Vibrate", "strength": 5, "time_sec": 5, "device": "buttplug:0"});
        let (error, is_error) = payload(&call(&server, "lovense_function", args));
        assert!(is_error);
        assert_eq!(error["error"]["code"], "target_unreachable");
        let status = status_of(&server);
        assert_eq!(status["output_active"], false, "a drop zeroes output");
        assert_eq!(status["armed"], false, "a drop latches the master off");
        assert_eq!(status["session_health"], "degraded");
        // Nothing resumes when the provider recovers: re-arm first.
        fail.store(false, std::sync::atomic::Ordering::SeqCst);
        let args =
            json!({"feature": "Vibrate", "strength": 5, "time_sec": 5, "device": "buttplug:0"});
        let (error, is_error) = payload(&call(&server, "lovense_function", args));
        assert!(is_error);
        assert_eq!(error["error"]["code"], "not_armed");
    }

    #[test]
    fn watchdog_trip_zeroes_the_buttplug_provider_too() {
        let (server, _e, zeros, _c, _f) = unified();
        arm(&server);
        let args =
            json!({"feature": "Vibrate", "strength": 8, "time_sec": 30, "device": "buttplug:0"});
        payload(&call(&server, "lovense_function", args));
        server.lock_state().backdate_activity(6);
        let status = status_of(&server);
        assert_eq!(status["watchdog_trips"], 1);
        assert_eq!(status["armed"], false);
        assert!(
            *zeros.lock().unwrap() >= 1,
            "the trip zeroes every provider, not just the Lovense wire"
        );
    }

    #[test]
    fn stop_attempts_both_providers_even_when_one_zero_fails() {
        // The Lovense send is failing (injected drop). A stop that
        // short-circuited on that failure would leave a Buttplug
        // device running — the zero must be attempted everywhere.
        let mock = MockTransport::new();
        let fail = mock.fail_flag();
        let fake = FakeButtplug::new();
        let zeros = fake.zero_log();
        let server =
            Server::new(Config::default(), Some(Box::new(mock))).with_buttplug(Box::new(fake));
        fail.store(true, std::sync::atomic::Ordering::SeqCst);
        let (error, is_error) = payload(&call(&server, "lovense_stop", json!({})));
        assert!(is_error);
        assert_eq!(error["error"]["code"], "target_unreachable");
        assert!(
            *zeros.lock().unwrap() >= 1,
            "the buttplug provider was zeroed despite the lovense failure"
        );
        assert_eq!(status_of(&server)["armed"], false);
    }

    #[test]
    fn watchdog_zero_attempts_both_providers_when_one_fails() {
        // Same obligation on the best-effort path: the watchdog's
        // zero must reach the Buttplug provider even though the
        // Lovense zero is failing.
        let mock = MockTransport::new();
        let fail = mock.fail_flag();
        let fake = FakeButtplug::new();
        let zeros = fake.zero_log();
        let server =
            Server::new(Config::default(), Some(Box::new(mock))).with_buttplug(Box::new(fake));
        arm(&server);
        let args =
            json!({"feature": "Vibrate", "strength": 8, "time_sec": 30, "device": "buttplug:0"});
        payload(&call(&server, "lovense_function", args));
        fail.store(true, std::sync::atomic::Ordering::SeqCst);
        server.lock_state().backdate_activity(6);
        let status = status_of(&server);
        assert_eq!(status["watchdog_trips"], 1);
        assert!(
            *zeros.lock().unwrap() >= 1,
            "the trip attempted the buttplug zero despite the lovense failure"
        );
    }

    #[test]
    fn unified_route_applies_reported_lovense_caps_legacy_route_unchanged() {
        // The mock Lush reports Vibrate only. Through the unified
        // route the gate refuses Rotate against the toy's own reported
        // capabilities; through the legacy toy selector the historical
        // behavior stands (the app arbitrates, as it always has).
        let (server, sent) = unified_with_mock();
        arm(&server);
        let args = json!({"feature": "Rotate", "strength": 3, "time_sec": 2, "device": "lovense:mock-toy-1"});
        let (error, is_error) = payload(&call(&server, "lovense_function", args));
        assert!(is_error);
        assert_eq!(error["error"]["code"], "capability_unsupported");
        let args = json!({"feature": "Rotate", "strength": 3, "time_sec": 2, "toy": "mock-toy-1"});
        let (_, is_error) = payload(&call(&server, "lovense_function", args));
        assert!(!is_error, "the legacy path keeps its historical reach");
        assert_eq!(sent.lock().unwrap().len(), 1);
    }

    // --- step 4: the Server API provider (D-1451) --------------------

    use crate::provider_server_api::FakeServerApi;

    /// The wire bodies the fixture provider recorded, in order.
    fn bodies(fixture: &FakeServerApi) -> Vec<Value> {
        fixture.sent_log().lock().unwrap().clone()
    }

    /// Poll until the fixture records a body (score streams start
    /// on their own threads), bounded so a broken stream fails the
    /// test instead of hanging it.
    fn wait_for_bodies(fixture: &FakeServerApi) {
        for _ in 0..400 {
            if !bodies(fixture).is_empty() {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("the fixture recorded no body within the bound");
    }

    fn server_with_fixture_server_api() -> (Server, FakeServerApi) {
        let fixture = FakeServerApi::new();
        let server = Server::new(Config::default(), Some(Box::new(MockTransport::new())))
            .with_server_api(Box::new(fixture.clone()))
            .with_pairing(Box::new(fixture.clone()));
        (server, fixture)
    }

    #[test]
    fn serverapi_disabled_by_default_reports_typed_and_blocks_nothing_else() {
        let server = server_for(Config::default());
        let status = status_of(&server);
        assert_eq!(status["providers"]["serverapi"]["available"], false);
        assert_eq!(status["providers"]["serverapi"]["state"], "disabled");
        // Enumeration still succeeds through the other providers,
        // with the disabled provider's typed error in its own entry.
        let (devices, is_error) = payload(&call(&server, "ache_devices", json!({})));
        assert!(!is_error);
        assert_eq!(
            devices["providers"]["serverapi"]["error"]["code"],
            "provider_unavailable"
        );
        // Pairing refuses cleanly while disabled.
        let (body, is_error) = payload(&call(
            &server,
            "ache_pairing",
            json!({"action": "request_qr"}),
        ));
        assert!(is_error);
        assert_eq!(body["error"]["code"], "provider_unavailable");
    }

    #[test]
    fn serverapi_output_routes_through_the_gate_and_stop_zeroes_it() {
        let (server, fixture) = server_with_fixture_server_api();
        arm(&server);
        let (body, is_error) = payload(&call(
            &server,
            "lovense_function",
            json!({"feature": "Vibrate", "strength": 15, "time_sec": 5,
                    "device": "serverapi:fixture-lush"}),
        ));
        assert!(!is_error, "{body}");
        assert_eq!(body["provider"], "serverapi");
        assert_eq!(body["effective"]["strength"], 15);
        assert_eq!(body["gate"]["clamped"], false);
        {
            let bodies = bodies(&fixture);
            assert_eq!(bodies.len(), 1);
            assert_eq!(bodies[0]["command"], "Function");
            assert_eq!(bodies[0]["action"], "Vibrate:15");
            assert_eq!(bodies[0]["toy"], "fixture-lush");
            assert_eq!(bodies[0]["token"], "fixture-token");
            assert_eq!(bodies[0]["uid"], "fixture-uid");
        }
        let (_, is_error) = payload(&call(&server, "lovense_stop", json!({})));
        assert!(!is_error);
        let bodies = bodies(&fixture);
        assert_eq!(bodies.last().unwrap()["action"], "Stop");
    }

    #[test]
    fn serverapi_pairing_status_and_qr_come_from_the_fixture() {
        let (server, _fixture) = server_with_fixture_server_api();
        let (state, is_error) =
            payload(&call(&server, "ache_pairing", json!({"action": "status"})));
        assert!(!is_error);
        assert_eq!(state["provider"], "serverapi");
        assert_eq!(state["token_present"], true);
        assert_eq!(state["uid_present"], true);
        assert_eq!(state["paired"], true);
        assert_eq!(state["qr_issued"], false);
        let (issued, is_error) = payload(&call(
            &server,
            "ache_pairing",
            json!({"action": "request_qr"}),
        ));
        assert!(!is_error, "{issued}");
        assert_eq!(issued["qr"]["code"], "000000");
        let (state, _) = payload(&call(&server, "ache_pairing", json!({"action": "status"})));
        assert_eq!(state["qr_issued"], true);
    }

    #[test]
    fn adversarial_serverapi_output_while_disarmed_sends_nothing() {
        let (server, fixture) = server_with_fixture_server_api();
        let (body, is_error) = payload(&call(
            &server,
            "lovense_function",
            json!({"feature": "Vibrate", "strength": 5, "time_sec": 5,
                    "device": "serverapi:fixture-lush"}),
        ));
        assert!(is_error);
        assert_eq!(body["error"]["code"], "not_armed");
        assert!(bodies(&fixture).is_empty());
    }

    #[test]
    fn adversarial_serverapi_send_failure_drops_session_and_still_zeroes() {
        let (server, fixture) = server_with_fixture_server_api();
        arm(&server);
        fixture
            .fail_flag()
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let (body, is_error) = payload(&call(
            &server,
            "lovense_function",
            json!({"feature": "Vibrate", "strength": 5, "time_sec": 5,
                    "device": "serverapi:fixture-lush"}),
        ));
        assert!(is_error);
        assert_eq!(body["error"]["code"], "target_unreachable");
        // The failed command still drove the zero onto the wire:
        // the fixture recorded the function body, then the stop.
        let bodies = bodies(&fixture);
        assert_eq!(bodies.len(), 2);
        assert_eq!(bodies[1]["action"], "Stop");
        assert!(!server.lock_state().armed());
    }

    #[test]
    fn adversarial_serverapi_pairing_refuses_unknown_actions_and_fields() {
        let (server, _fixture) = server_with_fixture_server_api();
        // An unknown action is an operational refusal: there is no
        // "complete pairing" verb to smuggle a uid in through.
        let (body, is_error) = payload(&call(
            &server,
            "ache_pairing",
            json!({"action": "complete"}),
        ));
        assert!(is_error);
        assert_eq!(body["error"]["code"], "request_invalid");
        // Extra or missing fields are protocol misuse.
        for args in [json!({"action": "status", "uid": "attacker"}), json!({})] {
            let response = call(&server, "ache_pairing", args);
            assert_eq!(response["error"]["code"], INVALID_PARAMS, "{response}");
        }
    }

    #[test]
    fn serverapi_score_part_streams_and_stops_with_the_ensemble() {
        let (server, fixture) = server_with_fixture_server_api();
        arm(&server);
        let (_, is_error) = payload(&call(
            &server,
            "ache_score_start",
            json!({"parts": [{"device": "serverapi:fixture-lush",
                "segments": [{"action": "Vibrate", "level": 5, "duration": 30}]}]}),
        ));
        assert!(!is_error);
        wait_for_bodies(&fixture);
        assert_eq!(bodies(&fixture)[0]["command"], "Function");
        assert_eq!(bodies(&fixture)[0]["action"], "Vibrate:5");
        let (_, is_error) = payload(&call(&server, "lovense_stop", json!({})));
        assert!(!is_error);
        let bodies = bodies(&fixture);
        assert_eq!(bodies.last().unwrap()["action"], "Stop");
    }

    // --- the receipt pair (ai.qompass/ache-receipt) ----------------

    fn receipted_server() -> (Server, crate::receipt::ReceiptVerifyingKeys) {
        let issuer = crate::receipt::ReceiptIssuer::from_seeds(&[7u8; 32], &[9u8; 32]);
        let keys = issuer.verifying_keys().clone();
        let server = server_for(Config::default()).with_receipt_issuer(issuer);
        (server, keys)
    }

    fn receipt_of(result: &Value) -> Value {
        result["_meta"]["ai.qompass/ache-receipt"].clone()
    }

    #[test]
    fn a_negotiated_deny_carries_a_verifying_receipt() {
        let (server, keys) = receipted_server();
        // Disarmed: the gate denies not_armed, and the denial is
        // the decision the receipt attests.
        let result = server
            .dispatch_call_receipted("lovense_function", Some(function_args(5)), true)
            .expect("a result");
        assert_eq!(result["isError"], true);
        let receipt = receipt_of(&result);
        assert_eq!(receipt["decision"], "deny");
        assert_eq!(receipt["refusal"], "not_armed");
        assert_eq!(receipt["gate"], "decide");
        assert_eq!(receipt["tool"], "lovense_function");
        assert_eq!(receipt["armed"], false);
        assert_eq!(receipt["authorised"], Value::Null);
        assert!(crate::receipt::verify_receipt(&receipt, &keys));
    }

    #[test]
    fn a_negotiated_allow_receipt_names_the_values_actually_sent() {
        let (server, keys) = receipted_server();
        arm(&server);
        let result = server
            .dispatch_call_receipted("lovense_function", Some(function_args(5)), true)
            .expect("a result");
        assert_eq!(result["isError"], false);
        let receipt = receipt_of(&result);
        assert_eq!(receipt["decision"], "allow");
        assert_eq!(receipt["armed"], true);
        // The authorised values are the call's own effective values.
        let text = result["content"][0]["text"].as_str().unwrap();
        let sent: Value = serde_json::from_str(text).unwrap();
        assert_eq!(receipt["authorised"], sent["effective"]);
        assert!(crate::receipt::verify_receipt(&receipt, &keys));
    }

    #[test]
    fn an_over_ceiling_deny_receipt_attests_the_refusal_only() {
        let (server, keys) = receipted_server();
        arm(&server);
        let result = server
            .dispatch_call_receipted("lovense_function", Some(function_args(25)), true)
            .expect("a result");
        assert_eq!(result["isError"], true);
        let receipt = receipt_of(&result);
        assert_eq!(receipt["decision"], "deny");
        assert_eq!(receipt["refusal"], "over_ceiling");
        assert_eq!(receipt["authorised"], Value::Null);
        assert!(crate::receipt::verify_receipt(&receipt, &keys));
    }

    #[test]
    fn arm_carries_its_own_receipt() {
        let (server, keys) = receipted_server();
        let result = server
            .dispatch_call_receipted("lovense_arm", Some(json!({})), true)
            .expect("a result");
        let receipt = receipt_of(&result);
        assert_eq!(receipt["decision"], "allow");
        assert_eq!(receipt["gate"], "arm");
        assert_eq!(receipt["tool"], "lovense_arm");
        assert_eq!(receipt["authorised"], json!({ "armed": true }));
        assert!(crate::receipt::verify_receipt(&receipt, &keys));
    }

    #[test]
    fn without_negotiation_the_outcome_is_byte_identical() {
        let (server, _) = receipted_server();
        arm(&server);
        let plain = server
            .dispatch_call("lovense_function", Some(function_args(5)))
            .expect("a result");
        let unnegotiated = server
            .dispatch_call_receipted("lovense_function", Some(function_args(5)), false)
            .expect("a result");
        assert_eq!(plain, unnegotiated);
        assert!(plain.get("_meta").is_none());
    }

    #[test]
    fn without_a_signer_negotiation_changes_nothing() {
        let server = server_for(Config::default());
        arm(&server);
        let result = server
            .dispatch_call_receipted("lovense_function", Some(function_args(5)), true)
            .expect("a result");
        assert!(result.get("_meta").is_none());
    }

    #[test]
    fn a_refusal_before_the_gate_carries_no_receipt() {
        let (server, _) = receipted_server();
        arm(&server);
        // An unknown session is refused at resolution, before any
        // gate decision: no receipt is fabricated for it.
        let result = server
            .dispatch_call_receipted("ache_program_run", Some(json!({ "session": "nope" })), true)
            .expect("a result");
        assert_eq!(result["isError"], true);
        assert!(result.get("_meta").is_none(), "no decision, no receipt");
    }
}

// ---------------------------------------------------------------------
// AC-2 — "Stop is immediate and never gated" (plan ache.md, AC-2).
//
// The battery below closes the state enumeration for the stop
// guarantee. The pre-existing tests already proved several states
// (gate-level allow in decide.rs, idempotent stop, mid-pattern stop
// latency, watchdog expiry, session drop, shutdown, cross-provider
// zero); this module adds the states that battery did not name:
//
//   * a single stop matrix over every idle/active session state,
//     each with the same oracle: the wire zero is present BEFORE the
//     stop call answers (synchronous), the call lands inside the
//     estate's 1 s CI-safe immediacy bound, the master latches off,
//     a second stop is equally available, and no output can follow
//     without a fresh explicit arm;
//   * heartbeat HEALTHY (inside the watchdog window): output is
//     not zeroed early, and stop is still the next wire command;
//   * heartbeat LOST, both ways it can be observed: the watchdog
//     timer path zeroes with no further request at all, and a stop
//     that is itself the first call after the loss is not swallowed
//     by the watchdog trip that dispatch performs first;
//   * stop after a session drop (degraded session): degradation
//     does not gate stop;
//   * stop with no target configured at all: a local zero, reported
//     honestly as `stop_sent: false`, never a refusal;
//   * the gate-level matrix completed to all four armed x target
//     combinations (the pre-existing test covered three);
//   * unified (Buttplug fixture) sessions: stop from an active
//     function and from an active pattern, with pattern cancel.
//
// Everything here is silent and hardware-free: the Lovense side is
// the mock transport's recorded wire log and the Buttplug side is
// the fixture provider. No real device is contacted, nothing is
// actuated, and no sound is produced. The stop/gate semantics under
// test are NOT changed by this module — it only observes them.
#[cfg(test)]
mod ac2_stop_tests {
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use serde_json::{Value, json};

    use super::Server;
    use crate::config::{Config, TransportKind};
    use crate::decide::{Decision, GateSnapshot, OutputIntent, decide};
    use crate::provider::FakeButtplug;
    use crate::transport::{MockTransport, from_config};

    /// The immediacy bound the pre-existing mid-pattern stop test
    /// established (1 s, CI-safe). AC-2 holds every state to it.
    const STOP_BOUND: Duration = Duration::from_secs(1);

    fn call(server: &Server, name: &str, arguments: Value) -> Value {
        match server.dispatch_call(name, Some(arguments)) {
            Ok(result) => json!({"jsonrpc": "2.0", "id": 7, "result": result}),
            Err((code, message)) => {
                json!({"jsonrpc": "2.0", "id": 7, "error": {"code": code, "message": message}})
            }
        }
    }

    fn payload(response: &Value) -> (Value, bool) {
        let result = &response["result"];
        let text = result["content"][0]["text"].as_str().expect("text content");
        (
            serde_json::from_str(text).unwrap(),
            result["isError"].as_bool().unwrap(),
        )
    }

    fn status_of(server: &Server) -> Value {
        payload(&call(server, "lovense_status", json!({}))).0
    }

    fn arm(server: &Server) {
        let (_, is_error) = payload(&call(server, "lovense_arm", json!({})));
        assert!(!is_error, "arm must succeed here");
    }

    fn function_args(strength: i64) -> Value {
        json!({"feature": "Vibrate", "strength": strength, "time_sec": 30})
    }

    fn mock_server() -> (Server, Arc<Mutex<Vec<Value>>>) {
        let mock = MockTransport::new();
        let sent = mock.sent_log();
        (Server::new(Config::default(), Some(Box::new(mock))), sent)
    }

    /// The AC-2 oracle, applied identically from every state: stop
    /// answers successfully inside the bound, the wire zero is
    /// already recorded when it answers (synchronous — not queued,
    /// not deferred), the state is zeroed and latched off, a repeat
    /// stop is just as available, and output afterwards is denied
    /// `not_armed` and sends nothing.
    fn assert_stop_zeroes(
        server: &Server,
        sent: &Arc<Mutex<Vec<Value>>>,
        wire_before: usize,
        state: &str,
    ) {
        assert_eq!(
            sent.lock().unwrap().len(),
            wire_before,
            "{state}: wire count before stop"
        );
        let started = Instant::now();
        let (stopped, is_error) = payload(&call(server, "lovense_stop", json!({})));
        let elapsed = started.elapsed();
        assert!(!is_error, "{state}: stop must never be refused");
        assert_eq!(stopped["stop_sent"], true, "{state}: a zero was sent");
        assert_eq!(stopped["armed"], false, "{state}: stop result latches off");
        assert_eq!(stopped["output_active"], false, "{state}");
        assert!(
            elapsed < STOP_BOUND,
            "{state}: stop immediacy bound exceeded: {elapsed:?}"
        );
        {
            let sent = sent.lock().unwrap();
            assert_eq!(
                sent.len(),
                wire_before + 1,
                "{state}: the zero is on the wire before stop answers"
            );
            assert_eq!(sent[wire_before]["command"], "Function", "{state}");
            assert_eq!(sent[wire_before]["action"], "Stop", "{state}");
            assert_eq!(sent[wire_before]["timeSec"], 0, "{state}");
        }
        let status = status_of(server);
        assert_eq!(
            status["armed"], false,
            "{state}: stop latches the master off"
        );
        assert_eq!(status["output_active"], false, "{state}");

        // Idempotent from the zeroed state too, on the same terms.
        let (stopped, is_error) = payload(&call(server, "lovense_stop", json!({})));
        assert!(!is_error, "{state}: a repeat stop must never be refused");
        assert_eq!(stopped["stop_sent"], true, "{state}");
        assert_eq!(sent.lock().unwrap().len(), wire_before + 2, "{state}");

        // Nothing resumes and nothing is queued behind the stop:
        // output without a fresh explicit arm is denied and silent.
        let (error, is_error) = payload(&call(server, "lovense_function", function_args(5)));
        assert!(is_error, "{state}");
        assert_eq!(error["error"]["code"], "not_armed", "{state}");
        assert_eq!(
            sent.lock().unwrap().len(),
            wire_before + 2,
            "{state}: a denied call sends nothing"
        );
    }

    // --- the state matrix -------------------------------------------

    #[test]
    fn ac2_stop_matrix_from_every_idle_and_active_state() {
        // Idle, never armed.
        let (server, sent) = mock_server();
        assert_stop_zeroes(&server, &sent, 0, "idle, never armed");

        // Idle, armed, no output started.
        let (server, sent) = mock_server();
        arm(&server);
        assert_stop_zeroes(&server, &sent, 0, "idle, armed");

        // Active function, heartbeat healthy (just started).
        let (server, sent) = mock_server();
        arm(&server);
        payload(&call(&server, "lovense_function", function_args(9)));
        assert_eq!(status_of(&server)["output_active"], true);
        assert_stop_zeroes(&server, &sent, 1, "active function");

        // Active preset.
        let (server, sent) = mock_server();
        arm(&server);
        payload(&call(
            &server,
            "lovense_preset",
            json!({"name": "pulse", "time_sec": 30}),
        ));
        assert_eq!(status_of(&server)["output_active"], true);
        assert_stop_zeroes(&server, &sent, 1, "active preset");

        // Mid-pattern: a 30 s pattern whose output is still active
        // when stop arrives.
        let (server, sent) = mock_server();
        arm(&server);
        payload(&call(
            &server,
            "lovense_pattern",
            json!({"features": "v", "interval_ms": 400, "strengths": [10, 10], "time_sec": 30}),
        ));
        assert_eq!(status_of(&server)["output_active"], true);
        assert_stop_zeroes(&server, &sent, 1, "mid-pattern");

        // Already disarmed (disarm sent its own zero): an explicit
        // stop afterwards is still available and still sends.
        let (server, sent) = mock_server();
        arm(&server);
        payload(&call(&server, "lovense_function", function_args(9)));
        payload(&call(&server, "lovense_disarm", json!({})));
        assert_stop_zeroes(&server, &sent, 2, "after disarm");
    }

    #[test]
    fn ac2_gate_allows_stop_in_all_four_state_combinations() {
        // decide.rs covered three of the four armed x target
        // combinations; the armed-without-a-target corner completes
        // the gate matrix, at both ceiling edges.
        for armed in [false, true] {
            for target_configured in [false, true] {
                for ceiling in [0, 20] {
                    let snapshot = GateSnapshot {
                        armed,
                        target_configured,
                        ceiling,
                    };
                    let Decision::Allow { body, .. } = decide(&snapshot, &OutputIntent::Stop)
                    else {
                        panic!(
                            "stop denied for armed={armed} target={target_configured} \
                             ceiling={ceiling}"
                        );
                    };
                    assert_eq!(body["action"], "Stop");
                    assert_eq!(body["timeSec"], 0);
                }
            }
        }
    }

    // --- heartbeat states ---------------------------------------------

    #[test]
    fn ac2_heartbeat_healthy_keeps_output_and_stop_is_next() {
        let (server, sent) = mock_server();
        arm(&server);
        payload(&call(&server, "lovense_function", function_args(8)));
        // Inside the 5 s window: no trip, output survives.
        server.lock_state().backdate_activity(4);
        let status = status_of(&server);
        assert_eq!(status["watchdog_trips"], 0);
        assert_eq!(
            status["output_active"], true,
            "a healthy heartbeat must not zero early"
        );
        assert_eq!(sent.lock().unwrap().len(), 1, "no zero was sent early");
        // A fresh sign of life, then stop on the usual terms.
        server.lock_state().note_activity();
        assert_stop_zeroes(&server, &sent, 1, "heartbeat healthy");
    }

    #[test]
    fn ac2_heartbeat_loss_zeroes_with_no_further_call_then_stop_still_works() {
        // The timer path (service.rs polls `trip_watchdog`): silence
        // alone stops the device — heartbeat loss MUST stop it, with
        // no tool call involved.
        let (server, sent) = mock_server();
        arm(&server);
        payload(&call(&server, "lovense_function", function_args(8)));
        server.lock_state().backdate_activity(6);
        assert!(
            server.trip_watchdog(),
            "the watchdog must trip on heartbeat loss"
        );
        {
            let sent = sent.lock().unwrap();
            assert_eq!(sent.len(), 2);
            assert_eq!(
                sent[1]["action"], "Stop",
                "heartbeat loss sends the wire zero"
            );
        }
        let status = status_of(&server);
        assert_eq!(status["watchdog_trips"], 1);
        assert_eq!(status["output_active"], false);
        assert_eq!(status["armed"], false);
        // And after the trip, an explicit stop is still available.
        assert_stop_zeroes(&server, &sent, 2, "after watchdog trip");
        assert_eq!(
            status_of(&server)["watchdog_trips"],
            1,
            "stop does not re-trip"
        );
    }

    #[test]
    fn ac2_stop_as_first_call_after_heartbeat_loss_is_not_swallowed() {
        // Dispatch trips an expired watchdog BEFORE routing any
        // call. When that call is itself lovense_stop, the trip must
        // not consume or replace it: the trip's best-effort zero and
        // the stop's own synchronous zero both land, in that order,
        // and stop answers as a success.
        let (server, sent) = mock_server();
        arm(&server);
        payload(&call(&server, "lovense_function", function_args(8)));
        server.lock_state().backdate_activity(6);
        let started = Instant::now();
        let (stopped, is_error) = payload(&call(&server, "lovense_stop", json!({})));
        assert!(started.elapsed() < STOP_BOUND);
        assert!(!is_error, "stop after heartbeat loss must not be refused");
        assert_eq!(stopped["stop_sent"], true);
        {
            let sent = sent.lock().unwrap();
            assert_eq!(sent.len(), 3, "function, watchdog zero, stop zero");
            assert_eq!(sent[1]["action"], "Stop");
            assert_eq!(sent[2]["action"], "Stop");
        }
        let status = status_of(&server);
        assert_eq!(status["watchdog_trips"], 1);
        assert_eq!(status["armed"], false);
        assert_eq!(status["output_active"], false);
    }

    // --- degraded and unconfigured states ------------------------------

    #[test]
    fn ac2_stop_after_session_drop_is_not_gated_by_degradation() {
        let mock = MockTransport::new();
        let sent = mock.sent_log();
        let fail = mock.fail_flag();
        let server = Server::new(Config::default(), Some(Box::new(mock)));
        arm(&server);
        fail.store(true, std::sync::atomic::Ordering::SeqCst);
        let args =
            json!({"features": "v", "interval_ms": 400, "strengths": [10, 10], "time_sec": 30});
        let (error, is_error) = payload(&call(&server, "lovense_pattern", args));
        assert!(is_error);
        assert_eq!(error["error"]["code"], "target_unreachable");
        // The transport recovers; the session stays degraded. A
        // degraded session is exactly when a caller reaches for
        // stop — degradation must not gate it.
        fail.store(false, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(status_of(&server)["session_health"], "degraded");
        assert_stop_zeroes(&server, &sent, 2, "after session drop (degraded)");
        assert_eq!(
            status_of(&server)["session_health"],
            "degraded",
            "stop works in a degraded session; it does not silently heal it"
        );
    }

    #[test]
    fn ac2_stop_with_no_target_is_a_local_zero_not_a_refusal() {
        // Real transport, no host: nothing can reach any wire. Arm
        // is refused (no target), but stop is not gated on a target
        // existing — it zeroes locally, reports honestly that no
        // zero could be sent, and succeeds.
        let config = Config {
            transport: TransportKind::Real,
            host: String::new(),
            ..Config::default()
        };
        let transport = from_config(&config);
        assert!(transport.is_none(), "no host means no transport");
        let server = Server::new(config, transport);
        let (error, is_error) = payload(&call(&server, "lovense_arm", json!({})));
        assert!(is_error);
        assert_eq!(error["error"]["code"], "target_unconfigured");
        let started = Instant::now();
        let (stopped, is_error) = payload(&call(&server, "lovense_stop", json!({})));
        assert!(started.elapsed() < STOP_BOUND);
        assert!(!is_error, "stop with no target must not be refused");
        assert_eq!(
            stopped["stop_sent"], false,
            "no target: nothing could be sent"
        );
        assert_eq!(stopped["armed"], false);
        assert_eq!(stopped["output_active"], false);
        let status = status_of(&server);
        assert_eq!(status["armed"], false);
        assert_eq!(status["output_active"], false);
    }

    // --- unified provider states ----------------------------------------

    #[test]
    fn ac2_stop_zeroes_a_unified_buttplug_function_session() {
        let mock = MockTransport::new();
        let sent = mock.sent_log();
        let fake = FakeButtplug::new();
        let zeros = fake.zero_log();
        let server =
            Server::new(Config::default(), Some(Box::new(mock))).with_buttplug(Box::new(fake));
        arm(&server);
        let args =
            json!({"feature": "Vibrate", "strength": 8, "time_sec": 30, "device": "buttplug:0"});
        let (_, is_error) = payload(&call(&server, "lovense_function", args));
        assert!(!is_error);
        assert_eq!(*zeros.lock().unwrap(), 0, "no zero before stop");
        // The Lovense half of the oracle still applies (stop zeroes
        // BOTH providers synchronously); the Buttplug half is the
        // zero count.
        assert_stop_zeroes(&server, &sent, 0, "unified buttplug function");
        assert!(
            *zeros.lock().unwrap() >= 1,
            "the buttplug provider was zeroed by stop"
        );
    }

    #[test]
    fn ac2_stop_cancels_a_unified_buttplug_pattern() {
        let fake = FakeButtplug::new();
        let zeros = fake.zero_log();
        let cancelled = fake.pattern_cancelled_flag();
        let server = Server::new(Config::default(), Some(Box::new(MockTransport::new())))
            .with_buttplug(Box::new(fake));
        arm(&server);
        let args = json!({
            "features": "v", "interval_ms": 400, "strengths": [10, 10],
            "time_sec": 30, "device": "buttplug:0"
        });
        let (_, is_error) = payload(&call(&server, "lovense_pattern", args));
        assert!(!is_error);
        assert!(!*cancelled.lock().unwrap(), "the pattern is still running");
        let (stopped, is_error) = payload(&call(&server, "lovense_stop", json!({})));
        assert!(!is_error);
        assert_eq!(stopped["stop_sent"], true);
        assert!(*zeros.lock().unwrap() >= 1, "the provider was zeroed");
        assert!(
            *cancelled.lock().unwrap(),
            "stop cancels the running pattern, it does not let it play out"
        );
        assert_eq!(status_of(&server)["output_active"], false);
        assert_eq!(status_of(&server)["armed"], false);
    }
}

#[cfg(test)]
mod score_tests {
    use super::*;
    use crate::decide::{GateSnapshot, ScoreSegment, TargetCaps};
    use crate::provider::{Capability, ProviderProbe, bind_capabilities};
    use crate::transport::MockTransport;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Instant;

    #[derive(Clone)]
    struct Quartet {
        log: Arc<Mutex<Vec<AllowedOutput>>>,
        fail: Arc<AtomicBool>,
    }
    impl Quartet {
        fn new() -> Self {
            Self {
                log: Arc::default(),
                fail: Arc::default(),
            }
        }
    }
    fn devices() -> Vec<Device> {
        [
            ("Lush 4", "Vibrate"),
            ("Domi 2", "Vibrate"),
            ("Flexer", "Rotate"),
            ("Nora", "Rotate"),
        ]
        .iter()
        .map(|(name, action)| {
            let mut capabilities = vec![Capability {
                feature: action.to_string(),
                max: Some(20),
                native: action.to_string(),
                steps: None,
            }];
            bind_capabilities(&format!("Lovense {name}"), &mut capabilities);
            Device {
                id: format!("buttplug:{name}"),
                provider: ProviderId::Buttplug,
                name: name.to_string(),
                kind: Some(format!("Lovense {name}")),
                battery: None,
                capabilities,
                capability_source: "fixture",
                class_marks: Vec::new(),
                diagnostics: None,
            }
        })
        .collect()
    }
    impl DeviceProvider for Quartet {
        fn probe(&self) -> ProviderProbe {
            ProviderProbe {
                provider: ProviderId::Buttplug,
                state: "mock",
                available: true,
                note: "quartet fixture".into(),
            }
        }
        fn discover(&self) -> Result<Vec<Device>, AcheError> {
            Ok(devices())
        }
        fn execute(&self, plan: &AllowedOutput) -> Result<(), AcheError> {
            if self.fail.load(Ordering::SeqCst) {
                return Err(AcheError::new(
                    ErrorCode::TargetUnreachable,
                    "fixture disconnected",
                ));
            }
            self.log.lock().unwrap().push(plan.clone());
            Ok(())
        }
        fn zero(&self) -> Result<bool, AcheError> {
            let mut log = self.log.lock().unwrap();
            for device in devices() {
                log.push(AllowedOutput::Function {
                    feature: "Vibrate".into(),
                    strength: 0,
                    time_ms: 1_000,
                    toy: device.id,
                    clamped: false,
                });
            }
            Ok(true)
        }
    }
    fn parts(duration: i64) -> Vec<ScorePart> {
        devices()
            .iter()
            .zip(["Vibrate", "Vibrate", "Fingering", "Rotate"])
            .enumerate()
            .map(|(i, (device, action))| ScorePart {
                device: device.id.clone(),
                segments: vec![ScoreSegment {
                    action: action.into(),
                    level: (i + 1) as i64 * 4,
                    duration,
                }],
            })
            .collect()
    }
    fn targets() -> Vec<(String, String, TargetCaps)> {
        devices()
            .into_iter()
            .map(|d| (d.id.clone(), d.id.clone(), d.caps()))
            .collect()
    }
    fn snapshot(armed: bool, ceiling: u8) -> GateSnapshot {
        GateSnapshot {
            armed,
            ceiling,
            target_configured: true,
        }
    }
    fn setup() -> (Server, Quartet, Arc<Mutex<Vec<Value>>>) {
        let mock = MockTransport::new();
        let sent = mock.sent_log();
        let fixture = Quartet::new();
        let server = Server::new(Config::default(), Some(Box::new(mock)))
            .with_buttplug(Box::new(fixture.clone()));
        server.arm(&json!({}), &mut None).unwrap();
        (server, fixture, sent)
    }
    fn wait_for(predicate: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(3);
        while !predicate() {
            assert!(
                Instant::now() < deadline,
                "timed out waiting for score worker"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    fn nonzero(log: &[AllowedOutput]) -> usize {
        log.iter()
            .filter(|p| matches!(p, AllowedOutput::Function { strength: 1.., .. }))
            .count()
    }
    fn assert_zeroed(fixture: &Quartet) {
        let log = fixture.log.lock().unwrap();
        for d in devices() {
            let last = log
                .iter()
                .rev()
                .find(|p| matches!(p, AllowedOutput::Function {toy, ..} if toy == &d.id))
                .unwrap();
            assert!(
                matches!(last, AllowedOutput::Function { strength: 0, .. }),
                "{} not zeroed",
                d.id
            );
        }
    }
    // Validation (10): the intended behavior and the existing-command boundary.
    #[test]
    fn validation_quartet_plans_differentiated_reported_actions() {
        let plan = decide_score(&snapshot(true, 20), &parts(2), &targets()).unwrap();
        assert_eq!(plan.len(), 4);
        for (part, expected) in plan.iter().zip([4, 8, 12, 16]) {
            assert!(
                matches!(part.segments[0], AllowedOutput::Function {strength, ..} if strength == expected)
            );
        }
        assert!(
            matches!(&plan[2].segments[0], AllowedOutput::Function {feature, ..} if feature == "Fingering")
        );
    }
    #[test]
    fn validation_ceiling_refuses_the_whole_score() {
        // Ceiling 6 against part levels 4/8/12/16: the over-ceiling
        // segments refuse the score atomically (Owner ruling
        // 2026-11-29) — no part is planned at a clamped strength.
        let error = decide_score(&snapshot(true, 6), &parts(1), &targets()).unwrap_err();
        assert!(format!("{error:?}").contains("OverCeiling"), "{error:?}");
        // Control: at a ceiling of 20 every part plans at its asked level.
        let plan = decide_score(&snapshot(true, 20), &parts(1), &targets()).unwrap();
        for (part, expected) in plan.iter().zip([4, 8, 12, 16]) {
            assert!(
                matches!(part.segments[0], AllowedOutput::Function {strength, ..} if strength == expected)
            );
        }
    }
    #[test]
    fn validation_one_part_matches_single_command_and_wire() {
        let (server, fixture, _) = setup();
        let part = parts(2).remove(0);
        let intent = OutputIntent::Function(FunctionIntent {
            feature: "Vibrate".into(),
            strength: 4,
            time_ms: 2_000,
            toy: Some(part.device.clone()),
        });
        let expected = decide_plan(&server.snapshot(), &intent, &devices()[0].caps()).unwrap();
        server.start_score(&[part]).unwrap();
        wait_for(|| !fixture.log.lock().unwrap().is_empty());
        assert_eq!(fixture.log.lock().unwrap()[0], expected);
        let lovense_parts = [ScorePart {
            device: "lovense:mock-toy-1".into(),
            segments: vec![ScoreSegment {
                action: "Vibrate".into(),
                level: 4,
                duration: 2,
            }],
        }];
        let plan = decide_score(
            &snapshot(true, 20),
            &lovense_parts,
            &[(
                "lovense:mock-toy-1".into(),
                "mock-toy-1".into(),
                devices()[0].caps(),
            )],
        )
        .unwrap();
        let single = decide_plan(
            &snapshot(true, 20),
            &OutputIntent::Function(FunctionIntent {
                feature: "Vibrate".into(),
                strength: 4,
                time_ms: 2_000,
                toy: Some("mock-toy-1".into()),
            }),
            &devices()[0].caps(),
        )
        .unwrap();
        assert_eq!(lovense_wire(&plan[0].segments[0]), lovense_wire(&single));
        server.stop().unwrap();
    }
    #[test]
    fn validation_concurrent_streams_interleave_before_any_part_finishes() {
        let (server, fixture, _) = setup();
        let mut score = parts(1);
        for part in &mut score {
            part.segments.push(part.segments[0].clone());
        }
        server.start_score(&score).unwrap();
        wait_for(|| nonzero(&fixture.log.lock().unwrap()) >= 4);
        {
            let log = fixture.log.lock().unwrap();
            let ids: std::collections::HashSet<_> = log[..4]
                .iter()
                .map(|p| match p {
                    AllowedOutput::Function { toy, .. } => toy.clone(),
                    _ => unreachable!(),
                })
                .collect();
            assert_eq!(
                ids.len(),
                4,
                "all first segments precede any second segment"
            );
        }
        wait_for(|| nonzero(&fixture.log.lock().unwrap()) >= 8);
        server.stop().unwrap();
        assert_zeroed(&fixture);
    }
    #[test]
    fn validation_completion_zeroes_and_reports_idle() {
        let (server, fixture, _) = setup();
        server.start_score(&parts(1)).unwrap();
        wait_for(|| !server.output_active());
        assert_zeroed(&fixture);
        assert_eq!(server.status()["score_running"], false);
    }
    #[test]
    fn validation_stop_zeroes_every_device_before_return() {
        let (server, fixture, sent) = setup();
        server.start_score(&parts(30)).unwrap();
        wait_for(|| nonzero(&fixture.log.lock().unwrap()) == 4);
        server.stop().unwrap();
        assert_zeroed(&fixture);
        assert_eq!(sent.lock().unwrap().last().unwrap()["action"], "Stop");
        assert!(!server.lock_state().armed());
        assert!(!server.score_running());
    }
    #[test]
    fn validation_healthy_heartbeat_preserves_ensemble() {
        let (server, fixture, _) = setup();
        server.start_score(&parts(30)).unwrap();
        wait_for(|| nonzero(&fixture.log.lock().unwrap()) == 4);
        server.lock_state().backdate_activity(4);
        assert!(!server.trip_watchdog());
        assert!(server.score_running());
        server.stop().unwrap();
    }
    #[test]
    fn validation_tool_refuses_an_over_ceiling_plan() {
        let (mut server, fixture, _) = setup();
        server.config.intensity_ceiling = 2;
        // Level 12 against a ceiling of 2: since the 2026-11-29 ruling
        // the score is refused, never planned at a clamped strength.
        let result = server.dispatch_call("ache_score_start", Some(json!({"parts": [
            {"device": "buttplug:Flexer", "segments": [{"action": "Fingering", "level": 12, "duration": 1}]}]}))).unwrap();
        assert_eq!(result["isError"], true);
        let body: Value =
            serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap();
        assert!(
            body["error"]["message"]
                .as_str()
                .unwrap()
                .contains("OverCeiling"),
            "{body}"
        );
        assert!(!server.score_running(), "a refused score never starts");
        // 1.4.0: the four ache_program_* tools append after the twelve;
        // ache_program_from_hits appends as the seventeenth.
        assert_eq!(TOOL_NAMES.len(), 17);
        server.stop().unwrap();
        assert_zeroed(&fixture);
    }
    // Adversarial (10): no partial starts, no stale output after a latch.
    #[test]
    fn adversarial_bad_parts_refuse_all_and_send_nothing_on_both_routes() {
        let (server, fixture, sent) = setup();
        let mut score = parts(1);
        score[2].segments[0].action = "Heating".into();
        score[3].segments[0].action = "Fingering".into();
        let error = server.start_score(&score).unwrap_err();
        let message = format!("{error:?}");
        for name in ["Flexer", "Nora", "Heating", "Fingering"] {
            assert!(message.contains(name), "{message}");
        }
        assert!(fixture.log.lock().unwrap().is_empty());
        assert!(sent.lock().unwrap().is_empty());
        assert!(!server.output_active());
    }
    #[test]
    fn adversarial_disarmed_refuses_every_part_without_send() {
        let (server, fixture, sent) = setup();
        server.lock_state().zero_and_disarm("test");
        let error = server.start_score(&parts(1)).unwrap_err();
        assert!(
            error.to_json().to_string().contains("NotArmed")
                || error.to_json().to_string().contains("not_armed")
        );
        assert!(fixture.log.lock().unwrap().is_empty());
        assert!(sent.lock().unwrap().is_empty());
    }
    #[test]
    fn adversarial_bounds_unknown_devices_and_reduced_capabilities() {
        let mut cases = vec![vec![], parts(0), parts(3601), parts(i64::MAX)];
        let mut unknown = parts(1);
        unknown[0].device = "buttplug:missing".into();
        cases.push(unknown);
        let mut negative = parts(1);
        negative[0].segments[0].level = -1;
        cases.push(negative);
        let mut reduced = parts(1);
        reduced[0].segments[0].action = "Oscillate".into();
        cases.push(reduced);
        let mut empty = parts(1);
        empty[0].segments.clear();
        cases.push(empty);
        for case in cases {
            assert!(decide_score(&snapshot(true, 20), &case, &targets()).is_err());
        }
    }
    #[test]
    fn adversarial_duplicate_and_conflicting_output_refused() {
        let (server, fixture, _) = setup();
        let mut score = parts(1);
        score.push(score[0].clone());
        assert!(server.start_score(&score).is_err());
        assert!(fixture.log.lock().unwrap().is_empty());
        server.start_score(&parts(30)).unwrap();
        assert!(server.start_score(&parts(1)).is_err());
        assert!(
            server
                .run_output(
                    OutputIntent::Function(FunctionIntent {
                        feature: "Vibrate".into(),
                        strength: 2,
                        time_ms: 1_000,
                        toy: None
                    }),
                    None,
                    "lovense_function",
                    &json!({}),
                    &mut None
                )
                .is_err()
        );
        server.stop().unwrap();
    }
    #[test]
    fn adversarial_watchdog_cancels_whole_ensemble_and_no_resume() {
        let (server, fixture, _) = setup();
        server.start_score(&parts(30)).unwrap();
        wait_for(|| nonzero(&fixture.log.lock().unwrap()) == 4);
        server.lock_state().backdate_activity(6);
        assert!(server.trip_watchdog());
        assert_zeroed(&fixture);
        assert!(!server.score_running());
        assert!(server.start_score(&parts(1)).is_err());
    }
    #[test]
    fn adversarial_disconnect_reconnect_never_resumes_score() {
        let (server, fixture, _) = setup();
        fixture.fail.store(true, Ordering::SeqCst);
        server.start_score(&parts(1)).unwrap();
        wait_for(|| !server.output_active());
        fixture.fail.store(false, Ordering::SeqCst);
        let before = nonzero(&fixture.log.lock().unwrap());
        assert!(server.start_score(&parts(1)).is_err());
        std::thread::sleep(Duration::from_millis(30));
        assert_eq!(nonzero(&fixture.log.lock().unwrap()), before);
        assert_zeroed(&fixture);
    }
    #[test]
    fn adversarial_stop_then_rearm_does_not_revive_waiting_streams() {
        let (server, fixture, _) = setup();
        let mut score = parts(1);
        for part in &mut score {
            part.segments.push(part.segments[0].clone());
        }
        server.start_score(&score).unwrap();
        wait_for(|| nonzero(&fixture.log.lock().unwrap()) == 4);
        server.stop().unwrap();
        let before = fixture.log.lock().unwrap().len();
        server.arm(&json!({}), &mut None).unwrap();
        std::thread::sleep(Duration::from_millis(1100));
        assert_eq!(fixture.log.lock().unwrap().len(), before);
        assert_zeroed(&fixture);
    }
    #[test]
    fn adversarial_malformed_score_rejects_unknown_fields_without_send() {
        let (server, fixture, sent) = setup();
        for args in [
            json!({"parts": null}),
            json!({"parts": [], "override": true}),
            json!({"parts": [{"device": "buttplug:Lush 4", "segments": [{"action": "Vibrate", "level": 1, "duration": 1, "override": true}]}]}),
        ] {
            assert!(
                server
                    .dispatch_call("ache_score_start", Some(args))
                    .is_err()
            );
        }
        assert!(fixture.log.lock().unwrap().is_empty());
        assert!(sent.lock().unwrap().is_empty());
    }
    #[test]
    fn validation_mixed_providers_start_and_stop_together() {
        let (server, fixture, sent) = setup();
        let mut score = parts(30);
        score.push(ScorePart {
            device: "lovense:mock-toy-1".into(),
            segments: vec![ScoreSegment {
                action: "Vibrate".into(),
                level: 7,
                duration: 30,
            }],
        });
        server.start_score(&score).unwrap();
        wait_for(|| nonzero(&fixture.log.lock().unwrap()) == 4 && sent.lock().unwrap().len() == 1);
        assert_eq!(sent.lock().unwrap()[0]["toy"], "mock-toy-1");
        server.stop().unwrap();
        assert_zeroed(&fixture);
        assert_eq!(sent.lock().unwrap().last().unwrap()["action"], "Stop");
    }
    #[test]
    fn validation_action_transition_zeroes_previous_action() {
        let (server, fixture, _) = setup();
        let score = [ScorePart {
            device: "buttplug:Flexer".into(),
            segments: vec![
                ScoreSegment {
                    action: "Fingering".into(),
                    level: 9,
                    duration: 1,
                },
                ScoreSegment {
                    action: "Rotate".into(),
                    level: 3,
                    duration: 1,
                },
            ],
        }];
        server.start_score(&score).unwrap();
        wait_for(|| nonzero(&fixture.log.lock().unwrap()) == 2);
        let log = fixture.log.lock().unwrap();
        assert!(
            matches!(&log[1], AllowedOutput::Function {feature, strength: 0, ..} if feature == "Fingering")
        );
        assert!(
            matches!(&log[2], AllowedOutput::Function {feature, strength: 3, ..} if feature == "Rotate")
        );
        drop(log);
        server.stop().unwrap();
    }
    #[test]
    fn adversarial_stop_failure_still_zeroes_other_provider_and_cancels() {
        let mock = MockTransport::new();
        let fail = mock.fail_flag();
        let fixture = Quartet::new();
        let server = Server::new(Config::default(), Some(Box::new(mock)))
            .with_buttplug(Box::new(fixture.clone()));
        server.arm(&json!({}), &mut None).unwrap();
        server.start_score(&parts(30)).unwrap();
        wait_for(|| nonzero(&fixture.log.lock().unwrap()) == 4);
        fail.store(true, Ordering::SeqCst);
        assert!(server.stop().is_err());
        assert_zeroed(&fixture);
        assert!(!server.score_running());
        assert!(!server.lock_state().armed());
    }
    #[test]
    fn adversarial_shutdown_cancels_all_parts_without_resume() {
        let (server, fixture, _) = setup();
        server.start_score(&parts(30)).unwrap();
        wait_for(|| nonzero(&fixture.log.lock().unwrap()) == 4);
        assert!(server.zero_on_shutdown());
        assert_zeroed(&fixture);
        assert!(!server.score_running());
        assert!(server.start_score(&parts(1)).is_err());
    }
}

// The ache.rumble/v1 battery: the router behind the real server, the
// Buttplug fixture as the device, every emission through decide_plan.
// Half validation, half adversarial.
#[cfg(test)]
mod rumble_tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::*;
    use crate::provider::FakeButtplug;
    use crate::rumble::{Mapping, Motor, RumbleConfig, SourceRegistration};
    use crate::transport::MockTransport;

    const STREAM: &str = include_str!("../tests/fixtures/rumble-stream-v1.tsv");
    const GOLDEN: &str = include_str!("../tests/fixtures/rumble-stream-v1.golden");

    fn rumble_config(ceiling_percent: u8) -> RumbleConfig {
        let map = |motor, device: &str, max_strength| Mapping {
            source: "torogao".into(),
            motor,
            device: device.into(),
            function: "Vibrate".into(),
            max_strength,
        };
        RumbleConfig {
            enabled: true,
            tick_ms: 100,
            socket: None,
            sources: vec![SourceRegistration {
                id: "torogao".into(),
                gain_percent: 100,
                ceiling_percent,
            }],
            mappings: vec![
                map(Motor::Heavy, "buttplug:1", 20),
                map(Motor::Light, "buttplug:0", 10),
            ],
        }
    }

    type Rig = (Server, Arc<Mutex<Vec<AllowedOutput>>>, Arc<AtomicBool>);

    fn rig(config: Config) -> Rig {
        let fake = FakeButtplug::new();
        let executed = fake.executed_log();
        let fail = fake.fail_flag();
        let server =
            Server::new(config, Some(Box::new(MockTransport::new()))).with_buttplug(Box::new(fake));
        (server, executed, fail)
    }

    fn armed_rig(ceiling_percent: u8) -> Rig {
        let rig = rig(Config {
            rumble: rumble_config(ceiling_percent),
            ..Config::default()
        });
        rig.0.arm(&json!({}), &mut None).unwrap();
        rig
    }

    fn line(heavy: f64, light: f64, t_ms: u64) -> String {
        format!(
            r#"{{"spec":"ache.rumble/v1","source":"torogao","heavy":{heavy},"light":{light},"t_ms":{t_ms}}}"#
        )
    }

    fn vibrate(toy: &str, strength: i64) -> AllowedOutput {
        AllowedOutput::Function {
            feature: "Vibrate".into(),
            strength,
            time_ms: rumble::OUTPUT_TIME_MS,
            toy: toy.into(),
            clamped: false,
        }
    }

    /// Replay the recorded stream through a fresh armed server and
    /// return the transcript: every refusal and every gate report, one
    /// line each, in order.
    fn replay() -> String {
        let (server, executed, _) = armed_rig(90);
        let mut events: Vec<(u64, &str)> = STREAM
            .lines()
            .filter(|row| !row.starts_with('#') && !row.is_empty())
            .map(|row| {
                let (at, event) = row.split_once('\t').expect("tab-separated row");
                (at.parse().expect("receive time"), event)
            })
            .collect();
        events.reverse();
        let mut transcript = String::new();
        for tick in (0..=3_000).step_by(100) {
            while events.last().is_some_and(|(at, _)| *at <= tick) {
                let (at, event) = events.pop().unwrap();
                if let Err(error) = server.rumble_ingest(event, at) {
                    transcript.push_str(&format!("{at} ingest {}\n", error.message));
                }
            }
            for entry in server.rumble_tick(tick).unwrap() {
                transcript.push_str(&format!("{tick} tick {entry}\n"));
            }
        }
        let executed = executed.lock().unwrap().len();
        transcript.push_str(&format!("executed {executed}\n"));
        transcript
    }

    // --- validation ---------------------------------------------------

    #[test]
    fn rumble_reaches_the_device_only_through_the_gate_at_the_tick() {
        let (server, executed, _) = armed_rig(100);
        server.rumble_ingest(&line(0.5, 1.0, 1), 0).unwrap();
        assert!(executed.lock().unwrap().is_empty(), "ingest never sends");
        let report = server.rumble_tick(0).unwrap();
        assert_eq!(report.len(), 2);
        assert!(
            report
                .iter()
                .all(|entry| entry["gate"]["decision"] == "allow")
        );
        assert_eq!(
            *executed.lock().unwrap(),
            vec![vibrate("buttplug:0", 10), vibrate("buttplug:1", 10)]
        );
        assert!(server.output_active());
    }

    #[test]
    fn the_global_ceiling_refuses_rumble_like_any_output() {
        let (server, executed, _) = rig(Config {
            rumble: rumble_config(100),
            intensity_ceiling: 8,
            ..Config::default()
        });
        server.arm(&json!({}), &mut None).unwrap();
        server.rumble_ingest(&line(1.0, 0.0, 1), 0).unwrap();
        let report = server.rumble_tick(0).unwrap();
        assert_eq!(report[0]["requested"], 20);
        assert_eq!(report[0]["gate"]["decision"], "deny");
        assert_eq!(report[0]["error"]["code"], "over_ceiling");
        // Nothing moved at the ceiling or anywhere near it: the only
        // executions the tick may contain are zero-strength.
        for plan in executed.lock().unwrap().iter() {
            let AllowedOutput::Function { strength, .. } = plan else {
                panic!("a function plan");
            };
            assert_eq!(*strength, 0);
        }
    }

    #[test]
    fn a_recorded_stream_replays_byte_identically_three_times() {
        let runs = [replay(), replay(), replay()];
        assert_eq!(runs[0], runs[1]);
        assert_eq!(runs[1], runs[2]);
        // The actual transcript is left in target/ as gate evidence
        // (and for review when it diverges from the golden).
        let actual = concat!(env!("CARGO_MANIFEST_DIR"), "/target/rumble-replay-v1.txt");
        std::fs::write(actual, &runs[0]).unwrap();
        assert_eq!(
            runs[0], GOLDEN,
            "replay diverged from the recorded golden transcript"
        );
    }

    // --- adversarial --------------------------------------------------

    #[test]
    fn master_off_by_default_rumble_is_refused_before_any_state() {
        let (server, executed, _) = rig(Config::default());
        let error = server.rumble_ingest(&line(1.0, 1.0, 1), 0).unwrap_err();
        assert!(
            error.message.contains("rumble_disabled"),
            "{}",
            error.message
        );
        assert!(
            server
                .rumble_tick(0)
                .unwrap_err()
                .message
                .contains("rumble_disabled")
        );
        assert!(executed.lock().unwrap().is_empty());
    }

    #[test]
    fn enabled_but_disarmed_rumble_is_denied_by_the_gate_and_sends_nothing() {
        let (server, executed, _) = rig(Config {
            rumble: rumble_config(100),
            ..Config::default()
        });
        server.rumble_ingest(&line(1.0, 1.0, 1), 0).unwrap();
        let report = server.rumble_tick(0).unwrap();
        assert_eq!(report.len(), 2);
        for entry in &report {
            assert_eq!(entry["gate"]["decision"], "deny");
            assert_eq!(entry["error"]["code"], "not_armed");
        }
        assert!(executed.lock().unwrap().is_empty());
        assert!(!server.output_active());
    }

    #[test]
    fn unregistered_and_over_ceiling_events_are_refused_by_name() {
        let (server, executed, _) = armed_rig(50);
        let stranger =
            r#"{"spec":"ache.rumble/v1","source":"stranger","heavy":1,"light":1,"t_ms":1}"#;
        let error = server.rumble_ingest(stranger, 0).unwrap_err();
        assert!(
            error.message.contains("unregistered_source"),
            "{}",
            error.message
        );
        let error = server.rumble_ingest(&line(0.51, 0.0, 1), 0).unwrap_err();
        assert!(error.message.contains("over_ceiling"), "{}", error.message);
        assert!(server.rumble_tick(0).unwrap().is_empty());
        assert!(executed.lock().unwrap().is_empty());
    }

    #[test]
    fn stop_forgets_held_rumble_and_rearm_does_not_resume_it() {
        let (server, executed, _) = armed_rig(100);
        server.rumble_ingest(&line(1.0, 0.0, 1), 0).unwrap();
        assert_eq!(server.rumble_tick(0).unwrap().len(), 1);
        server.stop().unwrap();
        server.arm(&json!({}), &mut None).unwrap();
        // Within the hold window, but the stop wiped the held value.
        assert!(server.rumble_tick(100).unwrap().is_empty());
        assert!(server.rumble_tick(500).unwrap().is_empty());
        assert_eq!(executed.lock().unwrap().len(), 1);
    }

    fn socket_path(tag: &str) -> String {
        std::env::temp_dir()
            .join(format!("ache-rumble-{tag}-{}.sock", std::process::id()))
            .to_string_lossy()
            .into_owned()
    }

    #[test]
    fn the_live_socket_feeds_the_router_and_the_ticker_emits() {
        use std::io::Write;
        use std::os::unix::fs::PermissionsExt;
        let (server, executed, _) = armed_rig(100);
        let server = Arc::new(server);
        let path = socket_path("live");
        let _ = std::fs::remove_file(&path);
        rumble::live::spawn(Arc::clone(&server), &path, 100).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "the socket is owner-only");
        let mut stream = std::os::unix::net::UnixStream::connect(&path).unwrap();
        writeln!(stream, "{}", line(0.5, 0.0, 1)).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while executed.lock().unwrap().is_empty() {
            assert!(
                std::time::Instant::now() < deadline,
                "the ticker never emitted"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(executed.lock().unwrap()[0], vibrate("buttplug:1", 10));
        server.stop().unwrap();
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn the_live_socket_refuses_to_replace_an_existing_path() {
        let (server, _, _) = armed_rig(100);
        let path = socket_path("exists");
        std::fs::write(&path, b"not a socket").unwrap();
        let error = rumble::live::spawn(Arc::new(server), &path, 100).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&path).unwrap(), b"not a socket");
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn a_failed_rumble_send_is_a_session_drop_that_latches_off() {
        let (server, _, fail) = armed_rig(100);
        server.rumble_ingest(&line(1.0, 1.0, 1), 0).unwrap();
        fail.store(true, Ordering::SeqCst);
        let report = server.rumble_tick(0).unwrap();
        assert_eq!(report.len(), 1, "the tick stops at the first failed send");
        assert_eq!(report[0]["gate"]["sent"], false);
        assert!(!server.lock_state().armed());
        fail.store(false, Ordering::SeqCst);
        server.rumble_ingest(&line(1.0, 1.0, 2), 100).unwrap();
        for entry in server.rumble_tick(100).unwrap() {
            assert_eq!(entry["error"]["code"], "not_armed");
        }
    }
}
// origin_lane: ntranch; content_label: nsfw
// The program engine at the tool surface (1.4.0, KoiSync + XToys
// landings): mock transport, fixture Buttplug, recording TCode link.
// Validation half: load, run, live stream == pure replay. Adversarial
// half: stop supremacy mid-pattern / mid-job / mid-queue, watchdog trip,
// mid-command dropout, gate-bypass attempts.
#[cfg(test)]
mod program_tests {
    use super::*;
    use crate::decide::AxisLimit;
    use crate::provider::FakeButtplug;
    use crate::provider_tcode::{DeviceKind, RecordingLink};
    use crate::transport::from_config;
    use std::sync::atomic::{AtomicBool, Ordering};

    const OPEN: [AxisLimit; 6] = [AxisLimit {
        min: 0,
        max: 100,
        max_step: 100,
    }; 6];

    struct Rig {
        server: Server,
        executed: Arc<Mutex<Vec<AllowedOutput>>>,
        fail: Arc<AtomicBool>,
        link: RecordingLink,
    }

    fn rig_with(config: Config) -> Rig {
        let fixture = FakeButtplug::new();
        let executed = fixture.executed_log();
        let fail = fixture.fail_flag();
        let link = RecordingLink::new();
        let tcode = TcodeProvider::new("mock", DeviceKind::Sr6, OPEN, Box::new(link.clone()));
        let transport = from_config(&config);
        let server = Server::new(config, transport)
            .with_buttplug(Box::new(fixture))
            .with_tcode(tcode);
        Rig {
            server,
            executed,
            fail,
            link,
        }
    }

    fn rig() -> Rig {
        rig_with(Config::default())
    }

    fn call(server: &Server, name: &str, arguments: Value) -> (Value, bool) {
        let result = server
            .dispatch_call(name, Some(arguments))
            .expect("no protocol error");
        let text = result["content"][0]["text"].as_str().unwrap();
        (
            serde_json::from_str(text).unwrap(),
            result["isError"].as_bool().unwrap(),
        )
    }

    fn ok(server: &Server, name: &str, arguments: Value) -> Value {
        let (value, is_error) = call(server, name, arguments);
        assert!(!is_error, "{name} failed: {value}");
        value
    }

    fn wait_for(what: &str, limit_ms: u64, mut done: impl FnMut() -> bool) {
        let start = Instant::now();
        while !done() {
            assert!(
                start.elapsed() < Duration::from_millis(limit_ms),
                "timed out waiting for {what}"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn program(server: &Server) -> Value {
        ok(server, "lovense_status", json!({}))["program"].clone()
    }

    fn pattern(id: &str, function: &str, ms: u64) -> Value {
        json!({"format": "ache.pattern/v1", "id": id, "function": function,
            "sections": [{"blocks": [
                {"kind": "linear", "bottom": 0, "top": 100, "duration_ms": ms / 2},
                {"kind": "sine", "bottom": 20, "top": 80, "duration_ms": ms / 2, "speed": 2.0}
            ]}], "loop": "once"})
    }

    fn frames(rig: &Rig) -> usize {
        rig.link.frames().len()
    }

    // --- validation ---------------------------------------------------

    #[test]
    fn tcode_is_a_fourth_provider_in_status_and_discovery() {
        let rig = rig();
        let status = ok(&rig.server, "lovense_status", json!({}));
        assert_eq!(status["providers"]["tcode"]["available"], true);
        let devices = ok(&rig.server, "ache_devices", json!({}));
        let ids: Vec<&str> = devices["devices"]
            .as_array()
            .unwrap()
            .iter()
            .map(|d| d["id"].as_str().unwrap())
            .collect();
        assert!(ids.contains(&"tcode:0"), "{ids:?}");
        let device = ok(&rig.server, "ache_device", json!({"device": "tcode:0"}));
        assert_eq!(device["capabilities"].as_array().unwrap().len(), 6);
        // Disabled by default in a bare server.
        let bare = Server::new(Config::default(), from_config(&Config::default()));
        let status = ok(&bare, "lovense_status", json!({}));
        assert_eq!(status["providers"]["tcode"]["state"], "disabled");
    }

    #[test]
    fn every_spec_kind_loads_hashes_and_sends_nothing() {
        let rig = rig();
        let p = ok(
            &rig.server,
            "ache_program_load",
            json!({"kind": "pattern", "spec": pattern("p1", "Generic", 1000)}),
        );
        assert_eq!(p["hash"].as_str().unwrap().len(), 64);
        let f = ok(
            &rig.server,
            "ache_program_load",
            json!({"kind": "funscript", "id": "fs", "function": "StrokePosition",
            "spec": {"actions": [{"at": 0, "pos": 0}, {"at": 500, "pos": 100}]}}),
        );
        assert_eq!(f["total_ms"], 500);
        let pk = ok(
            &rig.server,
            "ache_program_load",
            json!({"kind": "pack", "spec": {"format": "ache.pack/v1", "id": "pk",
            "channels": {"stroke": {"actions": [{"at": 0, "pos": 0}, {"at": 400, "pos": 90}]},
                         "pitch": {"actions": [{"at": 0, "pos": 50}, {"at": 400, "pos": 60}]}}}}),
        );
        assert_eq!(pk["channels"], json!(["StrokePosition", "Pitch"]));
        let d = ok(
            &rig.server,
            "ache_program_load",
            json!({"kind": "depth", "spec": {"format": "ache.depth/v1", "id": "dp",
            "calibration": {"model_m": 0.14, "player_m": 0.14, "body_height_m": 1.6, "stroke_m": 0.12, "mode": "soft"},
            "samples": [[0.0, 1.0], [0.05, 1.0], [0.1, 1.0]]}}),
        );
        assert_eq!(d["function"], "StrokePosition");
        let a = ok(
            &rig.server,
            "ache_program_load",
            json!({"kind": "automation", "spec": {"format": "ache.automation/v1", "id": "a1",
            "controls": [{"id": "stop", "kind": "stop_button"}]}}),
        );
        assert_eq!(a["controls"], json!(["stop"]));
        let s = ok(
            &rig.server,
            "ache_program_load",
            json!({"kind": "session", "spec": {"format": "ache.session/v1", "id": "s1",
            "duration_ms": 1000, "bindings": [{"id": "m", "device": "buttplug:0", "function": "Vibrate", "source": {"pattern": "p1"}}]}}),
        );
        assert_eq!(s["lanes"], json!(["m"]));
        assert!(rig.executed.lock().unwrap().is_empty());
        assert_eq!(frames(&rig), 0);
        assert_eq!(ok(&rig.server, "lovense_status", json!({}))["armed"], false);
    }

    #[test]
    fn live_run_streams_exactly_the_pure_replay_and_ends_disarmed() {
        let rig = rig();
        ok(
            &rig.server,
            "ache_program_load",
            json!({"kind": "pattern", "spec": pattern("wave", "Generic", 600)}),
        );
        let session = json!({"format": "ache.session/v1", "id": "live", "duration_ms": 600, "bindings": [
            {"id": "v", "device": "buttplug:1", "function": "Vibrate", "source": {"pattern": "wave"}},
            {"id": "t", "device": "tcode:0", "function": "Surge", "source": {"pattern": "wave"}}]});
        ok(
            &rig.server,
            "ache_program_load",
            json!({"kind": "session", "spec": session.clone()}),
        );
        ok(&rig.server, "lovense_arm", json!({}));
        let started = ok(&rig.server, "ache_program_run", json!({"session": "live"}));
        assert_eq!(started["started"], true);
        wait_for("program end", 3_000, || {
            program(&rig.server)["running"] == false
        });
        let report = program(&rig.server);
        // The bound equals the pattern length, so the bound ends it.
        assert_eq!(report["stop_reason"], "session_duration", "{report}");
        // The pure replay of the same compiled session, same gate inputs.
        let compiled = {
            let library = rig.server.library.lock().unwrap();
            CompiledSession::compile(&session, &library, &rig.server.all_devices()).unwrap()
        };
        let replay = crate::session::tests::replay(&compiled, 20, &[], OPEN);
        assert_eq!(report["stream_hash"], json!(replay.hash), "live == replay");
        assert_eq!(report["commands"], json!(replay.lines.len()));
        println!(
            "PROGRAM live==replay hash={} commands={}",
            replay.hash,
            replay.lines.len()
        );
        let status = ok(&rig.server, "lovense_status", json!({}));
        assert_eq!(status["armed"], false, "completion latches the master off");
        assert_eq!(status["output_active"], false);
        assert_eq!(rig.link.frames().last().unwrap(), b"DSTOP\n");
    }

    #[test]
    fn a_pattern_or_pack_runs_on_one_device_without_a_session() {
        let rig = rig();
        ok(
            &rig.server,
            "ache_program_load",
            json!({"kind": "pack", "spec": {"format": "ache.pack/v1", "id": "pk",
            "channels": {"stroke": {"actions": [{"at": 0, "pos": 0}, {"at": 200, "pos": 90}]}}}}),
        );
        ok(&rig.server, "lovense_arm", json!({}));
        ok(
            &rig.server,
            "ache_program_run",
            json!({"pack": "pk", "device": "tcode:0"}),
        );
        wait_for("pack end", 3_000, || {
            program(&rig.server)["running"] == false
        });
        assert_eq!(frames(&rig), 11, "10 frames at 20 ms + DSTOP");
        ok(
            &rig.server,
            "ache_program_load",
            json!({"kind": "pattern", "spec": pattern("g", "Generic", 500)}),
        );
        ok(&rig.server, "lovense_arm", json!({}));
        let (error, is_error) = call(
            &rig.server,
            "ache_program_run",
            json!({"pattern": "g", "device": "buttplug:0"}),
        );
        assert!(
            is_error
                && error["error"]["message"]
                    .as_str()
                    .unwrap()
                    .contains("Generic")
        );
        ok(
            &rig.server,
            "ache_program_run",
            json!({"pattern": "g", "device": "buttplug:0", "function": "Vibrate"}),
        );
        wait_for("pattern end", 3_000, || {
            program(&rig.server)["running"] == false
        });
        assert!(!rig.executed.lock().unwrap().is_empty());
    }

    // --- adversarial --------------------------------------------------

    #[test]
    fn a6_stop_mid_pattern_is_synchronous_and_final() {
        for stop_tool in ["ache_program_stop", "lovense_stop"] {
            let rig = rig();
            ok(
                &rig.server,
                "ache_program_load",
                json!({"kind": "pattern", "spec": pattern("long", "StrokePosition", 20_000)}),
            );
            ok(&rig.server, "lovense_arm", json!({}));
            ok(
                &rig.server,
                "ache_program_run",
                json!({"pattern": "long", "device": "tcode:0"}),
            );
            wait_for("frames flowing", 2_000, || frames(&rig) > 5);
            let t0 = Instant::now();
            let stopped = ok(&rig.server, stop_tool, json!({}));
            let latency = t0.elapsed();
            assert_eq!(stopped["armed"], false);
            let after = frames(&rig);
            assert_eq!(
                rig.link.frames().last().unwrap(),
                b"DSTOP\n",
                "{stop_tool}: the stop is the last frame"
            );
            std::thread::sleep(Duration::from_millis(200));
            assert_eq!(
                frames(&rig),
                after,
                "{stop_tool}: no emission after the stop returned"
            );
            assert_eq!(program(&rig.server)["running"], false);
            println!(
                "PROGRAM a6 stop={stop_tool} latency_us={} frames={after}",
                latency.as_micros()
            );
        }
    }

    fn automation_session(rig: &Rig) {
        ok(
            &rig.server,
            "ache_program_load",
            json!({"kind": "automation", "spec": {"format": "ache.automation/v1", "id": "jq",
            "controls": [{"id": "halt", "kind": "stop_button"}, {"id": "go", "kind": "button"}],
            "triggers": [{"id": "s", "on": "session_start"}, {"id": "g", "on": {"control_pressed": "go"}}],
            "jobs": [{"id": "tick", "trigger": "s", "repeat": {"every": {"ms": 250}}, "max_runs": 1000, "max_span_ms": 60000,
                      "actions": [{"set_function": {"target": "m", "value": "20 + (time * 40) % 60"}}]},
                     {"id": "start_q", "trigger": "g", "repeat": "once", "max_runs": 1, "max_span_ms": 1000,
                      "actions": [{"start_queue": "q"}]}],
            "queues": [{"id": "q", "loop": {"repeat": 50}, "actions": [
                {"set_function": {"target": "ax", "value": "30"}}, {"delay": {"ms": 250}},
                {"set_function": {"target": "ax", "value": "60"}}, {"delay": {"ms": 250}}]}]}}),
        );
        ok(
            &rig.server,
            "ache_program_load",
            json!({"kind": "session", "spec": {"format": "ache.session/v1", "id": "jq",
            "duration_ms": 60000, "automation": "jq", "inputs": [{"id": "voice"}, {"id": "safeword", "stop": true}],
            "bindings": [{"id": "m", "device": "buttplug:0", "function": "Vibrate", "source": "automation"},
                         {"id": "ax", "device": "tcode:0", "function": "Surge", "source": "automation"}]}}),
        );
        ok(&rig.server, "lovense_arm", json!({}));
        ok(&rig.server, "ache_program_run", json!({"session": "jq"}));
        ok(
            &rig.server,
            "ache_program_event",
            json!({"kind": "press", "name": "go"}),
        );
        wait_for("job and queue both emitting", 3_000, || {
            !rig.executed.lock().unwrap().is_empty() && frames(rig) > 3
        });
    }

    #[test]
    fn a6_stop_button_and_stop_input_outrank_a_running_job_and_queue() {
        for (kind, name) in [("press", "halt"), ("external", "safeword")] {
            let rig = rig();
            automation_session(&rig);
            let stopped = ok(
                &rig.server,
                "ache_program_event",
                json!({"kind": kind, "name": name}),
            );
            assert_eq!(stopped["stopped"], true, "{name}");
            let (executed, sent) = (rig.executed.lock().unwrap().len(), frames(&rig));
            assert_eq!(rig.link.frames().last().unwrap(), b"DSTOP\n");
            std::thread::sleep(Duration::from_millis(400));
            assert_eq!(
                rig.executed.lock().unwrap().len(),
                executed,
                "{name}: job emitted after stop"
            );
            assert_eq!(frames(&rig), sent, "{name}: queue emitted after stop");
            assert_eq!(ok(&rig.server, "lovense_status", json!({}))["armed"], false);
        }
    }

    #[test]
    fn a6_watchdog_trip_during_an_automation_run_zeroes_everything() {
        let rig = rig_with(Config {
            watchdog_secs: 1,
            ..Config::default()
        });
        automation_session(&rig);
        // Silence: no tool calls. Drive the production watchdog poll.
        let start = Instant::now();
        while !rig.server.trip_watchdog() {
            assert!(
                start.elapsed() < Duration::from_secs(4),
                "the watchdog must trip"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        let (executed, sent) = (rig.executed.lock().unwrap().len(), frames(&rig));
        std::thread::sleep(Duration::from_millis(400));
        assert_eq!(rig.executed.lock().unwrap().len(), executed);
        assert_eq!(frames(&rig), sent);
        let status = ok(&rig.server, "lovense_status", json!({}));
        assert_eq!(status["watchdog_trips"], 1);
        assert_eq!(status["armed"], false);
        assert_eq!(status["program"]["running"], false);
    }

    #[test]
    fn mid_command_dropout_drops_the_session_and_never_resumes() {
        // TCode link dropout.
        let rig = rig();
        automation_session(&rig);
        rig.link.set_fail(true);
        wait_for("program halt", 2_000, || {
            program(&rig.server)["running"] == false
        });
        let report = program(&rig.server);
        assert!(
            report["stop_reason"]
                .as_str()
                .unwrap()
                .starts_with("session_drop"),
            "{report}"
        );
        let status = ok(&rig.server, "lovense_status", json!({}));
        assert_eq!(status["session_health"], "degraded");
        assert_eq!(status["armed"], false);
        rig.link.set_fail(false);
        let executed = rig.executed.lock().unwrap().len();
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(
            rig.executed.lock().unwrap().len(),
            executed,
            "a reconnect resumes nothing"
        );
        // Buttplug dropout, same law.
        let rig = rig_with(Config::default());
        automation_session(&rig);
        rig.fail.store(true, Ordering::SeqCst);
        wait_for("program halt", 2_000, || {
            program(&rig.server)["running"] == false
        });
        assert!(
            program(&rig.server)["stop_reason"]
                .as_str()
                .unwrap()
                .starts_with("session_drop")
        );
        assert_eq!(
            rig.link.frames().last().unwrap(),
            b"DSTOP\n",
            "every provider is zeroed"
        );
    }

    #[test]
    fn a4_gate_bypass_attempts_are_refused_and_send_nothing() {
        let rig = rig();
        ok(
            &rig.server,
            "ache_program_load",
            json!({"kind": "pattern", "spec": pattern("p", "Vibrate", 1000)}),
        );
        // Disarmed: a run is refused before any thread exists.
        let (error, is_error) = call(
            &rig.server,
            "ache_program_run",
            json!({"pattern": "p", "device": "buttplug:0"}),
        );
        assert!(is_error);
        assert_eq!(error["error"]["code"], "not_armed");
        assert!(rig.executed.lock().unwrap().is_empty());
        // Events with no program, events carrying values, unregistered
        // sources and controls: refused.
        let (_, is_error) = call(
            &rig.server,
            "ache_program_event",
            json!({"kind": "external", "name": "voice"}),
        );
        assert!(is_error, "no program is running");
        automation_session(&rig);
        for args in [
            json!({"kind": "external", "name": "voice", "value": 99}),
            json!({"kind": "external", "name": "webhook"}),
            json!({"kind": "slider", "name": "ghost", "value": 1}),
            json!({"kind": "press", "name": "nope"}),
            json!({"kind": "intensity", "name": "m", "value": 100}),
        ] {
            let (_, is_error) = call(&rig.server, "ache_program_event", args.clone());
            assert!(is_error, "{args}");
        }
        // The direct output tools cannot run beside a program.
        for (tool, args) in [
            (
                "lovense_function",
                json!({"feature": "Vibrate", "strength": 20, "time_sec": 5, "device": "buttplug:0"}),
            ),
            (
                "lovense_pattern",
                json!({"interval_ms": 200, "strengths": [20], "time_sec": 5, "device": "buttplug:0"}),
            ),
        ] {
            let (error, is_error) = call(&rig.server, tool, args);
            assert!(
                is_error
                    && error["error"]["message"]
                        .as_str()
                        .unwrap()
                        .contains("program"),
                "{tool}"
            );
        }
        let (_, is_error) = call(&rig.server, "ache_program_run", json!({"session": "jq"}));
        assert!(is_error, "one program at a time");
        // A TCode device refuses the direct tools outright.
        ok(&rig.server, "ache_program_stop", json!({}));
        ok(&rig.server, "lovense_arm", json!({}));
        let (error, is_error) = call(
            &rig.server,
            "lovense_function",
            json!({"feature": "Stroke", "strength": 50, "time_sec": 2, "device": "tcode:0"}),
        );
        assert!(is_error, "{error}");
        assert_eq!(
            ok(&rig.server, "lovense_status", json!({}))["session_health"],
            "ok",
            "a refusal is not a drop"
        );
        // Code-shaped and unbounded specs never load.
        for spec in [
            json!({"kind": "automation", "spec": {"format": "ache.automation/v1", "id": "js", "script": "xtoys.callAction()", "controls": [{"id": "s", "kind": "stop_button"}]}}),
            json!({"kind": "automation", "spec": {"format": "ache.automation/v1", "id": "nobound", "controls": [{"id": "s", "kind": "stop_button"}],
                "jobs": [{"id": "j", "repeat": {"while": "1"}, "actions": ["stop_all"], "max_span_ms": 1000}]}}),
            json!({"kind": "pattern", "spec": {"format": "ache.pattern/v1", "id": "x", "function": "Vibrate",
                "scripted": {"base": 0, "expr": "fetch('http://x')", "duration_ms": 1000}, "loop": "once"}}),
            json!({"kind": "session", "spec": {"format": "ache.session/v1", "id": "toolong", "duration_ms": 3_600_001,
                "bindings": [{"id": "m", "device": "buttplug:0", "function": "Vibrate", "source": {"pattern": "p"}}]}}),
            json!({"kind": "webhook", "spec": {}}),
        ] {
            let (_, is_error) = call(&rig.server, "ache_program_load", spec.clone());
            assert!(is_error, "{spec}");
        }
    }

    #[test]
    fn program_tool_arguments_are_shape_checked_before_anything_runs() {
        let rig = rig();
        for (tool, args) in [
            (
                "ache_program_load",
                json!({"kind": "pattern", "spec": "not an object"}),
            ),
            (
                "ache_program_load",
                json!({"kind": "pattern", "spec": {}, "exec": true}),
            ),
            ("ache_program_run", json!({"session": 5})),
            ("ache_program_stop", json!({"now": true})),
            (
                "ache_program_event",
                json!({"kind": "slider", "name": "k", "value": "high"}),
            ),
        ] {
            assert!(
                rig.server.dispatch_call(tool, Some(args.clone())).is_err(),
                "{tool} {args}"
            );
        }
        assert!(TOOL_NAMES.ends_with(&[
            "ache_program_load",
            "ache_program_run",
            "ache_program_stop",
            "ache_program_event",
            "ache_program_from_hits"
        ]));
    }

    // --- the Tasks pair (SEP-2663) --------------------------------

    /// Load the standard session the task tests bind to: a
    /// pattern of `ms` on the vibrate fixture, as session `id`.
    fn load_task_session(rig: &Rig, id: &str, ms: u64) {
        ok(
            &rig.server,
            "ache_program_load",
            json!({"kind": "pattern", "spec": pattern("wave", "Generic", ms)}),
        );
        let session = json!({"format": "ache.session/v1", "id": id, "duration_ms": ms,
            "bindings": [{"id": "v", "device": "buttplug:1", "function": "Vibrate",
                          "source": {"pattern": "wave"}}]});
        ok(
            &rig.server,
            "ache_program_load",
            json!({"kind": "session", "spec": session}),
        );
    }

    fn start_task(rig: &Rig, id: &str) -> (ProgramTask, Option<ReceiptDraft>) {
        let mut draft = None;
        let binding = rig
            .server
            .dispatch_program_run_task(Some(json!({ "session": id })), &mut draft)
            .ok()
            .expect("an armed start binds");
        (binding, draft)
    }

    fn poll_outcome(binding: &ProgramTask) -> ProgramTaskOutcome {
        let start = Instant::now();
        loop {
            if let Some(outcome) = binding.outcome() {
                return outcome;
            }
            assert!(
                start.elapsed() < Duration::from_millis(3_000),
                "the run did not finish"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn task_start_while_disarmed_is_the_synchronous_refusal() {
        let rig = rig();
        load_task_session(&rig, "t1", 600);
        // The synchronous surface's refusal for the same call.
        let (sync_error, sync_is_error) =
            call(&rig.server, "ache_program_run", json!({ "session": "t1" }));
        assert!(sync_is_error);
        assert_eq!(sync_error["error"]["code"], "not_armed");
        // The task path refuses with the identical outcome value,
        // creates nothing, and records the denial as a draft.
        let mut draft = None;
        match rig
            .server
            .dispatch_program_run_task(Some(json!({ "session": "t1" })), &mut draft)
        {
            Err(TaskStartRefusal::Outcome(value)) => {
                assert_eq!(value["isError"], true);
                let text = value["content"][0]["text"].as_str().unwrap();
                let outcome: Value = serde_json::from_str(text).unwrap();
                assert_eq!(outcome, sync_error, "refusal parity, byte for byte");
            }
            Err(TaskStartRefusal::Protocol(code, message)) => {
                panic!("expected an operational refusal, got protocol {code}: {message}")
            }
            Ok(_) => panic!("a disarmed start must not produce a task binding"),
        }
        let draft = draft.expect("the gate denial is recorded");
        assert_eq!(draft.decision, "deny");
        assert_eq!(draft.gate, "decide");
        assert_eq!(draft.refusal, json!("not_armed"));
        assert!(!draft.armed);
    }

    #[test]
    fn task_start_refused_before_the_gate_records_no_draft() {
        let rig = rig();
        ok(&rig.server, "lovense_arm", json!({}));
        let mut draft = None;
        let refused = rig
            .server
            .dispatch_program_run_task(Some(json!({ "session": "nope" })), &mut draft);
        assert!(matches!(refused, Err(TaskStartRefusal::Outcome(_))));
        assert!(draft.is_none(), "no gate decision occurred, so no draft");
    }

    #[test]
    fn task_binding_reports_completion_with_the_run_artefact() {
        let rig = rig();
        load_task_session(&rig, "t2", 600);
        ok(&rig.server, "lovense_arm", json!({}));
        let (binding, draft) = start_task(&rig, "t2");
        let draft = draft.expect("the start allow is recorded");
        assert_eq!(draft.decision, "allow");
        assert_eq!(draft.authorised["session"], "t2");
        match poll_outcome(&binding) {
            ProgramTaskOutcome::Completed(value) => {
                assert_eq!(value["session"], "t2");
                assert_eq!(value["program"]["stop_reason"], "session_duration");
                assert_eq!(value["program"]["session_hash"], value["session_hash"]);
                assert_eq!(value["armed"], false);
                assert_eq!(value["output_active"], false);
            }
            ProgramTaskOutcome::Cancelled => panic!("a completed run must not read cancelled"),
            ProgramTaskOutcome::Failed(_) => panic!("a completed run must not read failed"),
        }
    }

    #[test]
    fn task_binding_reports_a_stop_as_cancelled() {
        let rig = rig();
        load_task_session(&rig, "t3", 20_000);
        ok(&rig.server, "lovense_arm", json!({}));
        let (binding, _) = start_task(&rig, "t3");
        ok(&rig.server, "ache_program_stop", json!({}));
        match poll_outcome(&binding) {
            ProgramTaskOutcome::Cancelled => {}
            _ => panic!("a stopped run classifies as cancelled"),
        }
    }

    #[test]
    fn task_binding_reports_an_over_ceiling_emission_as_failed() {
        // Adversarial: the over-ceiling request lives inside the
        // task. The run's own gate refuses it mid-flight; the task
        // lands failed naming the refusal, and nothing over the
        // ceiling was ever executed.
        let rig = rig_with(Config {
            intensity_ceiling: 8,
            ..Config::default()
        });
        let hot = json!({"format": "ache.pattern/v1", "id": "hot", "function": "Generic",
            "sections": [{"blocks": [
                {"kind": "linear", "bottom": 90, "top": 90, "duration_ms": 2_000}]}],
            "loop": "once"});
        ok(
            &rig.server,
            "ache_program_load",
            json!({"kind": "pattern", "spec": hot}),
        );
        let session = json!({"format": "ache.session/v1", "id": "t4", "duration_ms": 2_000,
            "bindings": [{"id": "v", "device": "buttplug:1", "function": "Vibrate",
                          "source": {"pattern": "hot"}}]});
        ok(
            &rig.server,
            "ache_program_load",
            json!({"kind": "session", "spec": session}),
        );
        ok(&rig.server, "lovense_arm", json!({}));
        let (binding, _) = start_task(&rig, "t4");
        match poll_outcome(&binding) {
            ProgramTaskOutcome::Failed(error) => {
                assert_eq!(error["data"]["ache_error"], "over_ceiling");
            }
            _ => panic!("an over-ceiling run classifies as failed"),
        }
        let status = ok(&rig.server, "lovense_status", json!({}));
        assert_eq!(status["armed"], false, "the denial latched the master off");
        assert_eq!(status["output_active"], false);
        for plan in rig.executed.lock().unwrap().iter() {
            if let AllowedOutput::Function { strength, .. } = plan {
                assert_eq!(*strength, 0, "nothing over the ceiling was executed");
            }
        }
    }

    #[test]
    fn task_store_lifecycle_over_real_bindings() {
        use crate::tasks::{CancelAction, TaskStore};
        let rig = rig();
        load_task_session(&rig, "t5", 20_000);
        ok(&rig.server, "lovense_arm", json!({}));
        let store = TaskStore::new();
        let (binding, _) = start_task(&rig, "t5");
        let task = store.create(binding).expect("create under the bound");
        let snapshot = store
            .snapshot(&task.task_id)
            .expect("the record reads back");
        assert_eq!(snapshot.task.status(), rmcp::model::TaskStatus::Working);
        // Update refuses, naming the record's actual state.
        let error = store.update(&task.task_id).unwrap_err();
        assert!(error.contains("not awaiting input"), "{error}");
        // Unknown ids refuse on every task method.
        assert!(store.snapshot("task-nope").is_none());
        assert!(store.update("task-nope").is_err());
        assert!(store.cancel_prepare("task-nope").is_err());
        // Cancel of a working task: prepare, the synchronous stop,
        // land — and the record reads cancelled.
        assert_eq!(
            store.cancel_prepare(&task.task_id).unwrap(),
            CancelAction::StopWorking
        );
        rig.server.stop_program_for_task();
        store.cancel_land(&task.task_id);
        let snapshot = store
            .snapshot(&task.task_id)
            .expect("the record reads back");
        assert_eq!(snapshot.task.status(), rmcp::model::TaskStatus::Cancelled);
        // A second cancel acknowledges the landed state.
        assert_eq!(
            store.cancel_prepare(&task.task_id).unwrap(),
            CancelAction::Acknowledge
        );
    }

    #[test]
    fn disarm_mid_task_lands_the_record_cancelled() {
        // Adversarial: a Disarm while a task's program runs. The
        // task must not outlive the Disarm: at the next touch the
        // record reads cancelled, from the run's own report.
        use crate::tasks::TaskStore;
        let rig = rig();
        load_task_session(&rig, "t6", 20_000);
        ok(&rig.server, "lovense_arm", json!({}));
        let store = TaskStore::new();
        let (binding, _) = start_task(&rig, "t6");
        let task = store.create(binding).expect("create");
        ok(&rig.server, "lovense_disarm", json!({}));
        wait_for("the disarm to end the run", 3_000, || {
            program(&rig.server)["running"] == false
        });
        let snapshot = store
            .snapshot(&task.task_id)
            .expect("the record reads back");
        assert_eq!(
            snapshot.task.status(),
            rmcp::model::TaskStatus::Cancelled,
            "a task never outlives a Disarm"
        );
        let status = ok(&rig.server, "lovense_status", json!({}));
        assert_eq!(status["armed"], false);
        assert_eq!(status["output_active"], false);
    }
}

// The ache.game/v1 battery: the game router behind the real server,
// the gate, and the providers — mirroring the rumble battery,
// including the two positive controls the lane was gated on (an
// over-ceiling game event refused; a disarmed-state event producing
// silence).
#[cfg(test)]
mod game_tests {
    use super::*;
    use crate::game::{GameConfig, Kind, Mapping, SourceRegistration};
    use crate::provider::FakeButtplug;
    use crate::transport::MockTransport;

    fn game_config(ceiling_percent: u8) -> GameConfig {
        let map =
            |event: &str, kind: Kind, device: &str, function: &str, max_strength: u8| Mapping {
                source: "beat-game".into(),
                event: event.into(),
                kind,
                device: device.into(),
                function: function.into(),
                max_strength,
                threshold_percent: 90,
            };
        GameConfig {
            enabled: true,
            tick_ms: 100,
            socket: None,
            sources: vec![SourceRegistration {
                id: "beat-game".into(),
                gain_percent: 100,
                ceiling_percent,
            }],
            mappings: vec![
                map("hit", Kind::Pulse, "buttplug:1", "Vibrate", 20),
                map("scene.intensity", Kind::Set, "buttplug:1", "Vibrate", 10),
                map("spin", Kind::Position, "buttplug:1", "Rotate", 20),
                map("arousal", Kind::ThresholdStop, "buttplug:1", "Vibrate", 20),
            ],
        }
    }

    type Rig = (Server, Arc<Mutex<Vec<AllowedOutput>>>);

    fn rig(config: Config) -> Rig {
        let fake = FakeButtplug::new();
        let executed = fake.executed_log();
        let server =
            Server::new(config, Some(Box::new(MockTransport::new()))).with_buttplug(Box::new(fake));
        (server, executed)
    }

    fn armed_rig(ceiling_percent: u8) -> Rig {
        let rig = rig(Config {
            game: game_config(ceiling_percent),
            ..Config::default()
        });
        rig.0.arm(&json!({}), &mut None).unwrap();
        rig
    }

    fn line(kind: &str, name: &str, value: f64, t_ms: u64) -> String {
        format!(
            r#"{{"spec":"ache.game/v1","source":"beat-game","kind":"{kind}","name":"{name}","value":{value},"t_ms":{t_ms}}}"#
        )
    }

    fn func(feature: &str, strength: i64) -> AllowedOutput {
        AllowedOutput::Function {
            feature: feature.into(),
            strength,
            time_ms: game::OUTPUT_TIME_MS,
            toy: "buttplug:1".into(),
            clamped: false,
        }
    }

    // --- validation ---------------------------------------------------

    #[test]
    fn game_events_reach_the_device_only_through_the_gate_at_the_tick() {
        let (server, executed) = armed_rig(100);
        // Fail-closed threshold: a fresh below-threshold reading
        // stands before the mapped target may move at all.
        server
            .game_ingest(&line("threshold_stop", "arousal", 0.5, 1), 0)
            .unwrap();
        server
            .game_ingest(&line("pulse", "hit", 0.5, 2), 0)
            .unwrap();
        assert!(executed.lock().unwrap().is_empty(), "ingest never sends");
        let report = server.game_tick(0).unwrap();
        assert_eq!(report.len(), 1);
        assert_eq!(report[0]["gate"]["decision"], "allow");
        assert_eq!(*executed.lock().unwrap(), vec![func("Vibrate", 10)]);
        assert!(server.output_active());
    }

    #[test]
    fn position_events_drive_their_function_through_the_gate() {
        let (server, executed) = armed_rig(100);
        server
            .game_ingest(&line("position", "spin", 0.25, 1), 0)
            .unwrap();
        let report = server.game_tick(0).unwrap();
        assert_eq!(report.len(), 1);
        assert_eq!(*executed.lock().unwrap(), vec![func("Rotate", 5)]);
    }

    #[test]
    fn threshold_stop_zeroes_the_mapped_output_through_the_gate() {
        let (server, executed) = armed_rig(100);
        server
            .game_ingest(&line("threshold_stop", "arousal", 0.5, 1), 0)
            .unwrap();
        server
            .game_ingest(&line("set", "scene.intensity", 1.0, 2), 0)
            .unwrap();
        assert_eq!(server.game_tick(0).unwrap().len(), 1);
        server
            .game_ingest(&line("threshold_stop", "arousal", 0.95, 3), 50)
            .unwrap();
        let report = server.game_tick(100).unwrap();
        assert_eq!(report.len(), 1);
        assert_eq!(report[0]["gate"]["decision"], "allow");
        assert_eq!(
            *executed.lock().unwrap(),
            vec![func("Vibrate", 10), func("Vibrate", 0)]
        );
    }

    // --- adversarial: the two positive controls ------------------------

    #[test]
    fn positive_control_over_ceiling_game_event_is_refused() {
        // Router level: the source's registered ceiling refuses.
        let (server, executed) = armed_rig(50);
        let error = server
            .game_ingest(&line("pulse", "hit", 0.51, 1), 0)
            .unwrap_err();
        assert!(error.message.contains("over_ceiling"), "{}", error.message);
        assert!(server.game_tick(0).unwrap().is_empty());
        assert!(executed.lock().unwrap().is_empty());
        // Gate level: under the source ceiling but over the operator's
        // global intensity ceiling, decide() refuses — never clamps.
        let (server, executed) = rig(Config {
            intensity_ceiling: 5,
            game: game_config(100),
            ..Config::default()
        });
        server.arm(&json!({}), &mut None).unwrap();
        server
            .game_ingest(&line("threshold_stop", "arousal", 0.5, 1), 0)
            .unwrap();
        server
            .game_ingest(&line("set", "scene.intensity", 1.0, 2), 0)
            .unwrap();
        let report = server.game_tick(0).unwrap();
        assert_eq!(report.len(), 1);
        assert_eq!(report[0]["gate"]["decision"], "deny");
        assert_eq!(report[0]["error"]["code"], "over_ceiling");
        assert!(executed.lock().unwrap().is_empty());
        assert!(!server.output_active());
    }

    #[test]
    fn positive_control_disarmed_game_event_produces_silence() {
        let (server, executed) = rig(Config {
            game: game_config(100),
            ..Config::default()
        });
        server
            .game_ingest(&line("threshold_stop", "arousal", 0.5, 1), 0)
            .unwrap();
        server
            .game_ingest(&line("pulse", "hit", 1.0, 2), 0)
            .unwrap();
        server
            .game_ingest(&line("set", "scene.intensity", 1.0, 3), 0)
            .unwrap();
        let report = server.game_tick(0).unwrap();
        // Both events land on one (device, function) and combine by
        // maximum into a single emission — which the gate denies.
        assert_eq!(report.len(), 1);
        for entry in &report {
            assert_eq!(entry["gate"]["decision"], "deny");
            assert_eq!(entry["error"]["code"], "not_armed");
        }
        assert!(executed.lock().unwrap().is_empty());
        assert!(!server.output_active());
    }

    #[test]
    fn master_off_by_default_game_is_refused_before_any_state() {
        let (server, _) = rig(Config::default());
        let error = server
            .game_ingest(&line("pulse", "hit", 1.0, 1), 0)
            .unwrap_err();
        assert!(error.message.contains("game_disabled"), "{}", error.message);
    }

    #[test]
    fn unregistered_game_source_is_refused_by_name() {
        let (server, executed) = armed_rig(100);
        let stranger = r#"{"spec":"ache.game/v1","source":"stranger","kind":"pulse","name":"hit","value":1,"t_ms":1}"#;
        let error = server.game_ingest(stranger, 0).unwrap_err();
        assert!(
            error.message.contains("unregistered_source"),
            "{}",
            error.message
        );
        assert!(executed.lock().unwrap().is_empty());
    }

    #[test]
    fn stop_forgets_held_game_state_and_rearm_does_not_resume_it() {
        let (server, executed) = armed_rig(100);
        server
            .game_ingest(&line("threshold_stop", "arousal", 0.5, 1), 0)
            .unwrap();
        server
            .game_ingest(&line("set", "scene.intensity", 1.0, 2), 0)
            .unwrap();
        assert_eq!(server.game_tick(0).unwrap().len(), 1);
        server.stop().unwrap();
        server.arm(&json!({}), &mut None).unwrap();
        assert!(server.game_tick(100).unwrap().is_empty());
        assert!(server.game_tick(500).unwrap().is_empty());
        assert_eq!(executed.lock().unwrap().len(), 1);
    }

    // --- wave-2 review regressions --------------------------------------

    fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
        let start = std::time::Instant::now();
        while !done() {
            assert!(
                start.elapsed() < std::time::Duration::from_secs(15),
                "timed out waiting for {what}"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    #[test]
    fn proposal_extracted_before_a_stop_cannot_emit_after_rearm() {
        // F-1: the tick extracts a proposal; a stop lands before the
        // emission takes the output lock; the operator re-arms. The
        // gate's fresh snapshot now says "armed" — but the proposal
        // predates the stop and must not emit.
        let (server, executed) = armed_rig(100);
        server
            .game_ingest(&line("threshold_stop", "arousal", 0.5, 1), 0)
            .unwrap();
        server
            .game_ingest(&line("set", "scene.intensity", 1.0, 2), 0)
            .unwrap();
        let (epoch, outputs) = {
            let mut router = server.game.lock().unwrap();
            let outputs = router.tick(0).unwrap();
            (router.epoch(), outputs)
        };
        assert_eq!(outputs.len(), 1);
        server.stop().unwrap();
        server.arm(&json!({}), &mut None).unwrap();
        let (entry, _dropped) = server.game_emit(&outputs[0], epoch);
        assert_eq!(
            entry["gate"]["decision"], "deny",
            "a pre-stop proposal must be refused after re-arm: {entry}"
        );
        assert!(
            executed.lock().unwrap().is_empty(),
            "nothing may reach the device"
        );
    }

    #[test]
    fn game_output_does_not_feed_the_watchdog() {
        // F-4: the operator has been silent past the watchdog window.
        // A game emission succeeding in the meantime is the game
        // renewing its own output — it must not reset the operator
        // silence clock, so the watchdog still trips.
        let (server, executed) = armed_rig(100);
        server.lock_state().backdate_activity(6);
        server
            .game_ingest(&line("threshold_stop", "arousal", 0.5, 1), 0)
            .unwrap();
        server
            .game_ingest(&line("set", "scene.intensity", 1.0, 2), 0)
            .unwrap();
        assert_eq!(server.game_tick(0).unwrap().len(), 1);
        assert_eq!(executed.lock().unwrap().len(), 1);
        assert!(
            server.trip_watchdog(),
            "game output is not operator activity; the watchdog must trip"
        );
        assert_eq!(server.status()["watchdog_trips"], 1);
    }

    #[test]
    fn program_completion_forgets_held_game_state() {
        // F-2: a program runs to completion — its worker teardown
        // zeroes the providers and disarms, and must also drain the
        // input routers. Held game state must not go live again on
        // the next arm.
        let (server, executed) = armed_rig(100);
        server
            .game_ingest(&line("threshold_stop", "arousal", 0.5, 1), 0)
            .unwrap();
        server
            .game_ingest(&line("set", "scene.intensity", 1.0, 2), 0)
            .unwrap();
        let pattern = json!({"format": "ache.pattern/v1", "id": "wave2probe", "function": "Generic",
            "sections": [{"blocks": [
                {"kind": "linear", "bottom": 0, "top": 100, "duration_ms": 100},
                {"kind": "sine", "bottom": 20, "top": 80, "duration_ms": 100, "speed": 2.0}
            ]}], "loop": "once"});
        server
            .program_load("pattern", &pattern, None, None)
            .unwrap();
        let session = json!({"format": "ache.session/v1", "id": "wave2probe-session", "duration_ms": 200,
            "bindings": [{"id": "m", "device": "buttplug:1", "function": "Vibrate",
            "source": {"pattern": "wave2probe"}}]});
        server
            .program_load("session", &session, None, None)
            .unwrap();
        server
            .program_run(
                ProgramSpec {
                    session: Some("wave2probe-session"),
                    pattern: None,
                    pack: None,
                    device: None,
                    function: None,
                },
                &json!({"session": "wave2probe-session"}),
                &mut None,
            )
            .unwrap();
        wait_until("program completion disarms", || {
            !server.lock_state().armed()
        });
        let before = executed.lock().unwrap().len();
        server.arm(&json!({}), &mut None).unwrap();
        assert!(
            server.game_tick(100).unwrap().is_empty(),
            "held game state survived the program teardown"
        );
        assert_eq!(executed.lock().unwrap().len(), before);
    }

    #[test]
    fn score_completion_forgets_held_game_state() {
        // F-2, the score worker's completion branch: same obligation.
        let (server, executed) = armed_rig(100);
        server
            .game_ingest(&line("threshold_stop", "arousal", 0.5, 1), 0)
            .unwrap();
        server
            .game_ingest(&line("set", "scene.intensity", 1.0, 2), 0)
            .unwrap();
        let parts = [ScorePart {
            device: "buttplug:1".into(),
            segments: vec![crate::decide::ScoreSegment {
                action: "Vibrate".into(),
                level: 5,
                duration: 1,
            }],
        }];
        server.start_score(&parts).unwrap();
        wait_until("score completion disarms", || !server.lock_state().armed());
        let before = executed.lock().unwrap().len();
        server.arm(&json!({}), &mut None).unwrap();
        assert!(
            server.game_tick(100).unwrap().is_empty(),
            "held game state survived the score teardown"
        );
        assert_eq!(executed.lock().unwrap().len(), before);
    }

    // --- sub-second pulse shaping (Owner ruling 2026-12-02) -----------

    fn line_ms(kind: &str, name: &str, value: f64, t_ms: u64, duration_ms: u64) -> String {
        format!(
            r#"{{"spec":"ache.game/v1","source":"beat-game","kind":"{kind}","name":"{name}","value":{value},"t_ms":{t_ms},"duration_ms":{duration_ms}}}"#
        )
    }

    fn func_ms(feature: &str, strength: i64, time_ms: i64) -> AllowedOutput {
        AllowedOutput::Function {
            feature: feature.into(),
            strength,
            time_ms,
            toy: "buttplug:1".into(),
            clamped: false,
        }
    }

    #[test]
    fn subsecond_pulse_emits_with_its_shaped_duration_through_the_gate() {
        let (server, executed) = armed_rig(100);
        server
            .game_ingest(&line("threshold_stop", "arousal", 0.5, 1), 0)
            .unwrap();
        server
            .game_ingest(&line_ms("pulse", "hit", 0.5, 2, 250), 0)
            .unwrap();
        assert!(executed.lock().unwrap().is_empty(), "ingest never sends");
        let report = server.game_tick(0).unwrap();
        assert_eq!(report.len(), 1);
        assert_eq!(report[0]["gate"]["decision"], "allow");
        assert_eq!(report[0]["effective"]["time_ms"], 250);
        assert_eq!(*executed.lock().unwrap(), vec![func_ms("Vibrate", 10, 250)]);
        assert!(server.output_active());
    }

    #[test]
    fn subsecond_pulse_over_the_ceiling_still_refuses_outright() {
        // Router level: over the source's registered ceiling, the
        // shaped event is refused at ingest by name.
        let (server, executed) = armed_rig(50);
        let error = server
            .game_ingest(&line_ms("pulse", "hit", 0.51, 1, 250), 0)
            .unwrap_err();
        assert!(error.message.contains("over_ceiling"), "{}", error.message);
        assert!(server.game_tick(0).unwrap().is_empty());
        assert!(executed.lock().unwrap().is_empty());
        // Gate level: inside the source ceiling but over the
        // operator's intensity ceiling, decide() refuses the shaped
        // emission outright — zero commands, nothing clamped.
        let (server, executed) = rig(Config {
            intensity_ceiling: 5,
            game: game_config(100),
            ..Config::default()
        });
        server.arm(&json!({}), &mut None).unwrap();
        server
            .game_ingest(&line("threshold_stop", "arousal", 0.5, 1), 0)
            .unwrap();
        server
            .game_ingest(&line_ms("pulse", "hit", 1.0, 2, 250), 0)
            .unwrap();
        let report = server.game_tick(0).unwrap();
        assert_eq!(report.len(), 1);
        assert_eq!(report[0]["gate"]["decision"], "deny");
        assert_eq!(report[0]["error"]["code"], "over_ceiling");
        assert!(executed.lock().unwrap().is_empty());
        assert!(!server.output_active());
    }

    #[test]
    fn subsecond_pulse_while_disarmed_produces_silence() {
        let (server, executed) = rig(Config {
            game: game_config(100),
            ..Config::default()
        });
        server
            .game_ingest(&line("threshold_stop", "arousal", 0.5, 1), 0)
            .unwrap();
        server
            .game_ingest(&line_ms("pulse", "hit", 1.0, 2, 250), 0)
            .unwrap();
        let report = server.game_tick(0).unwrap();
        assert_eq!(report.len(), 1);
        assert_eq!(report[0]["gate"]["decision"], "deny");
        assert_eq!(report[0]["error"]["code"], "not_armed");
        assert!(executed.lock().unwrap().is_empty());
        assert!(!server.output_active());
    }

    // --- G1: Strobe -> ache.game/v1 end-to-end gate ---------------------
    //
    // Fixture provenance: Strobe's real emitted streams, generated by
    // its own rig test from the real chart (source: Strobe repo G1
    // fixture generator, crates/strobe-game/tests/ache_fixtures.rs),
    // copied byte-exact into mcp/tests/fixtures/:
    //   strobe-chart-tier1.jsonl
    //     sha256 279567fd5946668a9e24327cda676ceb4464cd2e7920845a6c8dfa11b63e2955
    //   strobe-chart-tier4.jsonl
    //     sha256 a8b93c6980f3731abed620a1c36f1925a8340299ea92b210109cb6668c4bddce
    const STROBE_TIER1: &str = include_str!("../tests/fixtures/strobe-chart-tier1.jsonl");
    const STROBE_TIER4: &str = include_str!("../tests/fixtures/strobe-chart-tier4.jsonl");

    /// The G1 operator shape: Strobe registered at gain 100 with one
    /// `set` mapping, scene.intensity -> the mock toy's Vibrate at
    /// max_strength 20.
    fn strobe_config(ceiling_percent: u8) -> GameConfig {
        GameConfig {
            enabled: true,
            tick_ms: 100,
            socket: None,
            sources: vec![SourceRegistration {
                id: "strobe".into(),
                gain_percent: 100,
                ceiling_percent,
            }],
            mappings: vec![Mapping {
                source: "strobe".into(),
                event: "scene.intensity".into(),
                kind: Kind::Set,
                device: "buttplug:1".into(),
                function: "Vibrate".into(),
                max_strength: 20,
                threshold_percent: 90,
            }],
        }
    }

    fn strobe_rig(ceiling_percent: u8) -> Rig {
        let rig = rig(Config {
            game: strobe_config(ceiling_percent),
            ..Config::default()
        });
        rig.0.arm(&json!({}), &mut None).unwrap();
        rig
    }

    fn strobe_value(line: &str) -> f64 {
        serde_json::from_str::<serde_json::Value>(line).unwrap()["value"]
            .as_f64()
            .unwrap()
    }

    /// The strength ache's scaling licenses for one stream value
    /// under the G1 operator shape (gain 100, max_strength 20):
    /// round(value * 20), in the router's milli arithmetic.
    fn strobe_strength(value: f64) -> i64 {
        let milli = (value * 1000.0).round() as i64;
        (milli * 20 + 500) / 1000
    }

    fn vibrate_strengths(executed: &Arc<Mutex<Vec<AllowedOutput>>>) -> Vec<i64> {
        executed
            .lock()
            .unwrap()
            .iter()
            .map(|output| match output {
                AllowedOutput::Function {
                    strength,
                    toy,
                    feature,
                    ..
                } => {
                    assert_eq!(toy, "buttplug:1");
                    assert_eq!(feature, "Vibrate");
                    *strength
                }
                other => panic!("unexpected output {other:?}"),
            })
            .collect()
    }

    #[test]
    fn strobe_stream_plays_through_the_gate() {
        let (server, executed) = strobe_rig(100);
        let lines: Vec<&str> = STROBE_TIER1.lines().collect();
        assert_eq!(lines.len(), 128);
        let mut last_now_ms = 0_u64;
        for (index, line) in lines.iter().enumerate() {
            let now_ms = index as u64 * 125;
            last_now_ms = now_ms;
            server.game_ingest(line, now_ms).unwrap();
            let seen_before = vibrate_strengths(&executed).len();
            server.game_tick(now_ms).unwrap();
            // (c) Every emission at this step is exactly the strength
            // the current stream value licenses -- nothing above it,
            // ever.
            let licensed = strobe_strength(strobe_value(line));
            for strength in &vibrate_strengths(&executed)[seen_before..] {
                assert_eq!(*strength, licensed, "line {}: {line}", index + 1);
            }
        }
        let strengths = vibrate_strengths(&executed);
        // (a) The tier-1 peak (0.15) caps every strength at
        // round(0.15 * 20) = 3.
        assert!(
            strengths.iter().all(|strength| *strength <= 3),
            "{strengths:?}"
        );
        // (b) The peak actually played.
        assert!(strengths.contains(&3), "{strengths:?}");
        // The stream's own stop is an explicit zero, and it played.
        assert_eq!(strengths.last(), Some(&0), "{strengths:?}");
        // (d) Silence decay. The fixture ends on that explicit zero,
        // so decay is proven on a re-trigger: hold the tier-1 peak
        // with no further event and let ache's receive clock run
        // past the 500 ms silence window.
        let retrigger_now = last_now_ms + 600;
        server.game_tick(retrigger_now).unwrap();
        assert_eq!(
            vibrate_strengths(&executed),
            strengths,
            "silence after a zero must not re-sound anything"
        );
        server
            .game_ingest(
                r#"{"spec":"ache.game/v1","source":"strobe","kind":"set","name":"scene.intensity","value":0.15,"t_ms":1016000}"#,
                retrigger_now,
            )
            .unwrap();
        server.game_tick(retrigger_now + 100).unwrap();
        assert_eq!(vibrate_strengths(&executed).last(), Some(&3));
        let sounded = vibrate_strengths(&executed).len();
        server.game_tick(retrigger_now + 700).unwrap();
        let after = vibrate_strengths(&executed);
        assert_eq!(after.len(), sounded + 1, "decay must emit exactly one zero");
        assert_eq!(after.last(), Some(&0), "{after:?}");
    }

    #[test]
    fn strobe_stream_over_ceiling_events_refused_by_name() {
        let (server, executed) = strobe_rig(50);
        let lines: Vec<&str> = STROBE_TIER4.lines().collect();
        assert_eq!(lines.len(), 128);
        let mut refused = 0_usize;
        let mut admitted = 0_usize;
        for (index, line) in lines.iter().enumerate() {
            let now_ms = index as u64 * 125;
            let value = strobe_value(line);
            match server.game_ingest(line, now_ms) {
                Ok(()) => {
                    admitted += 1;
                    assert!(value <= 0.5, "admitted over-ceiling {value}: {line}");
                }
                Err(error) => {
                    refused += 1;
                    assert!(value > 0.5, "refused in-ceiling {value}: {line}");
                    assert!(error.message.contains("over_ceiling"), "{}", error.message);
                }
            }
            server.game_tick(now_ms).unwrap();
            // Refused beats are refused, not clamped: nothing over
            // the ceiling's licensed strength (0.5 * 20 = 10) sounds.
            assert!(
                vibrate_strengths(&executed)
                    .iter()
                    .all(|strength| *strength <= 10),
                "line {}",
                index + 1
            );
        }
        // The planted control: 44 of Strobe's own tier-4 beats sit
        // over a 50% operator ceiling.
        assert_eq!(refused, 44);
        assert_eq!(admitted, 84);
    }

    #[test]
    fn planted_over_ceiling_event_refused_by_name() {
        let line = r#"{"spec":"ache.game/v1","source":"strobe","kind":"set","name":"scene.intensity","value":0.9,"t_ms":1}"#;
        let (server, executed) = strobe_rig(50);
        let error = server.game_ingest(line, 0).unwrap_err();
        assert_eq!(
            error.message,
            "game refused (over_ceiling): source \"strobe\" value 900/1000 exceeds its registered ceiling 500/1000"
        );
        assert!(executed.lock().unwrap().is_empty());
        // The identical line under a 100% ceiling is admitted.
        let (server, _executed) = strobe_rig(100);
        server.game_ingest(line, 0).unwrap();
    }
}

// --- A3 play-time law gates --------------------------------------------

#[cfg(test)]
mod a3_tests {
    use super::*;
    use crate::decide::AxisLimit;
    use crate::provider::FakeButtplug;
    use crate::provider_tcode::{DeviceKind, RecordingLink};
    use crate::transport::from_config;

    const OPEN: [AxisLimit; 6] = [AxisLimit {
        min: 0,
        max: 100,
        max_step: 100,
    }; 6];

    struct A3Rig {
        server: Server,
        executed: Arc<Mutex<Vec<AllowedOutput>>>,
        zeros: Arc<Mutex<u32>>,
    }

    fn a3_rig(ceiling: u8) -> A3Rig {
        let config = Config {
            intensity_ceiling: ceiling,
            ..Config::default()
        };
        let fixture = FakeButtplug::new();
        let executed = fixture.executed_log();
        let zeros = fixture.zero_log();
        let link = RecordingLink::new();
        let tcode = TcodeProvider::new("mock", DeviceKind::Sr6, OPEN, Box::new(link));
        let transport = from_config(&config);
        let server = Server::new(config, transport)
            .with_buttplug(Box::new(fixture))
            .with_tcode(tcode);
        A3Rig {
            server,
            executed,
            zeros,
        }
    }

    fn call(server: &Server, name: &str, arguments: Value) -> (Value, bool) {
        let result = server
            .dispatch_call(name, Some(arguments))
            .expect("no protocol error");
        let text = result["content"][0]["text"].as_str().unwrap();
        (
            serde_json::from_str(text).unwrap(),
            result["isError"].as_bool().unwrap(),
        )
    }

    fn ok(server: &Server, name: &str, arguments: Value) -> Value {
        let (value, is_error) = call(server, name, arguments);
        assert!(!is_error, "{name} failed: {value}");
        value
    }

    fn wait_for(what: &str, limit_ms: u64, mut done: impl FnMut() -> bool) {
        let start = Instant::now();
        while !done() {
            assert!(
                start.elapsed() < Duration::from_millis(limit_ms),
                "timed out waiting for {what}"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn program(server: &Server) -> Value {
        ok(server, "lovense_status", json!({}))["program"].clone()
    }

    fn wait_program_end(server: &Server) {
        wait_for("program end", 6_000, || program(server)["running"] == false);
    }

    /// A square-step pattern: exact percent steps, 500 ms each by
    /// default shape of the caller's (percent, ms) list.
    fn square_pattern(id: &str, steps: &[(u8, u64)]) -> Value {
        let blocks: Vec<Value> = steps
            .iter()
            .map(|(top, ms)| json!({"kind": "square", "top": top, "duration_ms": ms}))
            .collect();
        json!({"format": "ache.pattern/v1", "id": id, "function": "Vibrate",
            "sections": [{"blocks": blocks}], "loop": "once"})
    }

    /// The gate-visible transcript: Function strengths executed
    /// on one device, in order.
    fn strengths_for(rig: &A3Rig, device: &str) -> Vec<i64> {
        rig.executed
            .lock()
            .unwrap()
            .iter()
            .filter_map(|plan| match plan {
                AllowedOutput::Function {
                    toy,
                    strength,
                    feature,
                    ..
                } if toy == device && feature == "Vibrate" => Some(*strength),
                _ => None,
            })
            .collect()
    }

    /// PLAN.md A3 gate 1 + gate 3: a pattern with one over-ceiling
    /// step. At load, the advisory names the step. At run, the run
    /// stops at exactly that step: zero emissions after it, a
    /// synchronous zero, the master latched off, and a refusal
    /// artefact naming step, lane, value, and `over_ceiling`.
    /// No-skip proof: the refused step is followed by zero further
    /// steps, ever.
    #[test]
    fn over_ceiling_step_stops_the_run_at_exactly_that_step() {
        let rig = a3_rig(12);
        let loaded = ok(
            &rig.server,
            "ache_program_load",
            json!({"kind": "pattern", "spec": square_pattern("a3p", &[(50, 500), (100, 500), (50, 500)])}),
        );
        // Advisory: the 100% step implies strength 20 on the
        // Vibrate gate scale (max 20); the ceiling is 12. Sampled
        // on the 250 ms grid, the over steps are 2 and 3.
        let advisories = loaded["advisories"].as_array().expect("advisory present");
        assert_eq!(advisories.len(), 2, "{advisories:?}");
        assert_eq!(advisories[0]["step"], 2);
        assert_eq!(advisories[0]["t_ms"], 500);
        assert_eq!(advisories[0]["percent"], 100);
        assert_eq!(advisories[0]["strength"], 20);

        ok(&rig.server, "lovense_arm", json!({}));
        ok(
            &rig.server,
            "ache_program_run",
            json!({"pattern": "a3p", "device": "buttplug:0"}),
        );
        wait_program_end(&rig.server);
        let report = program(&rig.server);
        assert!(
            report["stop_reason"]
                .as_str()
                .unwrap()
                .starts_with("gate_denied: over_ceiling"),
            "{report}"
        );
        let refusal = &report["refusal"];
        assert_eq!(refusal["t_ms"], 500, "{refusal}");
        assert_eq!(
            refusal["step"], 1,
            "one prior emission on the lane: {refusal}"
        );
        assert_eq!(refusal["lane"], "main");
        assert_eq!(refusal["device"], "buttplug:0");
        assert_eq!(refusal["feature"], "Vibrate");
        assert_eq!(refusal["percent"], 100);
        assert_eq!(refusal["value"], 20);
        assert_eq!(refusal["code"], "over_ceiling");
        // Exactly the in-ceiling first step was emitted; the
        // refused step and everything after it never were.
        assert_eq!(strengths_for(&rig, "buttplug:0"), vec![10]);
        // A synchronous zero accompanied the halt, and the master
        // latched off.
        assert!(
            *rig.zeros.lock().unwrap() >= 1,
            "the halt zeroes synchronously"
        );
        let status = ok(&rig.server, "lovense_status", json!({}));
        assert_eq!(status["armed"], false, "the master is latched off");
        // No-skip proof: well past the pattern's full duration,
        // the transcript has not grown.
        std::thread::sleep(Duration::from_millis(800));
        assert_eq!(strengths_for(&rig, "buttplug:0"), vec![10]);
    }

    /// PLAN.md A3 gate 1 control: the same pattern shape with the
    /// peak inside the ceiling runs to completion — and under a
    /// ceiling of 20 the original pattern loads with no advisory
    /// and also completes, emitting every step.
    #[test]
    fn within_ceiling_patterns_run_to_completion() {
        // Peak inside the ceiling (12): 50% of 20 = 10 throughout.
        let rig = a3_rig(12);
        let loaded = ok(
            &rig.server,
            "ache_program_load",
            json!({"kind": "pattern", "spec": square_pattern("a3ok", &[(50, 500), (50, 500), (50, 500)])}),
        );
        assert!(
            loaded.get("advisories").is_none(),
            "nothing over the ceiling, no advisory: {loaded}"
        );
        ok(&rig.server, "lovense_arm", json!({}));
        ok(
            &rig.server,
            "ache_program_run",
            json!({"pattern": "a3ok", "device": "buttplug:0"}),
        );
        wait_program_end(&rig.server);
        let report = program(&rig.server);
        assert_eq!(report["stop_reason"], "session_duration", "{report}");
        assert!(
            report.get("refusal").is_none(),
            "no refusal artefact: {report}"
        );
        // The constant step emits at t=0 and once more at the
        // 750 ms held-output refresh — two identical emissions,
        // both in-ceiling, and the run completes.
        assert_eq!(strengths_for(&rig, "buttplug:0"), vec![10, 10]);

        // The gate-1 pattern under a ceiling of 20: strength 20 is
        // not over 20, so it loads clean and completes with every
        // step emitted in order.
        let rig = a3_rig(20);
        let loaded = ok(
            &rig.server,
            "ache_program_load",
            json!({"kind": "pattern", "spec": square_pattern("a3p", &[(50, 500), (100, 500), (50, 500)])}),
        );
        assert!(loaded.get("advisories").is_none(), "{loaded}");
        ok(&rig.server, "lovense_arm", json!({}));
        ok(
            &rig.server,
            "ache_program_run",
            json!({"pattern": "a3p", "device": "buttplug:0"}),
        );
        wait_program_end(&rig.server);
        let report = program(&rig.server);
        assert_eq!(report["stop_reason"], "session_duration", "{report}");
        assert_eq!(strengths_for(&rig, "buttplug:0"), vec![10, 20, 10]);
    }

    /// PLAN.md A3 gate 2: a pattern authored and loaded under a
    /// wide ceiling, run after the operator lowers the config
    /// ceiling, refuses at the first newly-over-ceiling step —
    /// play-time gating, not load-time. The two loads produce the
    /// identical frozen pattern (same hash): only the live
    /// ceiling changed.
    #[test]
    fn lowered_ceiling_refuses_at_play_time_not_load_time() {
        let spec = square_pattern("a3p", &[(50, 500), (100, 500), (50, 500)]);
        let wide = a3_rig(20);
        let wide_load = ok(
            &wide.server,
            "ache_program_load",
            json!({"kind": "pattern", "spec": spec.clone()}),
        );
        assert!(wide_load.get("advisories").is_none());

        let lowered = a3_rig(12);
        let lowered_load = ok(
            &lowered.server,
            "ache_program_load",
            json!({"kind": "pattern", "spec": spec}),
        );
        assert_eq!(
            lowered_load["hash"], wide_load["hash"],
            "the identical frozen pattern in both worlds"
        );
        ok(&lowered.server, "lovense_arm", json!({}));
        ok(
            &lowered.server,
            "ache_program_run",
            json!({"pattern": "a3p", "device": "buttplug:0"}),
        );
        wait_program_end(&lowered.server);
        let report = program(&lowered.server);
        let refusal = &report["refusal"];
        assert_eq!(refusal["t_ms"], 500, "{refusal}");
        assert_eq!(refusal["step"], 1);
        assert_eq!(refusal["value"], 20);
        assert_eq!(refusal["code"], "over_ceiling");
        assert_eq!(strengths_for(&lowered, "buttplug:0"), vec![10]);
    }

    /// PLAN.md A3 gate 4: a pattern document altered after the
    /// session was loaded (one value changed — a different freeze)
    /// refuses the run by freeze mismatch, with zero emissions.
    /// Control: the unaltered document runs to completion.
    #[test]
    fn freeze_drift_refuses_the_run_before_any_emission() {
        let session = json!({"format": "ache.session/v1", "id": "a3s", "duration_ms": 1500,
            "bindings": [{"id": "main", "device": "buttplug:0", "function": "Vibrate",
                          "source": {"pattern": "a3p"}}]});
        // Control: unaltered members run.
        let rig = a3_rig(20);
        ok(
            &rig.server,
            "ache_program_load",
            json!({"kind": "pattern", "spec": square_pattern("a3p", &[(50, 500), (100, 500), (50, 500)])}),
        );
        ok(
            &rig.server,
            "ache_program_load",
            json!({"kind": "session", "spec": session.clone()}),
        );
        ok(&rig.server, "lovense_arm", json!({}));
        ok(&rig.server, "ache_program_run", json!({"session": "a3s"}));
        wait_program_end(&rig.server);
        assert_eq!(program(&rig.server)["stop_reason"], "session_duration");
        assert_eq!(strengths_for(&rig, "buttplug:0"), vec![10, 20, 10]);

        // Drifted: the pattern document changes after load (the
        // last step's top moves 50 → 51: a new freeze).
        let rig = a3_rig(20);
        let v1 = ok(
            &rig.server,
            "ache_program_load",
            json!({"kind": "pattern", "spec": square_pattern("a3p", &[(50, 500), (100, 500), (50, 500)])}),
        );
        ok(
            &rig.server,
            "ache_program_load",
            json!({"kind": "session", "spec": session}),
        );
        let v2 = ok(
            &rig.server,
            "ache_program_load",
            json!({"kind": "pattern", "spec": square_pattern("a3p", &[(50, 500), (100, 500), (51, 500)])}),
        );
        assert_ne!(
            v1["hash"], v2["hash"],
            "the altered document is a new freeze"
        );
        let (error, is_error) = call(&rig.server, "ache_program_run", json!({"session": "a3s"}));
        assert!(is_error, "the drifted run must refuse: {error}");
        let message = error["error"]["message"].as_str().unwrap();
        assert!(
            message.contains("freeze_mismatch"),
            "the refusal names the freeze mismatch: {message}"
        );
        assert!(
            rig.executed.lock().unwrap().is_empty(),
            "zero emissions on a freeze refusal"
        );
    }

    /// PLAN.md A3 gate 5: multi-lane atomicity. A two-lane
    /// pattern whose second lane is refused stops the first lane
    /// in the same tick window — the transcript shows no
    /// first-lane emission after the refusal, then or later.
    #[test]
    fn two_lane_refusal_stops_the_first_lane_in_the_same_window() {
        let rig = a3_rig(12);
        ok(
            &rig.server,
            "ache_program_load",
            json!({"kind": "pattern", "spec": square_pattern("low", &[(50, 2000)])}),
        );
        ok(
            &rig.server,
            "ache_program_load",
            json!({"kind": "pattern", "spec": square_pattern("spike", &[(50, 500), (100, 500), (50, 1000)])}),
        );
        let session = json!({"format": "ache.session/v1", "id": "duo", "duration_ms": 2000,
        "bindings": [
            {"id": "a", "device": "buttplug:0", "function": "Vibrate", "source": {"pattern": "low"}},
            {"id": "b", "device": "buttplug:1", "function": "Vibrate", "source": {"pattern": "spike"}}
        ]});
        ok(
            &rig.server,
            "ache_program_load",
            json!({"kind": "session", "spec": session}),
        );
        ok(&rig.server, "lovense_arm", json!({}));
        ok(&rig.server, "ache_program_run", json!({"session": "duo"}));
        wait_program_end(&rig.server);
        let report = program(&rig.server);
        let refusal = &report["refusal"];
        assert_eq!(refusal["lane"], "b", "{refusal}");
        assert_eq!(refusal["device"], "buttplug:1");
        assert_eq!(refusal["t_ms"], 500);
        assert_eq!(refusal["code"], "over_ceiling");
        // Each lane emitted exactly its first, in-ceiling step.
        assert_eq!(strengths_for(&rig, "buttplug:0"), vec![10]);
        assert_eq!(strengths_for(&rig, "buttplug:1"), vec![10]);
        // And nothing more, ever: lane A does not ride on.
        std::thread::sleep(Duration::from_millis(800));
        assert_eq!(strengths_for(&rig, "buttplug:0"), vec![10]);
        assert_eq!(strengths_for(&rig, "buttplug:1"), vec![10]);
        let status = ok(&rig.server, "lovense_status", json!({}));
        assert_eq!(status["armed"], false);
    }
}
