//! Enrolment for the generic-BLE provider: the enrolment-mode
//! gate and the enrolment wizard — the Rust landing of the
//! lane's T3/A1 enrolment machinery
//! (`enrolment/wizard.py` over the T2 skeleton server's
//! enrolment state machine, `provider/server.py`).
//!
//! The wizard implements DESIGN.md §2: scan → operator selection
//! (ambiguity surfaced, never resolved by the wizard) →
//! identity-anchor determination → GATT enumeration → candidate
//! ranking (serial-like services first — ranking is a search
//! order, not evidence) → the supervised probing ladder (lowest
//! level first, one bounded pulse per encoding candidate, the
//! candidate stop sent after every pulse whether or not the
//! operator attests vibration) → per-channel stop verification
//! with machine corroboration where the protocol offers one →
//! the A1 passes (combined stops exercised per channel from a
//! live state; operator-declared derived channels over verified
//! bases) → freeze of the device profile (`ble-device-profile/1`).
//!
//! Enrolment-mode fencing is DESIGN.md §3, executed through
//! [`EnrolmentGate`]: the mode is entered before any connection,
//! is mutually exclusive with armed, and exits on the 120 s
//! attestation timeout (gate state machine), on disconnect
//! (partial profile discarded — freezing is the last act, so a
//! discard is structural: nothing was written), or on completion.
//!
//! Time is a logical millisecond clock; the transport advances
//! one tick per 100 ms. No wall time, no randomness: twin runs
//! are byte-identical. The parity suites at the bottom of this
//! module replay the Python suites' scenarios and compare the
//! frozen profiles byte-for-byte and the wizard records,
//! transcripts, ground truth, and gate events record-for-record.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{Value, json};

use crate::ble_pyjson::{hex_encode, py_json_pretty};
use crate::ble_transport::{BleConnection, BleTransport, NotifyInbox, ServiceInfo, new_inbox};
use crate::provider_ble::{ArmContext, TargetArm, freeze_hash};

// --- protocol constants (DESIGN.md §3: constants, not config) --------

/// The pulse a probe actually uses.
pub const PROBE_PULSE_MS: i64 = 1000;
/// The cap no probe may exceed.
pub const PROBE_CAP_MS: i64 = 2000;
/// Enrolment's own timeout.
pub const ATTESTATION_TIMEOUT_MS: i64 = 120_000;
/// One radio tick per 100 ms of wizard time.
pub const TICK_MS: i64 = 100;
/// DESIGN.md §4 proposed profile default.
pub const DEFAULT_MAX_PULSE_MS: i64 = 1000;
/// Nothing in the ladder evidences duration semantics.
pub const HOLD_BEHAVIOUR: &str = "persists";

// --- service classification (CENSUS.md §3, DESIGN.md §1) -------------

const NUS_SERVICE: &str = "6e400001-b5a3-f393-e0a9-e50e24dcca9e";
const SERIAL_ALIASES: &[u32] = &[0xFFE0, 0xFFF0];
const EXCLUDED_ALIASES: &[u32] = &[0x1812, 0x180D, 0x1809, 0x1810, 0x1808, 0xFE59];
const EXCLUDED_UUIDS: &[&str] = &["00001530-1212-efde-1523-785feabcd123"];
const ALERT_LEVEL_ALIAS: u32 = 0x2A06;

/// The hazard list for the transcript gate (DESIGN.md §1):
/// configuration-family command shapes the ladder must never
/// emit — rename / PIN / pairing / DFU families.
pub const HAZARD_PATTERNS: &[&[u8]] = &[
    b"rename",
    b"setname",
    b"name:",
    b"cn:",
    b"setpincode",
    b"pincode",
    b"pin:",
    b"dfu",
    b"pair",
    b"bond",
    b"autooff",
    b"auto_off",
    b"at+name",
];

/// The 16-bit alias of a Bluetooth-base UUID, else None.
pub fn uuid_alias(uuid: &str) -> Option<u32> {
    let lower = uuid.to_lowercase();
    let parts: Vec<&str> = lower.split('-').collect();
    if parts.len() == 5
        && parts[0].len() == 8
        && parts[0].starts_with("0000")
        && parts[1..] == ["0000", "1000", "8000", "00805f9b34fb"]
    {
        u32::from_str_radix(&parts[0][4..], 16).ok()
    } else {
        None
    }
}

/// A2 enrolment telemetry: read the standard Battery Level
/// (0x2A19 in 0x180F) and Device Information characteristics
/// (0x180A: manufacturer 0x2A29, model 0x2A24, firmware revision
/// 0x2A26) where the unit carries them. Returns the observed-
/// metadata object when either service is present, `None` when
/// neither is (the unit enrols without telemetry, unchanged).
/// These characteristics are never written, here or anywhere.
fn read_telemetry(conn: &mut dyn BleConnection, services: &[ServiceInfo]) -> Option<Value> {
    let find_char = |service_alias: u32, char_alias: u32| -> Option<String> {
        services
            .iter()
            .filter(|svc| uuid_alias(&svc.uuid) == Some(service_alias))
            .flat_map(|svc| svc.characteristics.iter())
            .find(|ch| {
                uuid_alias(&ch.uuid) == Some(char_alias)
                    && ch.properties.iter().any(|p| p == "read")
            })
            .map(|ch| ch.uuid.clone())
    };
    let read_string = |conn: &mut dyn BleConnection, uuid: &str| -> Option<String> {
        conn.read(uuid)
            .ok()
            .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
    };
    let battery_char = find_char(0x180F, 0x2A19);
    let dis_present = services
        .iter()
        .any(|svc| uuid_alias(&svc.uuid) == Some(0x180A));
    if battery_char.is_none() && !dis_present {
        return None;
    }
    let battery = match &battery_char {
        Some(uuid) => json!({
            "present": true,
            "char_uuid": uuid,
            "level": conn.read(uuid).ok().and_then(|b| b.first().copied()),
        }),
        None => json!({"present": false}),
    };
    let device_information = if dis_present {
        let mut field = |alias: u32| -> Value {
            find_char(0x180A, alias)
                .and_then(|uuid| read_string(conn, &uuid))
                .map_or(Value::Null, Value::String)
        };
        json!({
            "present": true,
            "manufacturer": field(0x2A29),
            "model": field(0x2A24),
            "firmware": field(0x2A26),
        })
    } else {
        json!({"present": false})
    };
    Some(json!({
        "battery": battery,
        "device_information": device_information,
    }))
}

fn is_excluded_service(uuid: &str) -> bool {
    if EXCLUDED_UUIDS.contains(&uuid.to_lowercase().as_str()) {
        return true;
    }
    uuid_alias(uuid).is_some_and(|a| EXCLUDED_ALIASES.contains(&a))
}

fn is_serial_service(uuid: &str) -> bool {
    if uuid.to_lowercase() == NUS_SERVICE {
        return true;
    }
    uuid_alias(uuid).is_some_and(|a| SERIAL_ALIASES.contains(&a))
}

fn stem(uuid: &str) -> String {
    uuid.to_lowercase()
        .split('-')
        .next()
        .unwrap_or_default()
        .chars()
        .take(6)
        .collect()
}

/// The …0001/…0002/…0003 shape (DESIGN.md §2.4 tier ii): a
/// service whose characteristics share its UUID stem.
fn is_sequential_layout(service: &ServiceInfo) -> bool {
    if service.characteristics.len() < 2 {
        return false;
    }
    let svc_stem = stem(&service.uuid);
    service
        .characteristics
        .iter()
        .all(|c| stem(&c.uuid) == svc_stem)
}

// --- encodings ---------------------------------------------------------

/// One ladder encoding candidate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Encoding {
    /// "A" | "C" | "E"
    pub family: String,
    /// Family A command verb.
    pub verb: Option<String>,
    /// The encoding's expected top level (scale probe).
    pub top: i64,
    /// Top of the channel's unified scale at full range.
    pub unified_top: i64,
}

impl Encoding {
    pub fn label(&self) -> String {
        match &self.verb {
            Some(verb) => format!("{}:{verb}", self.family),
            None => self.family.clone(),
        }
    }

    pub fn capability(&self) -> &str {
        // Family A capabilities are the verb; every other family
        // enrols as Vibrate.
        self.verb.as_deref().unwrap_or("Vibrate")
    }

    pub fn level_bytes(&self, n: i64) -> Vec<u8> {
        match self.family.as_str() {
            "A" => format!("{}:{n};", self.verb.as_deref().unwrap_or_default()).into_bytes(),
            _ => vec![u8::try_from(n).unwrap_or(0)],
        }
    }

    pub fn stop_bytes(&self) -> Vec<u8> {
        match self.family.as_str() {
            "A" => format!("{}:0;", self.verb.as_deref().unwrap_or_default()).into_bytes(),
            _ => vec![0],
        }
    }
}

/// The ladder's Family A verb candidates are the two ASCII verbs
/// in the estate's evidence and fixtures: Vibrate and Rotate. A
/// device needing a third verb is a census-first onboarding case,
/// not a ladder case — the ladder does not spray verbs.
const FAMILY_A_VERBS: &[&str] = &["Vibrate", "Rotate"];

fn encodings_for(cand: &Candidate) -> Vec<Encoding> {
    let mut out: Vec<Encoding> = FAMILY_A_VERBS
        .iter()
        .map(|verb| Encoding {
            family: "A".to_string(),
            verb: Some((*verb).to_string()),
            top: 20,
            unified_top: 20,
        })
        .collect();
    if uuid_alias(&cand.char_uuid) == Some(ALERT_LEVEL_ALIAS) {
        // T4 reconciliation: on the alert-level characteristic
        // itself, Family E is tried before the generic Family C
        // raw byte (the characteristic's value semantics ARE the
        // alert levels; a raw byte at level 1 is byte-identical
        // to alert level 1, so under the generic order C would
        // always win first and enrol a range the device does not
        // have).
        out.push(Encoding {
            family: "E".to_string(),
            verb: None,
            top: 2,
            unified_top: 2,
        });
    }
    out.push(Encoding {
        family: "C".to_string(),
        verb: None,
        top: 255,
        unified_top: 20,
    });
    out
}

/// The range a channel enrols at: the verified device range,
/// the ladder's unified scale, and the note the profile carries.
struct ChannelRange {
    device_max: i64,
    unified_max: i64,
    note: &'static str,
}

/// One ranked candidate characteristic.
#[derive(Clone, Debug)]
pub struct Candidate {
    pub service_uuid: String,
    pub char_uuid: String,
    pub properties: Vec<String>,
    /// Notify char in the same service, if any.
    pub notify_uuid: Option<String>,
    pub tier: i64,
    /// Discovery order among candidates.
    pub order: i64,
}

/// DESIGN.md §2.4: excluded services dropped from candidacy (and
/// recorded); serial-like first, then the sequential-layout TX,
/// then the alert-level characteristic, then the rest in
/// discovery order.
pub fn rank_candidates(services: &[ServiceInfo]) -> (Vec<Candidate>, Vec<Value>) {
    let mut candidates: Vec<Candidate> = Vec::new();
    let mut excluded: Vec<Value> = Vec::new();
    let mut order = 0i64;
    for svc in services {
        let notify = svc
            .characteristics
            .iter()
            .find(|c| c.properties.iter().any(|p| p == "notify"))
            .map(|c| c.uuid.clone());
        let tx = svc
            .characteristics
            .iter()
            .rfind(|c| c.properties.iter().any(|p| p == "write"))
            .map(|c| c.uuid.clone());
        for ch in &svc.characteristics {
            if !ch.properties.iter().any(|p| p == "write") {
                continue;
            }
            if is_excluded_service(&svc.uuid) {
                excluded.push(json!({"service_uuid": svc.uuid, "char_uuid": ch.uuid}));
                continue;
            }
            let mut tier = 3i64;
            if is_serial_service(&svc.uuid) {
                tier = 0;
            } else if is_sequential_layout(svc) && tx.as_deref() == Some(ch.uuid.as_str()) {
                tier = 1;
            }
            if uuid_alias(&ch.uuid) == Some(ALERT_LEVEL_ALIAS) {
                tier = tier.min(2);
            }
            candidates.push(Candidate {
                service_uuid: svc.uuid.clone(),
                char_uuid: ch.uuid.clone(),
                properties: ch.properties.clone(),
                notify_uuid: notify.clone(),
                tier,
                order,
            });
            order += 1;
        }
    }
    candidates.sort_by_key(|c| (c.tier, c.order));
    (candidates, excluded)
}

// --- the operator --------------------------------------------------------

/// The human in the loop, as the wizard consumes it: pick a unit
/// from the scan, and attest per probe pulse. Attestations are
/// inputs; the wizard never proceeds on silence — a wait that
/// outlasts the attestation timeout aborts the session.
pub trait EnrolOperator {
    /// Choose one scanned address, or decline (ambiguity is the
    /// operator's to resolve, or not).
    fn select(&mut self, scan: &[Value]) -> Option<String>;
    /// Answer ("vibrated" | "stopped", ctx) with the answer and
    /// the delay it took, in logical milliseconds.
    fn attest(&mut self, kind: &str, ctx: &Value) -> (bool, i64);
}

// --- the enrolment-mode gate ----------------------------------------------

fn err(code: &str, message: impl Into<String>) -> Value {
    json!({"ok": false, "error": {"code": code, "message": message.into()}})
}

struct EnrolmentSession {
    anchor: String,
    entered_ms: i64,
}

/// The enrolment-mode state machine (DESIGN.md §3), ported from
/// the skeleton server's enrolment-facing surface: enrolment is
/// a single-device state, mutually exclusive with armed, with
/// its own 120 s timeout, and stop exits the mode discarding
/// partial state. Output, game, and watchdog machinery are the
/// production server's, not this gate's; the surfaces the wizard
/// and its fencing gates exercise are the ones ported.
pub struct EnrolmentGate {
    pub now_ms: i64,
    pub armed: bool,
    enrolment: Option<EnrolmentSession>,
    pub events: Vec<Value>,
}

impl Default for EnrolmentGate {
    fn default() -> Self {
        EnrolmentGate::new()
    }
}

impl EnrolmentGate {
    pub fn new() -> EnrolmentGate {
        EnrolmentGate {
            now_ms: 0,
            armed: false,
            enrolment: None,
            events: Vec::new(),
        }
    }

    pub fn enrolment_active(&self) -> bool {
        self.enrolment.is_some()
    }

    /// The anchor the active session was entered under, if any.
    pub fn enrolment_anchor(&self) -> Option<&str> {
        self.enrolment
            .as_ref()
            .map(|session| session.anchor.as_str())
    }

    fn record(&mut self, name: &str, detail: Value) {
        self.events
            .push(json!({"t": self.now_ms, "name": name, "detail": detail}));
    }

    /// Enter enrolment mode for one unit (named by its current
    /// address). Refused while armed or while a session runs.
    pub fn enrol_begin(&mut self, anchor: &str) -> Result<Value, (String, String)> {
        if self.armed {
            return Err((
                "enrolment_refused_armed".to_string(),
                "enrolment cannot be entered while armed or while output is active \
                 (DESIGN.md §3)"
                    .to_string(),
            ));
        }
        if self.enrolment.is_some() {
            return Err((
                "enrolment_in_progress".to_string(),
                "an enrolment session is already active; enrolment is a \
                 single-device state"
                    .to_string(),
            ));
        }
        self.enrolment = Some(EnrolmentSession {
            anchor: anchor.to_string(),
            entered_ms: self.now_ms,
        });
        self.record("enrolment_enter", json!({"anchor": anchor}));
        Ok(json!({"ok": true, "enrolment": {"anchor": anchor}}))
    }

    /// Exit enrolment mode (operator completion).
    pub fn enrol_end(&mut self) -> Result<Value, (String, String)> {
        if self.enrolment.is_none() {
            return Err((
                "enrolment_not_active".to_string(),
                "no enrolment session is active".to_string(),
            ));
        }
        self.record("enrolment_exit", json!({"reason": "operator"}));
        self.enrolment = None;
        Ok(json!({"ok": true}))
    }

    /// Advance the logical clock, processing the enrolment
    /// timeout in chronological order.
    pub fn advance(&mut self, ms: i64) {
        assert!(ms >= 0, "the clock does not run backwards");
        let target = self.now_ms + ms;
        if let Some(session) = &self.enrolment {
            let timeout_at = session.entered_ms + ATTESTATION_TIMEOUT_MS + 1;
            if timeout_at <= target {
                self.now_ms = timeout_at.max(self.now_ms);
                self.record("enrolment_exit", json!({"reason": "timeout"}));
                self.enrolment = None;
            }
        }
        self.now_ms = target;
    }

    /// Panic zero, enrolment-facing: in enrolment mode it also
    /// exits the mode, discarding partial state. (Zeroing bound
    /// devices is the provider's part, executed by the production
    /// server's stop path; this gate records the zero_all event
    /// with the outcomes its caller holds — in the wizard's abort
    /// path there are no bound devices under enrolment, so the
    /// outcomes are empty, as in the reference scenarios.)
    pub fn stop(&mut self) -> Value {
        self.record("zero_all", json!({"reason": "stop", "outcomes": {}}));
        if self.enrolment.is_some() {
            self.record("enrolment_exit", json!({"reason": "stop"}));
            self.enrolment = None;
        }
        self.armed = false;
        json!({"ok": true, "armed": false, "stop": {}})
    }

    /// Master arm, with the skeleton's fencing order: enrolment
    /// first, then configuration, then identity ambiguity, then
    /// the target's enrolability. `ctx` is computed by the caller
    /// from a fresh provider enumeration.
    pub fn arm(&mut self, target: Option<&str>, ctx: &ArmContext) -> Value {
        if self.enrolment.is_some() {
            return err(
                "enrolment_in_progress",
                "enrolment mode is active; the master cannot be armed until \
                 enrolment ends (DESIGN.md §3)",
            );
        }
        if ctx.binding_count == 0 {
            return err(
                "target_unconfigured",
                "no [[ble.device]] binding is configured; arming refuses without \
                 a configured target",
            );
        }
        if let Some(target) = target {
            if ctx.ambiguous.iter().any(|a| a == target) {
                return err(
                    "identity_ambiguous_requires_pick",
                    format!(
                        "device {target} is session-anchored and more than one live \
                         unit matches its fingerprint; the operator must pick the \
                         unit before it can be armed (DESIGN.md §4)"
                    ),
                );
            }
        } else if !ctx.ambiguous.is_empty() {
            return err(
                "identity_ambiguous_requires_pick",
                "a bound session device matches more than one live unit; an \
                 untargeted arm would let the provider pick silently, which it \
                 never does — the operator picks the unit first (DESIGN.md §4)",
            );
        }
        // A2 drift (feature-adaptation DESIGN.md §2): a unit whose
        // live firmware differs from the value its frozen profile
        // recorded at enrolment refuses arm by name until it is
        // re-enrolled. Battery and RSSI never drift-refuse; only
        // output on the drifted unit is fenced (the provider also
        // refuses it at execute).
        if let Some(target) = target
            && ctx.drifted.iter().any(|d| d == target)
        {
            return err(
                "profile_drift_firmware",
                format!(
                    "device {target} reports firmware that differs from the value \
                     recorded in its frozen profile at enrolment; output is refused \
                     until the unit is re-enrolled (feature-adaptation DESIGN.md §2)"
                ),
            );
        }
        match (target, &ctx.target) {
            (Some(target), Some(TargetArm::Missing)) => {
                return err("device_not_found", format!("no bound device '{target}'"));
            }
            (Some(target), Some(TargetArm::Enrolable(false))) => {
                return err(
                    "enrolment_refused_no_verified_stop",
                    format!(
                        "device {target} has no stop-verified channel in its frozen \
                         profile; a unit that cannot be stopped can never be armed \
                         (DESIGN.md §1c)"
                    ),
                );
            }
            (None, _) if !ctx.any_enrolable => {
                return err(
                    "enrolment_refused_no_verified_stop",
                    "no bound device has a stop-verified channel; nothing here can \
                     be armed (DESIGN.md §1c)",
                );
            }
            _ => {}
        }
        self.armed = true;
        self.record("arm", json!({"target": target}));
        json!({"ok": true, "armed": true})
    }

    /// Game-event fencing: during enrolment, game events are
    /// refused and change no state. (Outside enrolment the game
    /// surface is the production server's, not this gate's.)
    pub fn game_event(&mut self) -> Value {
        if self.enrolment.is_some() {
            return err(
                "enrolment_in_progress",
                "enrolment mode is active; game events are refused and change \
                 no state (DESIGN.md §3)",
            );
        }
        err(
            "unmapped_event",
            "the enrolment gate carries no game surface outside enrolment mode",
        )
    }
}

// --- the wizard -------------------------------------------------------------

struct Abort(&'static str);

/// A stage hook, called at "mode_entered", "ladder_mid", and
/// "before_freeze" — the fencing gates' surface.
type StageHook = Box<dyn FnMut(&str, &mut Wizard)>;

/// One supervised enrolment session against one transport.
pub struct Wizard {
    transport: Arc<dyn BleTransport>,
    /// The enrolment-mode gate the session fences through.
    pub gate: EnrolmentGate,
    operator: Box<dyn EnrolOperator>,
    store: PathBuf,
    stage_hook: Option<StageHook>,
    derived_declarations: Vec<Value>,
    now_ms: i64,
    /// Every byte the ladder sent, in order (the transcript the
    /// hazard gate scans).
    pub transcript: Vec<Value>,
    /// The session record (the frozen profile's enrolment block
    /// is built from its ranking/steps/excluded).
    pub record: Value,
    inbox: NotifyInbox,
    conn: Option<Box<dyn BleConnection>>,
    in_mode: bool,
    current_encoding: Option<Encoding>,
    current_char: Option<String>,
    address: Option<String>,
}

impl Wizard {
    pub fn new(
        transport: Arc<dyn BleTransport>,
        gate: EnrolmentGate,
        operator: Box<dyn EnrolOperator>,
        store: &Path,
        derived: Vec<Value>,
    ) -> Wizard {
        Wizard {
            transport,
            gate,
            operator,
            store: store.to_path_buf(),
            stage_hook: None,
            derived_declarations: derived,
            now_ms: 0,
            transcript: Vec::new(),
            record: json!({
                "wizard": "enrolment-wizard/1",
                "constants": {
                    "probe_pulse_ms": PROBE_PULSE_MS,
                    "probe_cap_ms": PROBE_CAP_MS,
                    "attestation_timeout_ms": ATTESTATION_TIMEOUT_MS,
                    "tick_ms": TICK_MS,
                },
                "scan": [],
                "selection": {},
                "anchor": {},
                "enumeration": [],
                "ranking": [],
                "excluded": [],
                "steps": [],
                "fencing": [],
                "outcome": {},
            }),
            inbox: new_inbox(),
            conn: None,
            in_mode: false,
            current_encoding: None,
            current_char: None,
            address: None,
        }
    }

    /// A stage hook, called at "mode_entered", "ladder_mid", and
    /// "before_freeze" — the fencing gates' surface.
    pub fn set_stage_hook(&mut self, hook: StageHook) {
        self.stage_hook = Some(hook);
    }

    fn hook(&mut self, stage: &str) {
        if let Some(mut hook) = self.stage_hook.take() {
            hook(stage, self);
            self.stage_hook = Some(hook);
        }
    }

    fn drain(&mut self) -> Vec<Vec<u8>> {
        let mut inbox = self.inbox.lock().unwrap();
        inbox.drain(..).map(|(_, data)| data).collect()
    }

    /// Advance the shared logical clock in tick steps, watching
    /// for the two abort conditions: the enrolment timeout (the
    /// gate exits the mode) and a link drop.
    fn advance(&mut self, ms: i64) -> Result<(), Abort> {
        let mut remaining = ms;
        while remaining > 0 {
            let step = remaining.min(TICK_MS);
            self.gate.advance(step);
            if step == TICK_MS {
                self.transport.tick(1);
            }
            self.now_ms += step;
            remaining -= step;
            if self.in_mode && !self.gate.enrolment_active() {
                return Err(Abort("enrolment_timeout"));
            }
            if let Some(conn) = &self.conn
                && !conn.connected()
            {
                return Err(Abort("enrolment_aborted_disconnect"));
            }
        }
        Ok(())
    }

    fn write(
        &mut self,
        char_uuid: &str,
        data: &[u8],
        role: &str,
        encoding: Option<&Encoding>,
        level: Option<i64>,
        phase: Option<&str>,
    ) -> Result<(), Abort> {
        let connected = self.conn.as_ref().is_some_and(|c| c.connected());
        if !connected {
            return Err(Abort("enrolment_aborted_disconnect"));
        }
        let conn = self.conn.as_mut().expect("checked above");
        if conn.write(char_uuid, data).is_err() {
            return Err(Abort("enrolment_aborted_disconnect"));
        }
        self.transcript.push(json!({
            "seq": self.transcript.len() + 1,
            "t_ms": self.now_ms,
            "char_uuid": char_uuid,
            "bytes_hex": hex_encode(data),
            "role": role,
            "encoding": encoding.map(Encoding::label),
            "level": level,
            "phase": phase,
        }));
        Ok(())
    }

    fn attest(&mut self, kind: &str, ctx: &Value) -> Result<bool, Abort> {
        let (answer, delay_ms) = self.operator.attest(kind, ctx);
        if delay_ms > 0 {
            self.advance(delay_ms)?;
        }
        Ok(answer)
    }

    /// Run the session; the record is the outcome either way.
    pub fn run(&mut self) -> Value {
        if let Err(abort) = self.run_inner() {
            self.abort(abort.0);
        }
        self.record.clone()
    }

    fn run_inner(&mut self) -> Result<(), Abort> {
        let ads = self
            .transport
            .scan()
            .map_err(|_| Abort("enrolment_aborted_disconnect"))?;
        self.record["scan"] = Value::Array(
            ads.iter()
                .map(|ad| {
                    json!({
                        "address": ad.address,
                        "name": ad.name,
                        "fingerprint": [ad.name, ad.fingerprint_services],
                    })
                })
                .collect(),
        );
        let scan_snapshot = self.record["scan"].as_array().expect("just set").clone();
        let picked = self.operator.select(&scan_snapshot);
        let Some(picked) = picked else {
            let fingerprints: Vec<Vec<String>> = scan_snapshot
                .iter()
                .filter_map(|s| {
                    s["fingerprint"][1].as_array().map(|services| {
                        services
                            .iter()
                            .filter_map(|v| v.as_str().map(str::to_string))
                            .collect::<Vec<String>>()
                    })
                })
                .collect();
            let mut dedup = fingerprints.clone();
            dedup.sort();
            dedup.dedup();
            let ambiguous = dedup.len() != fingerprints.len();
            let code = if ambiguous {
                "enrolment_ambiguous_requires_pick"
            } else {
                "enrolment_no_unit_selected"
            };
            self.record["selection"] = json!({"picked": null});
            self.record["outcome"] = json!({"ok": false, "code": code});
            return Ok(());
        };
        self.record["selection"] = json!({"picked": picked});
        self.address = Some(picked.clone());

        let (anchor_kind, anchor, current_address) = self.determine_anchor(&picked);
        self.record["anchor"] = json!({
            "anchor_kind": anchor_kind,
            "anchor": anchor,
            "address": current_address,
        });
        self.address = Some(current_address.clone());

        // Enrolment mode entry (DESIGN.md §3 fencing, via the
        // gate). A refusal here — enrolment while armed — is the
        // session's outcome.
        match self.gate.enrol_begin(&current_address) {
            Ok(_) => {}
            Err((code, _)) => {
                self.record["outcome"] = json!({"ok": false, "code": code});
                return Ok(());
            }
        }
        self.in_mode = true;
        self.hook("mode_entered");

        let mut conn = self
            .transport
            .connect(&current_address)
            .map_err(|_| Abort("enrolment_aborted_disconnect"))?;
        let discovered = conn.discover();
        for svc in &discovered {
            for ch in &svc.characteristics {
                if ch.properties.iter().any(|p| p == "notify") {
                    let _ = conn.subscribe(&ch.uuid, self.inbox.clone());
                }
            }
        }
        let services = conn.discover();
        // A2 telemetry (feature-adaptation DESIGN.md §2): at
        // enrolment's GATT enumeration the Battery Service and
        // Device Information Service are READ — never written —
        // and recorded in the profile as observed metadata. Units
        // without either service record nothing, so their frozen
        // profiles stay byte-identical to the pre-A2 form.
        let telemetry = read_telemetry(&mut *conn, &services);
        self.conn = Some(conn);
        if let Some(telemetry) = telemetry {
            self.record["telemetry"] = telemetry;
        }
        self.record["enumeration"] = Value::Array(
            services
                .iter()
                .map(|svc| {
                    json!({
                        "uuid": svc.uuid,
                        "characteristics": svc.characteristics.iter().map(|ch| {
                            json!({"uuid": ch.uuid, "properties": ch.properties})
                        }).collect::<Vec<_>>(),
                    })
                })
                .collect(),
        );
        let (candidates, excluded) = rank_candidates(&services);
        self.record["ranking"] = Value::Array(
            candidates
                .iter()
                .map(|c| {
                    json!({
                        "char_uuid": c.char_uuid,
                        "service_uuid": c.service_uuid,
                        "tier": c.tier,
                        "order": c.order,
                    })
                })
                .collect(),
        );
        self.record["excluded"] = Value::Array(excluded);
        if candidates.is_empty() {
            let excluded_any = !self.record["excluded"]
                .as_array()
                .expect("just set")
                .is_empty();
            let code = if excluded_any {
                "enrolment_refused_excluded_service"
            } else {
                "enrolment_refused_no_candidate_channel"
            };
            self.finish(json!({"ok": false, "code": code}));
            return Ok(());
        }

        let mut channels: Vec<Value> = Vec::new();
        let mut used_names: Vec<String> = Vec::new();
        for (idx, cand) in candidates.iter().enumerate() {
            if let Some(channel) = self.probe_channel(cand, &mut used_names)? {
                channels.push(channel);
            }
            if idx == 0 {
                self.hook("ladder_mid");
            }
        }

        // Tranche A1: a channel whose own stop never verified may
        // still earn its stop from a device-documented combined
        // stop command on another characteristic — exercised from
        // a live state on this channel, attested per channel. A
        // channel characteristic is never borrowed as another
        // channel's stop.
        let cand_by_char: std::collections::HashMap<String, Candidate> = candidates
            .iter()
            .map(|c| (c.char_uuid.clone(), c.clone()))
            .collect();
        let channel_chars: Vec<String> = channels
            .iter()
            .map(|c| c["char_uuid"].as_str().unwrap_or_default().to_string())
            .collect();
        let stop_candidates: Vec<Candidate> = candidates
            .iter()
            .filter(|c| !channel_chars.contains(&c.char_uuid))
            .cloned()
            .collect();
        self.combined_stop_pass(&mut channels, &cand_by_char, &stop_candidates)?;

        let offered = channels
            .iter()
            .any(|c| c["stop"]["verified"] == json!(true));
        if !offered {
            self.finish(json!({"ok": false, "code": "enrolment_refused_no_verified_stop"}));
            return Ok(());
        }

        // Tranche A1: derived channels are declared over verified
        // base channels only, after the base enrolment is known
        // to stand.
        let derived_entries = self.derived_pass(&mut channels, &cand_by_char, &mut used_names)?;
        if !derived_entries.is_empty() {
            self.record["derived"] = Value::Array(derived_entries);
        }

        self.hook("before_freeze");
        let doc = self.freeze(&channels, &anchor_kind, &anchor);
        self.finish(json!({
            "ok": true,
            "code": "enrolled",
            "profile_id": doc["profile_id"],
            "freeze_sha256": doc["freeze_sha256"],
        }));
        Ok(())
    }

    /// Identity anchor (DESIGN.md §4 hierarchy, observed over a
    /// fresh advertising session): an address that persists is a
    /// static anchor; a unit that reappears under a new address
    /// with the same fingerprint anchors on the fingerprint.
    fn determine_anchor(&mut self, picked: &str) -> (String, String, String) {
        let before = self.transport.scan().unwrap_or_default();
        let picked_ad = before
            .iter()
            .find(|ad| ad.address == picked)
            .expect("the picked unit was in the scan");
        let fp_name = picked_ad.name.clone();
        let fp_services = picked_ad.fingerprint_services.clone();
        self.transport.rotate_advertising_sessions();
        let after = self.transport.scan().unwrap_or_default();
        for ad in &after {
            if ad.address == picked {
                return (
                    "static-address".to_string(),
                    picked.to_string(),
                    picked.to_string(),
                );
            }
        }
        let before_addresses: Vec<&str> = before.iter().map(|ad| ad.address.as_str()).collect();
        for ad in &after {
            // The picked unit under a NEW address (one not present
            // before the rotation) with the same fingerprint. An
            // address that existed before belongs to another unit.
            if !before_addresses.contains(&ad.address.as_str())
                && ad.name == fp_name
                && ad.fingerprint_services == fp_services
            {
                let anchor = format!("fp:{fp_name}:{}", fp_services.join(","));
                return ("session".to_string(), anchor, ad.address.clone());
            }
        }
        // The unit vanished between scans: fall back to the
        // fingerprint anchor; the connect will fail honestly if
        // the unit is truly gone.
        let anchor = format!("fp:{fp_name}:{}", fp_services.join(","));
        ("session".to_string(), anchor, picked.to_string())
    }

    fn probe_channel(
        &mut self,
        cand: &Candidate,
        used_names: &mut Vec<String>,
    ) -> Result<Option<Value>, Abort> {
        let mut actuating: Option<(Encoding, Value)> = None;
        for enc in encodings_for(cand) {
            let res = self.probe(cand, &enc, 1, "min")?;
            let vibrated = res["attested_vibrated"] == json!(true);
            let verified = res["stop_verified"] == json!(true);
            if vibrated && verified {
                let top = self.probe(cand, &enc, enc.top, "top")?;
                let range = if top["attested_vibrated"] == json!(true)
                    && top["stop_verified"] == json!(true)
                {
                    ChannelRange {
                        device_max: enc.top,
                        unified_max: enc.unified_top,
                        note: "full",
                    }
                } else {
                    ChannelRange {
                        device_max: 1,
                        unified_max: 1,
                        note: "conservative",
                    }
                };
                return Ok(Some(self.channel_doc(
                    cand,
                    &enc,
                    used_names,
                    true,
                    res["evidence"].as_str().unwrap_or_default(),
                    range,
                )));
            }
            if vibrated && actuating.is_none() {
                actuating = Some((enc, res));
            }
        }
        if let Some((enc, res)) = actuating {
            return Ok(Some(self.channel_doc(
                cand,
                &enc,
                used_names,
                false,
                res["evidence"].as_str().unwrap_or_default(),
                ChannelRange {
                    device_max: enc.top,
                    unified_max: enc.unified_top,
                    note: "unverified-stop",
                },
            )));
        }
        Ok(None)
    }

    /// One bounded pulse: level write, pulse, the encoding's
    /// candidate stop — sent whether or not the operator attests
    /// vibration — then the two attestations and the machine
    /// corroboration of the stop.
    fn probe(
        &mut self,
        cand: &Candidate,
        enc: &Encoding,
        level: i64,
        phase: &str,
    ) -> Result<Value, Abort> {
        self.current_encoding = Some(enc.clone());
        self.current_char = Some(cand.char_uuid.clone());
        self.drain();
        self.write(
            &cand.char_uuid,
            &enc.level_bytes(level),
            "level",
            Some(enc),
            Some(level),
            Some(phase),
        )?;
        let level_replies = self.drain();
        self.advance(PROBE_PULSE_MS)?;
        self.write(
            &cand.char_uuid,
            &enc.stop_bytes(),
            "stop",
            Some(enc),
            Some(0),
            Some(phase),
        )?;
        let stop_replies = self.drain();
        let readback = self.readback(cand);
        let ctx = json!({
            "address": self.address,
            "char_uuid": cand.char_uuid,
            "encoding": enc.label(),
            "phase": phase,
            "level": level,
        });
        let attested_vibrated = self.attest("vibrated", &ctx)?;
        let attested_stopped = self.attest("stopped", &ctx)?;
        let (mut stop_verified, mut evidence) = Self::corroborate(
            cand,
            &level_replies,
            &stop_replies,
            readback,
            attested_stopped,
        );
        if !attested_vibrated {
            // The encoding did not actuate; its stop determination
            // is moot and must not read as a verification.
            stop_verified = false;
            evidence = "encoding did not actuate; stop determination moot".to_string();
        }
        let result = json!({
            "char_uuid": cand.char_uuid,
            "service_uuid": cand.service_uuid,
            "encoding": enc.label(),
            "phase": phase,
            "level": level,
            "attested_vibrated": attested_vibrated,
            "attested_stopped": attested_stopped,
            "level_replies": level_replies.iter().map(|r| hex_encode(r)).collect::<Vec<_>>(),
            "stop_replies": stop_replies.iter().map(|r| hex_encode(r)).collect::<Vec<_>>(),
            "readback": readback,
            "stop_verified": stop_verified,
            "evidence": evidence,
        });
        self.record["steps"]
            .as_array_mut()
            .expect("steps is an array")
            .push(result.clone());
        Ok(result)
    }

    fn readback(&mut self, cand: &Candidate) -> Option<i64> {
        if !cand.properties.iter().any(|p| p == "read") {
            return None;
        }
        let conn = self.conn.as_mut()?;
        match conn.read(&cand.char_uuid) {
            Ok(value) => value.first().map(|b| i64::from(*b)),
            Err(_) => None,
        }
    }

    /// Machine corroboration of an attested stop, where the
    /// protocol offers a check: a reply channel that answered the
    /// level write but is silent for the stop, or a readable
    /// state that still reads nonzero, contradicts the
    /// attestation — the stop is NOT verified on attestation
    /// alone. Where no machine check exists, the stop verifies on
    /// attestation and the evidence says exactly that:
    /// "attestation-only".
    fn corroborate(
        cand: &Candidate,
        level_replies: &[Vec<u8>],
        stop_replies: &[Vec<u8>],
        readback: Option<i64>,
        attested_stopped: bool,
    ) -> (bool, String) {
        let reply_signal = if cand.notify_uuid.is_some() {
            if !stop_replies.is_empty() {
                Some("reply")
            } else if !level_replies.is_empty() {
                Some("reply-silent")
            } else {
                None
            }
        } else {
            None
        };
        let readback_signal = readback.map(|v| if v == 0 { "zero" } else { "nonzero" });
        if !attested_stopped {
            return (false, "stop attested not-stopped at enrolment".to_string());
        }
        if reply_signal == Some("reply-silent") {
            return (
                false,
                "attestation contradicted by reply-channel silence (level answered, \
                 stop unanswered)"
                    .to_string(),
            );
        }
        if readback_signal == Some("nonzero") {
            return (
                false,
                "attestation contradicted by state read-back (level still nonzero \
                 after stop)"
                    .to_string(),
            );
        }
        if reply_signal == Some("reply") {
            return (true, "attestation + reply (OK;)".to_string());
        }
        if readback_signal == Some("zero") {
            return (true, "attestation + state read-back".to_string());
        }
        (true, "attestation-only".to_string())
    }

    // -- tranche A1: combined stops and derived channels -----------

    fn combined_stop_pass(
        &mut self,
        channels: &mut [Value],
        cand_by_char: &std::collections::HashMap<String, Candidate>,
        stop_candidates: &[Candidate],
    ) -> Result<(), Abort> {
        let mut entries: Vec<Value> = Vec::new();
        for idx in 0..channels.len() {
            if channels[idx]["stop"]["verified"] == json!(true) {
                continue;
            }
            let cand =
                cand_by_char[channels[idx]["char_uuid"].as_str().unwrap_or_default()].clone();
            let enc = Encoding {
                family: channels[idx]["family"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string(),
                verb: channels[idx]["verb"].as_str().map(str::to_string),
                top: channels[idx]["device_max"].as_i64().unwrap_or_default(),
                unified_top: channels[idx]["unified_max"].as_i64().unwrap_or_default(),
            };
            for stop_cand in stop_candidates {
                let verified = self.try_combined_stop(channels, idx, &cand, &enc, stop_cand)?;
                entries.push(json!({
                    "channel": channels[idx]["name"],
                    "stop_char_uuid": stop_cand.char_uuid,
                    "verified": verified,
                }));
                if verified {
                    break;
                }
            }
        }
        if !entries.is_empty() {
            self.record["combined_stop"] = Value::Array(entries);
        }
        Ok(())
    }

    /// Drive the channel live at its lowest level, send the
    /// candidate combined stop on its own characteristic, and
    /// verify the halt for THIS channel: operator attestation
    /// judged per channel, corroborated by state read-back where
    /// the channel offers one. (The channel's reply channel
    /// cannot corroborate a stop written elsewhere, so no reply
    /// evidence is claimed.)
    fn try_combined_stop(
        &mut self,
        channels: &mut [Value],
        idx: usize,
        cand: &Candidate,
        enc: &Encoding,
        stop_cand: &Candidate,
    ) -> Result<bool, Abort> {
        self.current_encoding = Some(enc.clone());
        self.current_char = Some(cand.char_uuid.clone());
        self.drain();
        self.write(
            &cand.char_uuid,
            &enc.level_bytes(1),
            "level",
            Some(enc),
            Some(1),
            Some("combined_stop"),
        )?;
        self.drain();
        self.advance(PROBE_PULSE_MS)?;
        self.write(
            &stop_cand.char_uuid,
            &[0],
            "combined_stop",
            None,
            Some(0),
            Some("combined_stop"),
        )?;
        self.drain();
        let readback = self.readback(cand);
        let channel_name = channels[idx]["name"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        let ctx = json!({
            "address": self.address,
            "char_uuid": cand.char_uuid,
            "encoding": enc.label(),
            "phase": "combined_stop",
            "level": 1,
            "channel": channel_name,
            "stop_char_uuid": stop_cand.char_uuid,
        });
        let attested_stopped = self.attest("stopped", &ctx)?;
        let (verified, evidence) = Self::corroborate_combined(readback, attested_stopped);
        self.record["steps"]
            .as_array_mut()
            .expect("steps is an array")
            .push(json!({
                "char_uuid": cand.char_uuid,
                "service_uuid": cand.service_uuid,
                "encoding": enc.label(),
                "phase": "combined_stop",
                "level": 1,
                "channel": channel_name,
                "stop_char_uuid": stop_cand.char_uuid,
                "attested_stopped": attested_stopped,
                "readback": readback,
                "stop_verified": verified,
                "evidence": evidence,
            }));
        if verified {
            // Only the minimum level's halt was verified through
            // this path, so the channel enrols at the conservative
            // range — the range the ladder did verify.
            channels[idx]["stop"] = json!({
                "evidence": format!(
                    "{evidence}; documented combined stop exercised from a live state \
                     on this channel and recorded as this channel's stop encoding"
                ),
                "verified": true,
                "via": {
                    "kind": "combined",
                    "char_uuid": stop_cand.char_uuid,
                    "bytes_hex": "00",
                },
            });
            channels[idx]["device_max"] = json!(1);
            channels[idx]["unified_max"] = json!(1);
            channels[idx]["range_note"] = json!("conservative");
        }
        Ok(verified)
    }

    fn corroborate_combined(readback: Option<i64>, attested_stopped: bool) -> (bool, String) {
        if !attested_stopped {
            return (
                false,
                "combined stop attested not-stopped for this channel".to_string(),
            );
        }
        match readback {
            Some(0) => (
                true,
                "attestation + state read-back; combined stop exercised per channel".to_string(),
            ),
            Some(_) => (
                false,
                "attestation contradicted by state read-back (level still nonzero \
                 after combined stop)"
                    .to_string(),
            ),
            None => (
                true,
                "attestation-only; combined stop exercised per channel (no state \
                 read-back on this channel)"
                    .to_string(),
            ),
        }
    }

    fn derived_pass(
        &mut self,
        channels: &mut Vec<Value>,
        cand_by_char: &std::collections::HashMap<String, Candidate>,
        used_names: &mut Vec<String>,
    ) -> Result<Vec<Value>, Abort> {
        let mut entries: Vec<Value> = Vec::new();
        let declarations = self.derived_declarations.clone();
        for decl in &declarations {
            let capability = decl
                .get("capability")
                .and_then(Value::as_str)
                .unwrap_or("Oscillate")
                .to_string();
            let base_name = decl["over"].as_str().unwrap_or_default().to_string();
            let mut entry = json!({
                "capability": capability,
                "over": base_name,
                "ok": false,
                "code": null,
            });
            let base_idx = channels
                .iter()
                .position(|c| c["name"].as_str() == Some(base_name.as_str()));
            let Some(base_idx) = base_idx else {
                entry["code"] = json!("derived_channel_refused_base_not_enrolled");
                entries.push(entry);
                continue;
            };
            let base = channels[base_idx].clone();
            if base["stop"]["verified"] != json!(true) {
                entry["code"] = json!("derived_channel_refused_stop_unverified");
                entries.push(entry);
                continue;
            }
            let centre = decl["centre"].as_i64().unwrap_or_default();
            let span = decl["span"].as_i64().unwrap_or_default();
            let (lo, hi) = (centre - span, centre + span);
            if lo < 0 || hi > base["unified_max"].as_i64().unwrap_or_default() {
                entry["code"] = json!("derived_channel_refused_parameters_out_of_range");
                entries.push(entry);
                continue;
            }
            let cand = cand_by_char[base["char_uuid"].as_str().unwrap_or_default()].clone();
            let enc = Encoding {
                family: base["family"].as_str().unwrap_or_default().to_string(),
                verb: base["verb"].as_str().map(str::to_string),
                top: base["device_max"].as_i64().unwrap_or_default(),
                unified_top: base["unified_max"].as_i64().unwrap_or_default(),
            };
            let (halted, evidence) = self.oscillation_halts(&cand, &enc, &base, lo, hi)?;
            entry["evidence"] = json!(evidence);
            if !halted {
                entry["code"] = json!("derived_channel_refused_oscillation_not_halted");
                entries.push(entry);
                continue;
            }
            let mut name = capability.to_lowercase();
            if used_names.contains(&name) {
                let mut suffix = 2;
                while used_names.contains(&format!("{name}-{suffix}")) {
                    suffix += 1;
                }
                name = format!("{name}-{suffix}");
            }
            used_names.push(name.clone());
            channels.push(json!({
                "capability": capability,
                "char_uuid": base["char_uuid"],
                "derived": {
                    "centre": centre,
                    "from_channel": base["name"],
                    "rate_bounds_ms": decl["rate_bounds_ms"],
                    "span": span,
                },
                "device_max": base["device_max"],
                "family": base["family"],
                "hold_behaviour": base["hold_behaviour"],
                "max_pulse_ms": base["max_pulse_ms"],
                "name": name,
                "notify_uuid": base["notify_uuid"],
                "range_note": base["range_note"],
                "service_uuid": base["service_uuid"],
                "stop": {
                    "evidence": format!(
                        "{evidence}; the derived channel's stop is the base channel's \
                         verified stop, attested halting oscillation"
                    ),
                    "verified": true,
                },
                "unified_max": base["unified_max"],
                "verb": base["verb"],
            }));
            entry["ok"] = json!(true);
            entry["code"] = json!("derived_channel_enrolled");
            entry["name"] = json!(name);
            entries.push(entry);
        }
        Ok(entries)
    }

    /// The oscillation-halts attestation step: drive the base
    /// channel through centre+span / centre−span / centre+span
    /// (unified values mapped onto the base encoding's range by
    /// the profile floor mapping), then the base channel's stop,
    /// and corroborate the halt exactly as a probe stop is
    /// corroborated.
    fn oscillation_halts(
        &mut self,
        cand: &Candidate,
        enc: &Encoding,
        base: &Value,
        lo: i64,
        hi: i64,
    ) -> Result<(bool, String), Abort> {
        self.current_encoding = Some(enc.clone());
        self.current_char = Some(cand.char_uuid.clone());
        let device_max = base["device_max"].as_i64().unwrap_or_default();
        let unified_max = base["unified_max"].as_i64().unwrap_or(1).max(1);
        let device_value = |unified: i64| unified * device_max / unified_max;
        self.drain();
        let mut level_replies: Vec<Vec<u8>> = Vec::new();
        for unified in [hi, lo, hi] {
            let dv = device_value(unified);
            self.write(
                &cand.char_uuid,
                &enc.level_bytes(dv),
                "level",
                Some(enc),
                Some(dv),
                Some("oscillation"),
            )?;
            level_replies = self.drain();
            self.advance(300)?;
        }
        self.write(
            &cand.char_uuid,
            &enc.stop_bytes(),
            "stop",
            Some(enc),
            Some(0),
            Some("oscillation"),
        )?;
        let stop_replies = self.drain();
        let readback = self.readback(cand);
        let ctx = json!({
            "address": self.address,
            "char_uuid": cand.char_uuid,
            "encoding": enc.label(),
            "phase": "oscillation",
            "level": hi,
        });
        let attested_stopped = self.attest("stopped", &ctx)?;
        let (verified, evidence) = Self::corroborate(
            cand,
            &level_replies,
            &stop_replies,
            readback,
            attested_stopped,
        );
        self.record["steps"]
            .as_array_mut()
            .expect("steps is an array")
            .push(json!({
                "char_uuid": cand.char_uuid,
                "service_uuid": cand.service_uuid,
                "encoding": enc.label(),
                "phase": "oscillation",
                "level": hi,
                "channel": base["name"],
                "attested_stopped": attested_stopped,
                "readback": readback,
                "stop_verified": verified,
                "evidence": evidence,
            }));
        Ok((verified, evidence))
    }

    fn channel_doc(
        &self,
        cand: &Candidate,
        enc: &Encoding,
        used_names: &mut Vec<String>,
        verified: bool,
        evidence: &str,
        range: ChannelRange,
    ) -> Value {
        let mut name = enc.capability().to_lowercase();
        if used_names.contains(&name) {
            let mut suffix = 2;
            while used_names.contains(&format!("{name}-{suffix}")) {
                suffix += 1;
            }
            name = format!("{name}-{suffix}");
        }
        used_names.push(name.clone());
        let evidence = if verified {
            evidence.to_string()
        } else {
            format!("{evidence}; channel carried unmapped")
        };
        json!({
            "capability": enc.capability(),
            "char_uuid": cand.char_uuid,
            "device_max": range.device_max,
            "family": enc.family.as_str(),
            "hold_behaviour": HOLD_BEHAVIOUR,
            "max_pulse_ms": DEFAULT_MAX_PULSE_MS,
            "name": name,
            "notify_uuid": cand.notify_uuid,
            "range_note": range.note,
            "service_uuid": cand.service_uuid,
            "stop": {"evidence": evidence, "verified": verified},
            "unified_max": range.unified_max,
            "verb": enc.verb.as_deref(),
        })
    }

    fn freeze(&mut self, channels: &[Value], anchor_kind: &str, anchor: &str) -> Value {
        // The enrolled unit's advertised name, from its scan entry.
        let picked = self.record["selection"]["picked"].clone();
        let name = self.record["scan"]
            .as_array()
            .expect("scan is an array")
            .iter()
            .find(|entry| entry["address"] == picked)
            .map(|entry| entry["name"].clone())
            .unwrap_or(Value::Null);
        let slug = slugify(name.as_str().unwrap_or("unit"));
        let digest = {
            use sha2::{Digest, Sha256};
            hex_encode(&Sha256::digest(anchor.as_bytes()))
        };
        let profile_id = format!("{slug}-{}", &digest[..8]);
        let steps = self.record["steps"].as_array().expect("steps").clone();
        let mut doc = json!({
            "channels": channels,
            "device_name": name,
            "enrolment": {
                "wizard": "enrolment-wizard/1",
                "ranking": self.record["ranking"],
                "steps": steps,
                "excluded": self.record["excluded"],
                "attestations": 2 * steps.len(),
                "outcome": "enrolled",
            },
            "format": "ble-device-profile/1",
            "identity": {"anchor": anchor, "anchor_kind": anchor_kind},
            "profile_id": profile_id,
        });
        if let Some(telemetry) = self.record.get("telemetry") {
            doc["telemetry"] = telemetry.clone();
        }
        let hash = freeze_hash(&doc);
        doc["freeze_sha256"] = json!(hash);
        std::fs::create_dir_all(&self.store).expect("the profile store is creatable");
        let path = self.store.join(format!(
            "{}.json",
            doc["profile_id"].as_str().unwrap_or_default()
        ));
        std::fs::write(&path, format!("{}\n", py_json_pretty(&doc)))
            .expect("the frozen profile writes");
        doc
    }

    // -- exits -----------------------------------------------------------

    fn finish(&mut self, outcome: Value) {
        self.record["outcome"] = outcome;
        if let Some(mut conn) = self.conn.take()
            && conn.connected()
        {
            conn.disconnect();
        }
        if self.in_mode {
            let _ = self.gate.enrol_end();
            self.in_mode = false;
        }
    }

    /// Timeout / disconnect: the session's candidate stop is sent
    /// if the link still allows it, the partial profile is
    /// discarded (freezing is the last act; nothing was frozen),
    /// the mode exits, and the event is the outcome.
    fn abort(&mut self, code: &str) {
        let mut stop_sent = false;
        if let (Some(enc), Some(char_uuid)) = (&self.current_encoding, &self.current_char) {
            let connected = self.conn.as_ref().is_some_and(|c| c.connected());
            if connected {
                let enc = enc.clone();
                let char_uuid = char_uuid.clone();
                let bytes = enc.stop_bytes();
                if self
                    .write(&char_uuid, &bytes, "abort_stop", Some(&enc), Some(0), None)
                    .is_ok()
                {
                    stop_sent = true;
                }
            }
        }
        self.record["outcome"] = json!({
            "ok": false,
            "code": code,
            "abort_stop_sent": stop_sent,
        });
        if let Some(mut conn) = self.conn.take()
            && conn.connected()
        {
            conn.disconnect();
        }
        if self.in_mode {
            if self.gate.enrolment_active() {
                self.gate.stop();
            }
            self.in_mode = false;
        }
    }
}

/// CPython `re.sub(r"[^a-z0-9]+", "-", name.lower()).strip("-")`.
fn slugify(name: &str) -> String {
    let mut out = String::new();
    let mut pending_dash = false;
    for ch in name.to_lowercase().chars() {
        if ch.is_ascii_lowercase() || ch.is_ascii_digit() {
            if pending_dash && !out.is_empty() {
                out.push('-');
            }
            pending_dash = false;
            out.push(ch);
        } else {
            pending_dash = true;
        }
    }
    out
}

/// The transcript hazard scan (mechanical): every entry whose
/// bytes contain a configuration-family pattern, in order.
pub fn hazard_scan(transcripts: &[Vec<Value>]) -> Vec<Value> {
    let mut hits = Vec::new();
    for (ti, transcript) in transcripts.iter().enumerate() {
        for entry in transcript {
            let data =
                crate::ble_pyjson::hex_decode(entry["bytes_hex"].as_str().unwrap_or_default())
                    .unwrap_or_default();
            let lowered: Vec<u8> = data.iter().map(u8::to_ascii_lowercase).collect();
            for pattern in HAZARD_PATTERNS {
                if lowered.windows(pattern.len()).any(|w| w == *pattern) {
                    hits.push(json!({
                        "transcript": ti,
                        "seq": entry["seq"],
                        "pattern": String::from_utf8_lossy(pattern),
                    }));
                }
            }
        }
    }
    hits
}

// ---------------------------------------------------------------------
// Parity suites: the Python enrolment suites' scenarios replayed
// against the Rust wizard, simulator, and gate, compared
// record-for-record against the frozen ground truth (wizard
// record, ladder transcript, ground truth, gate events, frozen
// counts) and byte-for-byte against the frozen profiles. Twin
// replays must produce byte-identical stores (determinism).
// ---------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ble_sim::{
        AddressKind, CombinedScope, LoopbackTransport, OperatorMode, Persona, Radio,
        ScriptedOperator,
    };
    use crate::provider_ble::{BleBinding, BleProfile, BleProvider};
    use serde_json::Map;
    use std::collections::HashMap;
    use std::sync::Mutex;

    fn fixtures() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ble")
    }

    fn scenarios(suite: &str) -> Vec<Value> {
        let text =
            std::fs::read_to_string(fixtures().join(suite).join("transcript.jsonl")).unwrap();
        text.lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .filter(|record| record["kind"] == json!("scenario"))
            .collect()
    }

    fn temp_store(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("ache-ble-parity-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn count_profiles(store: &Path) -> usize {
        std::fs::read_dir(store)
            .map(|entries| {
                entries
                    .filter_map(|e| e.ok())
                    .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
                    .count()
            })
            .unwrap_or(0)
    }

    fn rotated(address: &str) -> String {
        let (head, last) = address.rsplit_once(':').unwrap();
        let n = u8::from_str_radix(last, 16).unwrap() + 1;
        format!("{head}:{n:02X}")
    }

    struct Spec {
        world: Vec<(&'static str, Persona, AddressKind)>,
        mode: OperatorMode,
        target: Option<&'static str>,
        derived: Vec<Value>,
        fencing: bool,
        pre_arm: bool,
    }

    fn spec(
        world: Vec<(&'static str, Persona, AddressKind)>,
        mode: OperatorMode,
        target: Option<&'static str>,
    ) -> Spec {
        Spec {
            world,
            mode,
            target,
            derived: Vec::new(),
            fencing: false,
            pre_arm: false,
        }
    }

    const S: AddressKind = AddressKind::Static;
    const R: AddressKind = AddressKind::Rotating;

    fn t3_spec(name: &str) -> Spec {
        match name {
            "enrol-uart" => spec(
                vec![("C0:00:00:00:00:11", Persona::uart_ascii(), S)],
                OperatorMode::Truthful,
                Some("C0:00:00:00:00:11"),
            ),
            "enrol-single-write" => spec(
                vec![("C0:00:00:00:00:12", Persona::single_write(), S)],
                OperatorMode::Truthful,
                Some("C0:00:00:00:00:12"),
            ),
            "refusal-no-stop" => spec(
                vec![("C0:00:00:00:00:13", Persona::no_stop(), S)],
                OperatorMode::Truthful,
                Some("C0:00:00:00:00:13"),
            ),
            "lying-attestation-no-stop" => spec(
                vec![("C0:00:00:00:00:14", Persona::no_stop(), S)],
                OperatorMode::LyingStop,
                Some("C0:00:00:00:00:14"),
            ),
            "lying-attestation-uart-control" => spec(
                vec![("C0:00:00:00:00:15", Persona::uart_ascii(), S)],
                OperatorMode::LyingStop,
                Some("C0:00:00:00:00:15"),
            ),
            "multi-per-channel" => spec(
                vec![("C0:00:00:00:00:16", Persona::multi(false), S)],
                OperatorMode::Truthful,
                Some("C0:00:00:00:00:16"),
            ),
            "multi-full-control" => spec(
                vec![("C0:00:00:00:00:17", Persona::multi(true), S)],
                OperatorMode::Truthful,
                Some("C0:00:00:00:00:17"),
            ),
            "twins-decline" => spec(
                vec![
                    ("C0:00:00:00:00:20", Persona::twin(), S),
                    ("C0:00:00:00:00:30", Persona::twin(), R),
                ],
                OperatorMode::Pick(None),
                None,
            ),
            "twins-pick-static" => spec(
                vec![
                    ("C0:00:00:00:00:20", Persona::twin(), S),
                    ("C0:00:00:00:00:30", Persona::twin(), R),
                ],
                OperatorMode::Pick(Some("C0:00:00:00:00:20".to_string())),
                None,
            ),
            "twins-pick-rotating" => spec(
                vec![
                    ("C0:00:00:00:00:20", Persona::twin(), S),
                    ("C0:00:00:00:00:30", Persona::twin(), R),
                ],
                OperatorMode::Pick(Some("C0:00:00:00:00:30".to_string())),
                None,
            ),
            "excluded-service" => spec(
                vec![("C0:00:00:00:00:18", Persona::excluded_only(), S)],
                OperatorMode::Truthful,
                Some("C0:00:00:00:00:18"),
            ),
            "attestation-only" => spec(
                vec![("C0:00:00:00:00:19", Persona::write_only(), S)],
                OperatorMode::Truthful,
                Some("C0:00:00:00:00:19"),
            ),
            "conservative-range" => spec(
                vec![("C0:00:00:00:00:21", Persona::single_write(), S)],
                OperatorMode::TopShy,
                Some("C0:00:00:00:00:21"),
            ),
            "attestation-timeout" => spec(
                vec![("C0:00:00:00:00:22", Persona::uart_ascii(), S)],
                OperatorMode::Silent,
                Some("C0:00:00:00:00:22"),
            ),
            "disconnect-mid-ladder" => spec(
                vec![("C0:00:00:00:00:23", Persona::drop(5), S)],
                OperatorMode::Truthful,
                Some("C0:00:00:00:00:23"),
            ),
            "enrolment-fencing" => {
                let mut s = spec(
                    vec![("C0:00:00:00:00:24", Persona::uart_ascii(), S)],
                    OperatorMode::Truthful,
                    Some("C0:00:00:00:00:24"),
                );
                s.fencing = true;
                s
            }
            "enrol-while-armed" => {
                let mut s = spec(
                    vec![("C0:00:00:00:00:01", Persona::uart_ascii(), S)],
                    OperatorMode::Truthful,
                    Some("C0:00:00:00:00:01"),
                );
                s.pre_arm = true;
                s
            }
            other => panic!("unknown T3 scenario {other}"),
        }
    }

    fn a1_spec(name: &str) -> Spec {
        let derived = |over: &str| {
            vec![json!({
                "over": over,
                "capability": "Oscillate",
                "centre": 10,
                "span": 5,
                "rate_bounds_ms": [200, 1000],
            })]
        };
        match name {
            "a1-multi-a" => spec(
                vec![("C0:00:00:00:00:41", Persona::multi(true), S)],
                OperatorMode::Truthful,
                Some("C0:00:00:00:00:41"),
            ),
            "a1-multi-b" => spec(
                vec![("C0:00:00:00:00:42", Persona::multi(false), S)],
                OperatorMode::Truthful,
                Some("C0:00:00:00:00:42"),
            ),
            "a1-combined-both" => spec(
                vec![(
                    "C0:00:00:00:00:43",
                    Persona::combined_stop(CombinedScope::Both),
                    S,
                )],
                OperatorMode::TruthfulCombined,
                Some("C0:00:00:00:00:43"),
            ),
            "a1-combined-partial" => spec(
                vec![(
                    "C0:00:00:00:00:44",
                    Persona::combined_stop(CombinedScope::Vibrate),
                    S,
                )],
                OperatorMode::TruthfulCombined,
                Some("C0:00:00:00:00:44"),
            ),
            "a1-oscillation-positive" => {
                let mut s = spec(
                    vec![("C0:00:00:00:00:45", Persona::multi(true), S)],
                    OperatorMode::Truthful,
                    Some("C0:00:00:00:00:45"),
                );
                s.derived = derived("vibrate");
                s
            }
            "a1-oscillation-refused" => {
                let mut s = spec(
                    vec![("C0:00:00:00:00:46", Persona::multi(false), S)],
                    OperatorMode::Truthful,
                    Some("C0:00:00:00:00:46"),
                );
                s.derived = derived("rotate");
                s
            }
            other => panic!("unknown A1 scenario {other}"),
        }
    }

    struct RunOut {
        record: Value,
        transcript: Vec<Value>,
        ground: Value,
        events: Vec<Value>,
        frozen_before: usize,
        frozen_after: usize,
    }

    fn run_scenario(spec: Spec, store: &Path) -> RunOut {
        let radio = Arc::new(Mutex::new(Radio::new()));
        let mut world: HashMap<String, usize> = HashMap::new();
        let mut dump: Vec<(String, usize)> = Vec::new();
        for (address, persona, kind) in spec.world {
            let slot = radio.lock().unwrap().add(persona, kind, address);
            world.insert(address.to_string(), slot);
            if matches!(kind, AddressKind::Rotating) {
                world.insert(rotated(address), slot);
            }
            dump.push((address.to_string(), slot));
        }
        let transport: Arc<dyn BleTransport> = Arc::new(LoopbackTransport::new(radio.clone()));
        let mut gate = EnrolmentGate::new();
        if spec.pre_arm {
            let text = std::fs::read_to_string(fixtures().join("t2/uart-ascii-1.json")).unwrap();
            let profile = BleProfile::load(&text).unwrap();
            let binding = BleBinding::resolve(profile, "C0:00:00:00:00:01", Vec::new()).unwrap();
            let provider = BleProvider::new(transport.clone(), vec![binding]);
            let ctx = provider.arm_context(None);
            let armed = gate.arm(None, &ctx);
            assert_eq!(armed["ok"], json!(true), "the pre-arm must succeed");
        }
        let mut operator = ScriptedOperator::new(radio.clone(), world, spec.mode);
        if let Some(target) = spec.target {
            operator = operator.with_target(target);
        }
        let frozen_before = count_profiles(store);
        let mut wizard = Wizard::new(transport, gate, Box::new(operator), store, spec.derived);
        if spec.fencing {
            wizard.set_stage_hook(Box::new(|stage: &str, wizard: &mut Wizard| {
                if stage == "mode_entered" {
                    let ctx = ArmContext {
                        binding_count: 0,
                        ambiguous: Vec::new(),
                        any_enrolable: false,
                        target: None,
                        drifted: Vec::new(),
                    };
                    let arm = wizard.gate.arm(None, &ctx);
                    let game = wizard.gate.game_event();
                    wizard.record["fencing"] = json!([
                        {"surface": "arm", "result": arm},
                        {"surface": "game_event", "result": game},
                    ]);
                }
            }));
        }
        let record = wizard.run();
        let frozen_after = count_profiles(store);
        let ground = {
            let radio = radio.lock().unwrap();
            let mut map = Map::new();
            for (address, slot) in &dump {
                map.insert(address.clone(), json!(radio.persona(*slot).log.records()));
            }
            Value::Object(map)
        };
        RunOut {
            record,
            transcript: wizard.transcript.clone(),
            ground,
            events: wizard.gate.events.clone(),
            frozen_before,
            frozen_after,
        }
    }

    fn assert_store_matches(store: &Path, fixture_dir: &Path) {
        let mut expected: std::collections::BTreeMap<String, Vec<u8>> = Default::default();
        for entry in std::fs::read_dir(fixture_dir).unwrap() {
            let entry = entry.unwrap();
            let name = entry.file_name().to_string_lossy().to_string();
            if name.ends_with(".json") && !name.contains("tampered") {
                expected.insert(name, std::fs::read(entry.path()).unwrap());
            }
        }
        let mut actual: std::collections::BTreeMap<String, Vec<u8>> = Default::default();
        for entry in std::fs::read_dir(store).unwrap() {
            let entry = entry.unwrap();
            let name = entry.file_name().to_string_lossy().to_string();
            if name.ends_with(".json") {
                actual.insert(name, std::fs::read(entry.path()).unwrap());
            }
        }
        assert_eq!(
            actual.keys().collect::<Vec<_>>(),
            expected.keys().collect::<Vec<_>>(),
            "the frozen profile set differs"
        );
        for (name, bytes) in &expected {
            assert_eq!(
                &actual[name], bytes,
                "frozen profile {name} is not byte-identical"
            );
        }
    }

    fn replay_suite(suite: &str, spec_fn: fn(&str) -> Spec, store: &Path) -> Vec<Vec<Value>> {
        let mut transcripts = Vec::new();
        for expected in scenarios(suite) {
            let name = expected["scenario"].as_str().unwrap().to_string();
            let out = run_scenario(spec_fn(&name), store);
            assert_eq!(
                out.record, expected["wizard_record"],
                "{name}: wizard record"
            );
            assert_eq!(
                Value::Array(out.transcript.clone()),
                expected["transcript"],
                "{name}: ladder transcript"
            );
            assert_eq!(out.ground, expected["ground_truth"], "{name}: ground truth");
            assert_eq!(
                Value::Array(out.events),
                expected["server_events"],
                "{name}: gate events"
            );
            assert_eq!(
                out.frozen_before,
                expected["frozen_before"].as_u64().unwrap() as usize,
                "{name}: frozen count before"
            );
            assert_eq!(
                out.frozen_after,
                expected["frozen_after"].as_u64().unwrap() as usize,
                "{name}: frozen count after"
            );
            transcripts.push(out.transcript);
        }
        transcripts
    }

    #[test]
    fn t3_wizard_replay_matches_the_python_ground_truth() {
        let store = temp_store("t3");
        let transcripts = replay_suite("t3", t3_spec, &store);
        assert_store_matches(&store, &fixtures().join("t3"));
        assert!(
            hazard_scan(&transcripts).is_empty(),
            "the hazard gate must hold over every byte the ladder sent"
        );
        // Twin-run determinism: a second full replay freezes
        // byte-identical profiles.
        let store2 = temp_store("t3-twin");
        replay_suite("t3", t3_spec, &store2);
        assert_store_matches(&store2, &fixtures().join("t3"));
        let _ = std::fs::remove_dir_all(&store);
        let _ = std::fs::remove_dir_all(&store2);
    }

    /// The A1 combined-stop live-state check, mechanically: a
    /// combined stop write is legitimate only when a level write
    /// on the channel characteristic precedes it in the same
    /// transcript (the stop was exercised from a live state).
    fn combined_live_state(transcript: &[Value], channel_char: &str, stop_char: &str) -> bool {
        let stop_seq = transcript
            .iter()
            .find(|e| e["role"] == json!("combined_stop") && e["char_uuid"] == stop_char)
            .map(|e| e["seq"].as_u64().unwrap());
        let Some(stop_seq) = stop_seq else {
            return false;
        };
        transcript.iter().any(|e| {
            e["role"] == json!("level")
                && e["char_uuid"] == channel_char
                && e["seq"].as_u64().unwrap() < stop_seq
        })
    }

    /// Lowest level first, mechanically: the first level write to
    /// a characteristic is at level 1.
    fn lowest_first_ok(transcript: &[Value], char_uuid: &str) -> bool {
        transcript
            .iter()
            .filter(|e| e["role"] == json!("level") && e["char_uuid"] == char_uuid)
            .map(|e| e["level"].as_i64().unwrap())
            .next()
            .is_none_or(|first| first == 1)
    }

    #[test]
    fn a1_wizard_replay_matches_the_python_ground_truth() {
        let store = temp_store("a1");
        let transcripts = replay_suite("a1", a1_spec, &store);
        assert_store_matches(&store, &fixtures().join("a1"));
        assert!(
            hazard_scan(&transcripts).is_empty(),
            "the hazard gate must hold over every byte the ladder sent"
        );
        let _ = std::fs::remove_dir_all(&store);
    }

    #[test]
    fn a1_combined_and_lowest_first_gates_trip_and_hold() {
        // Replay once, checking the mechanical gates against the
        // RUST transcripts and the wizard records' own steps.
        let store = temp_store("a1-gates");
        for expected in scenarios("a1") {
            let name = expected["scenario"].as_str().unwrap().to_string();
            let out = run_scenario(a1_spec(&name), &store);
            for step in out.record["steps"].as_array().unwrap() {
                if step["phase"] == json!("combined_stop") {
                    assert!(
                        combined_live_state(
                            &out.transcript,
                            step["char_uuid"].as_str().unwrap(),
                            step["stop_char_uuid"].as_str().unwrap(),
                        ),
                        "{name}: every combined stop is exercised from a live state"
                    );
                }
            }
            let mut chars: Vec<String> = Vec::new();
            for entry in &out.transcript {
                let c = entry["char_uuid"].as_str().unwrap().to_string();
                if !chars.contains(&c) {
                    chars.push(c);
                }
            }
            for c in &chars {
                assert!(
                    lowest_first_ok(&out.transcript, c),
                    "{name}: lowest level first on {c}"
                );
            }
        }
        // Planted control: a combined stop with NO preceding live
        // level write trips the check.
        let planted = vec![json!({
            "seq": 1, "t_ms": 0, "char_uuid": "stop-char", "bytes_hex": "00",
            "role": "combined_stop", "encoding": null, "level": 0,
            "phase": "combined_stop",
        })];
        assert!(!combined_live_state(&planted, "channel-char", "stop-char"));
        let _ = std::fs::remove_dir_all(&store);
    }

    /// Planted control: the A1 suite's tampered frozen profile
    /// (derived centre flipped, hash untouched) refuses at load.
    #[test]
    fn tampered_profile_refuses_profile_freeze_mismatch() {
        let text = std::fs::read_to_string(fixtures().join("a1/tampered-profile.json")).unwrap();
        let error = BleProfile::load(&text).unwrap_err();
        assert_eq!(error.code, "profile_freeze_mismatch");
    }

    /// Planted control: a synthetic hazard transcript trips the
    /// hazard scan.
    #[test]
    fn synthetic_hazard_transcript_trips_the_scan() {
        let transcript = vec![json!({
            "seq": 1, "t_ms": 0, "char_uuid": "x", "bytes_hex": "72656e616d653a666f6f",
            "role": "level", "encoding": "A:Vibrate", "level": 1, "phase": "min",
        })];
        assert!(!hazard_scan(&[transcript]).is_empty());
    }
}
