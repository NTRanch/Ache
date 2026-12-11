//! The provider seam: five device providers behind one trait, in the
//! estate's provider pattern — a read side (a pure probe, discovery)
//! and an output side that executes exactly one thing, a
//! [`AllowedOutput`] plan the `decide()` gate constructed and allowed.
//! No provider sees a raw intent, no provider validates on its own, and
//! no caller assembles a provider command: the gate is the single
//! choke point for every provider, which is what makes the safety
//! contract's cross-provider parity structural rather than promised.
//!
//! The unified device model lives here too: a device is data — an id
//! namespaced by its provider (`lovense:<toy id>`, `buttplug:<index>`,
//! `serverapi:<toy id>`, `xtoys:<slug>`),
//! a name, and its capabilities as reported values, each either mapped
//! onto the unified feature vocabulary (with its maximum on the
//! unified 0..=20 strength scale) or carried as provider-native data
//! the gate cannot drive (`max: null`).

use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::{Value, json};

use crate::config::{Config, TransportKind};
use crate::decide::{
    AllowedOutput, Decision, Feature, GateSnapshot, OutputIntent, TargetCaps, decide, lovense_wire,
};
use crate::error::{ErrorCode, Result, err};
use crate::transport::{Toy, Transport};

/// Which provider owns a device. A caller needs this only where a
/// capability genuinely exists on one provider (presets are Lovense's).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProviderId {
    Lovense,
    Buttplug,
    /// The Lovense Server API provider (D-1451): the cloud route,
    /// opt-in and off by default, behind the same gate.
    ServerApi,
    /// The TCode multi-axis provider (KoiSync landing): opt-in, off by
    /// default; axis frames only, through the program engine.
    Tcode,
    /// The XToys webhook provider (ache growth programme DESIGN
    /// §5.2): opt-in, off by default; commands relay through XToys'
    /// cloud to a user-run reference script. Stop on this route is
    /// synchronous dispatch with acknowledged zero, NOT a synchronous
    /// zero — see `provider_xtoys`.
    Xtoys,
    /// The generic-BLE provider: units enrolled as frozen
    /// `ble-device-profile/1` profiles and driven over direct BLE.
    /// Opt-in, off by default; see `provider_ble`.
    Ble,
    /// The Intiface client provider (#251 landing): a websocket
    /// client to an EXTERNAL Intiface instance (Engine or
    /// Central), a different shape from the embedded Buttplug
    /// provider above. Opt-in, off by default; see
    /// `provider_intiface`.
    Intiface,
    /// The custom-BLE `JoyAndAccelerometer` provider (ESP32):
    /// the measured #257 contract, opt-in and off by default;
    /// see `provider_joy`.
    Joy,
}

impl ProviderId {
    pub fn as_str(self) -> &'static str {
        match self {
            ProviderId::Lovense => "lovense",
            ProviderId::Buttplug => "buttplug",
            ProviderId::ServerApi => "serverapi",
            ProviderId::Tcode => "tcode",
            ProviderId::Xtoys => "xtoys",
            ProviderId::Ble => "ble",
            ProviderId::Intiface => "intiface",
            ProviderId::Joy => "joy",
        }
    }
}

// origin_lane: ntranch; content_label: nsfw
// Evidence: COVERAGE-MATRIX.md [B], local buttplug_server_device_config 12.0.1
// device-config/protocols/lovense.yml. These are translations, NOT support
// tables: each binding also requires a runtime-enumerated native output.
pub const MAPPING_EVIDENCE: &str = "https://docs.rs/crate/buttplug_server_device_config/12.0.1/source/device-config/protocols/lovense.yml";

// origin_lane: ntranch; content_label: nsfw
// Evidence: IoST Index census 2026-11-25 (for-her families), the same pinned
// 12.0.1 config. Each binding below is a feature `description` in that config
// naming the action (RoseBUD/RoseLin "Suction", Eropair "Thruster"), except
// Fredorch, whose only output is a position axis (see provider_buttplug).
pub const JOYHUB_EVIDENCE: &str = "https://docs.rs/crate/buttplug_server_device_config/12.0.1/source/device-config/protocols/joyhub.yml";
pub const HISMITH_MINI_EVIDENCE: &str = "https://docs.rs/crate/buttplug_server_device_config/12.0.1/source/device-config/protocols/hismith-mini.yml";
pub const FREDORCH_EVIDENCE: &str =
    "https://docs.rs/crate/buttplug_server/12.0.2/source/src/device/protocol_impl/fredorch.rs";

/// The Buttplug output a stroke-generating binding drives. It is reported
/// with `max: None` (refused by name) and only a named binding drives it.
pub const POSITION_NATIVE: &str = "PositionWithDuration";

#[derive(Clone, Copy, Debug)]
pub struct ActionBinding {
    pub model: &'static str,
    pub action: &'static str,
    pub native: &'static str,
    pub max: u8,
    pub evidence: &'static str,
}

pub const ACTION_BINDINGS: &[ActionBinding] = &[
    ActionBinding {
        model: "Lovense Flexer",
        action: "Fingering",
        native: "Rotate",
        max: 20,
        evidence: MAPPING_EVIDENCE,
    },
    ActionBinding {
        model: "Lovense Gravity",
        action: "Thrusting",
        native: "Oscillate",
        max: 20,
        evidence: MAPPING_EVIDENCE,
    },
    ActionBinding {
        model: "Lovense Solace",
        action: "Thrusting",
        native: "Oscillate",
        max: 20,
        evidence: MAPPING_EVIDENCE,
    },
    ActionBinding {
        model: "Lovense Spinel",
        action: "Thrusting",
        native: "Oscillate",
        max: 20,
        evidence: MAPPING_EVIDENCE,
    },
    ActionBinding {
        model: "Lovense Max",
        action: "Pump",
        native: "Constrict",
        max: 3,
        evidence: MAPPING_EVIDENCE,
    },
    ActionBinding {
        model: "Lovense Velvo",
        action: "RollingBead",
        native: "Rotate",
        max: 20,
        evidence: MAPPING_EVIDENCE,
    },
    ActionBinding {
        model: "JoyHub RoseBUD",
        action: "Suction",
        native: "Constrict",
        max: 20,
        evidence: JOYHUB_EVIDENCE,
    },
    ActionBinding {
        model: "JoyHub RoseLin",
        action: "Suction",
        native: "Constrict",
        max: 20,
        evidence: JOYHUB_EVIDENCE,
    },
    ActionBinding {
        model: "Eropair Thrusting Vibrating Dildo",
        action: "Thrusting",
        native: "Oscillate",
        max: 20,
        evidence: HISMITH_MINI_EVIDENCE,
    },
    ActionBinding {
        model: "Fredorch Device",
        action: "Thrusting",
        native: POSITION_NATIVE,
        max: 20,
        evidence: FREDORCH_EVIDENCE,
    },
];

pub fn action_binding(model: &str, action: &str) -> Option<&'static ActionBinding> {
    ACTION_BINDINGS
        .iter()
        .find(|binding| binding.model == model && binding.action == action)
}

/// Add aliases only when the provider actually enumerates the native output.
/// Config identity, never the user-editable display name, selects the binding.
pub fn bind_capabilities(model: &str, capabilities: &mut Vec<Capability>) {
    for binding in ACTION_BINDINGS
        .iter()
        .filter(|binding| binding.model == model)
    {
        if capabilities.iter().any(|cap| cap.feature == binding.action) {
            continue;
        }
        // A position axis is enumerated but never unified-mapped (max None),
        // so only its named binding may publish a drivable capability.
        if let Some(cap) = capabilities
            .iter()
            .find(|cap| {
                cap.native == binding.native
                    && (cap.max.is_some() || binding.native == POSITION_NATIVE)
            })
            .cloned()
        {
            capabilities.push(Capability {
                feature: binding.action.to_string(),
                max: Some(binding.max),
                native: binding.native.to_string(),
                steps: cap.steps,
            });
        }
    }
}

/// One capability of one device, as data. `max` is the highest
/// strength on the unified scale the gate may plan for this feature;
/// `None` means the capability is reported but not mapped onto the
/// unified model in this build (the gate refuses it, by name).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Capability {
    /// Unified feature name where mapped (e.g. `Vibrate`); otherwise
    /// the provider-native output name (e.g. `Position`).
    pub feature: String,
    pub max: Option<u8>,
    /// The provider-native output this capability is (`scalar:Vibrate`
    /// style data for Lovense, the Buttplug output type for Buttplug).
    pub native: String,
    /// Discrete steps the device reports for the output, when known.
    pub steps: Option<u32>,
}

impl Capability {
    pub fn to_json(&self) -> Value {
        json!({
            "feature": self.feature,
            "max": self.max,
            "native": self.native,
            "steps": self.steps,
        })
    }
}

/// One device in the unified model.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Device {
    /// Unified id: `lovense:<toy id>`, `buttplug:<index>`,
    /// `serverapi:<toy id>`, or `xtoys:<slug>`.
    pub id: String,
    pub provider: ProviderId,
    pub name: String,
    /// Provider-native kind data (a Lovense toy type, a Buttplug
    /// device's protocol name), when reported.
    pub kind: Option<String>,
    /// Percent, 0..=100, when the provider reports it.
    pub battery: Option<u8>,
    pub capabilities: Vec<Capability>,
    /// Where the capability list came from: `reported` (the device or
    /// its app said so), `unreported` (the device reported nothing),
    /// `declared` (configuration declares it, from the device's
    /// protocol definition / census record, and a live probe
    /// confirmed the device — the XToys route), or `fixture` (test
    /// data).
    pub capability_source: &'static str,
    /// Safety class marks the surface must carry with this device
    /// (SAFETY-ADVISORY-CLASS-E.md §6: no surface may present a
    /// Class E device without its class mark). Empty for unmarked
    /// devices; emitted in `to_json` only when non-empty, so other
    /// providers' device JSON is byte-unchanged.
    pub class_marks: Vec<Value>,
    /// Provider-detail diagnostics (A2 telemetry: RSSI, observed
    /// firmware, drift state) — advisory data, never a capability
    /// and never gate input. Emitted in `to_json` only when
    /// present, so providers without diagnostics keep byte-identical
    /// device JSON (the class_marks pattern).
    pub diagnostics: Option<Value>,
}

impl Device {
    pub fn to_json(&self) -> Value {
        let mut value = json!({
            "id": self.id,
            "provider": self.provider.as_str(),
            "name": self.name,
            "kind": self.kind,
            "battery": self.battery,
            "capabilities": self.capabilities.iter().map(Capability::to_json).collect::<Vec<_>>(),
            "capability_source": self.capability_source,
            "action_bindings": self.bindings_json(),
            "route_reductions": self.reductions_json(),
        });
        if !self.class_marks.is_empty() {
            value["class_marks"] = Value::Array(self.class_marks.clone());
        }
        if let Some(diagnostics) = &self.diagnostics {
            value["diagnostics"] = diagnostics.clone();
        }
        value
    }

    fn bindings_json(&self) -> Vec<Value> {
        if self.provider != ProviderId::Buttplug {
            return Vec::new();
        }
        ACTION_BINDINGS
            .iter()
            .filter(|binding| {
                self.kind.as_deref() == Some(binding.model)
                    && self.capabilities.iter().any(|cap| {
                        cap.feature == binding.action
                            && cap.native == binding.native
                            && cap.max.is_some()
                    })
            })
            .map(|binding| {
                json!({
                    "action": binding.action, "native": binding.native, "max": binding.max,
                    "evidence": binding.evidence, "origin_lane": "ntranch", "content_label": "nsfw",
                })
            })
            .collect()
    }

    fn reductions_json(&self) -> Vec<Value> {
        if self.provider != ProviderId::Buttplug {
            return Vec::new();
        }
        // Evidence describes missing route features, never grants support.
        // The Osci family identity does not verify the physical generation.
        let missing = match self.kind.as_deref() {
            Some("Lovense Osci" | "Lovense Osci 2") => Some("Oscillate"),
            Some("Lovense Vulse") => Some("Thrusting"),
            Some("Lovense Tenera 2") => Some("Suction"),
            // The original Tenera is named in the pinned config
            // (identifier Q) but its definition models vibration
            // only; its suction is a GM-route function (IoST
            // expansion census row 195).
            Some("Lovense Tenera") => Some("Suction"),
            // Generic enumeration cannot identify Tenera 2. Report the
            // limitation without claiming which physical toy connected.
            Some("Lovense Device") => {
                return vec![json!({
                    "dropped_features": ["non-vibration outputs (including Tenera 2 suction)"],
                    "status": "UNVERIFIED model identity; generic route models vibration only",
                    "evidence": MAPPING_EVIDENCE, "origin_lane": "ntranch", "content_label": "nsfw",
                })];
            }
            _ => None,
        };
        missing.filter(|action| !self.capabilities.iter().any(|cap| cap.feature == *action && cap.max.is_some()))
            .map(|action| vec![json!({
                "dropped_features": [action], "status": "not modelled on this route; physical generation UNVERIFIED",
                "evidence": MAPPING_EVIDENCE, "origin_lane": "ntranch", "content_label": "nsfw",
            })]).unwrap_or_default()
    }

    /// The gate's view of this device: mapped capabilities only, plus
    /// preset support. Presets are a Lovense-vocabulary capability:
    /// the local route and the Server API route both carry the
    /// documented Function/Pattern/Preset vocabulary (evidence:
    /// COVERAGE-MATRIX.md [L], Lovense Standard Solutions), so both
    /// Lovense providers support them; Buttplug does not.
    #[must_use]
    pub fn caps(&self) -> TargetCaps {
        TargetCaps::new(
            self.capabilities
                .iter()
                .filter_map(|cap| cap.max.map(|max| (cap.feature.clone(), max)))
                .collect(),
            matches!(self.provider, ProviderId::Lovense | ProviderId::ServerApi),
        )
    }
}

/// What a probe reports about a provider. Pure: no I/O.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderProbe {
    pub provider: ProviderId,
    /// `mock`, `ready`, `unconfigured`, `unavailable`, or `disabled`.
    pub state: &'static str,
    /// Whether the provider could accept output at all right now.
    pub available: bool,
    pub note: String,
}

impl ProviderProbe {
    pub fn to_json(&self) -> Value {
        json!({
            "provider": self.provider.as_str(),
            "state": self.state,
            "available": self.available,
            "note": self.note,
        })
    }
}

/// One device provider. Implementations execute gate plans and
/// nothing else: there is deliberately no method that takes a raw
/// strength, a feature string, or a caller-built command.
pub trait DeviceProvider: Send + Sync {
    /// Describe this provider. Never performs I/O.
    fn probe(&self) -> ProviderProbe;
    /// Enumerate the devices this provider can see right now. An
    /// unreachable backend is a typed error, never an empty list
    /// pretending to be a successful enumeration.
    fn discover(&self) -> Result<Vec<Device>>;
    /// Execute one gate-approved plan. The plan's target names the
    /// device in this provider's own id space.
    fn execute(&self, plan: &AllowedOutput) -> Result<()>;
    /// Zero every output this provider owns. `Ok(true)` when a zero
    /// was actually issued, `Ok(false)` when the provider has no
    /// target to zero (the local zero still stands).
    fn zero(&self) -> Result<bool>;
}

// ------------------------------------------------------------- lovense

/// The Lovense provider: the pre-unification server, carried over.
/// Discovery and output run over the existing transport; output bodies
/// come from `decide::lovense_wire` and nowhere else.
pub struct LovenseProvider {
    transport: Option<Box<dyn Transport>>,
    kind: TransportKind,
    /// Real transport named without a host: no target exists, and the
    /// config gate refuses before any transport is touched (the rule
    /// the original server enforced, kept verbatim).
    unconfigured: bool,
}

impl LovenseProvider {
    pub fn new(config: &Config, transport: Option<Box<dyn Transport>>) -> LovenseProvider {
        LovenseProvider {
            unconfigured: config.transport == TransportKind::Real && config.host.is_empty(),
            kind: config.transport,
            transport,
        }
    }

    /// Whether output could reach a target at all.
    #[must_use]
    pub fn target_configured(&self) -> bool {
        self.transport.is_some() && !self.unconfigured
    }

    /// The transport probe the status tool has always reported.
    pub fn transport_probe(&self) -> Option<crate::transport::TransportProbe> {
        self.transport.as_ref().map(|transport| transport.probe())
    }

    /// Send one gate-constructed body over the transport, exactly as
    /// given — the same contract the transport itself holds. The
    /// server's Lovense paths use this so results can carry the body.
    pub fn send_gate_body(&self, body: &Value) -> Result<()> {
        match &self.transport {
            Some(transport) => transport.send_command(body),
            None => err(
                ErrorCode::TargetUnconfigured,
                "no transport exists; nothing was sent",
            ),
        }
    }

    /// Toy discovery in the original shape (the `lovense_toys` tool).
    pub fn toys(&self) -> Result<Vec<Toy>> {
        match &self.transport {
            Some(transport) if !self.unconfigured => transport.discover(),
            _ => err(
                ErrorCode::TargetUnconfigured,
                "transport is real but no host is configured; no request was made",
            ),
        }
    }
}

/// Map one discovered toy into the unified model.
fn toy_to_device(toy: &Toy) -> Device {
    let (capabilities, capability_source) = match &toy.functions {
        Some(names) => {
            let capabilities = names
                .iter()
                .map(|name| Capability {
                    feature: name.clone(),
                    max: Feature::from_action(name).map(|feature| feature.api_max),
                    native: format!("lovense:{name}"),
                    steps: None,
                })
                .collect();
            (capabilities, "reported")
        }
        None => (Vec::new(), "unreported"),
    };
    Device {
        id: format!("lovense:{}", toy.id),
        provider: ProviderId::Lovense,
        name: toy.name.clone(),
        kind: toy.toy_type.clone(),
        battery: toy.battery,
        capabilities,
        capability_source,
        class_marks: Vec::new(),
        diagnostics: None,
    }
}

impl DeviceProvider for LovenseProvider {
    fn probe(&self) -> ProviderProbe {
        let (state, available, note) = match (self.kind, self.transport.is_some()) {
            (TransportKind::Mock, _) => (
                "mock",
                true,
                "mock transport: fixture toys only; no device or app is contacted",
            ),
            (TransportKind::Real, false) => (
                "unconfigured",
                false,
                "real transport with no host configured; nothing can reach the wire",
            ),
            (TransportKind::Real, true) => (
                "ready",
                true,
                "target configured but not verified; discovery contacts it",
            ),
        };
        ProviderProbe {
            provider: ProviderId::Lovense,
            state,
            available,
            note: note.to_string(),
        }
    }

    fn discover(&self) -> Result<Vec<Device>> {
        Ok(self.toys()?.iter().map(toy_to_device).collect())
    }

    fn execute(&self, plan: &AllowedOutput) -> Result<()> {
        if matches!(plan, AllowedOutput::Stop) {
            self.zero()?;
            return Ok(());
        }
        let Some(transport) = &self.transport else {
            return err(
                ErrorCode::TargetUnconfigured,
                "no transport exists; nothing was sent",
            );
        };
        let (body, _) = lovense_wire(plan);
        transport.send_command(&body)
    }

    fn zero(&self) -> Result<bool> {
        if !self.target_configured() {
            return Ok(false);
        }
        let transport = self.transport.as_ref().expect("checked above");
        // The stop body comes from the gate, as it always has: stop
        // is the intent the gate allows in every state, so the
        // snapshot here is deliberately the emptiest one.
        let snapshot = GateSnapshot {
            armed: false,
            target_configured: false,
            ceiling: 0,
        };
        let Decision::Allow { body, .. } = decide(&snapshot, &OutputIntent::Stop) else {
            unreachable!("the gate always allows stop");
        };
        transport.send_command(&body)?;
        Ok(true)
    }
}

// ------------------------------------------------------- inert (off)

/// A provider that exists in the surface but cannot serve: disabled
/// by configuration, not wired by a constructor, or failed to start.
/// Every operation is a typed `provider_unavailable` — absence is
/// reported, never faked as an empty success.
pub struct InertProvider {
    provider: ProviderId,
    state: &'static str,
    note: String,
}

impl InertProvider {
    pub fn disabled(provider: ProviderId, note: impl Into<String>) -> InertProvider {
        InertProvider {
            provider,
            state: "disabled",
            note: note.into(),
        }
    }

    pub fn unavailable(provider: ProviderId, note: impl Into<String>) -> InertProvider {
        InertProvider {
            provider,
            state: "unavailable",
            note: note.into(),
        }
    }

    fn unavailable_error<T>(&self) -> Result<T> {
        err(ErrorCode::ProviderUnavailable, self.note.clone())
    }
}

impl DeviceProvider for InertProvider {
    fn probe(&self) -> ProviderProbe {
        ProviderProbe {
            provider: self.provider,
            state: self.state,
            available: false,
            note: self.note.clone(),
        }
    }

    fn discover(&self) -> Result<Vec<Device>> {
        self.unavailable_error()
    }

    fn execute(&self, _plan: &AllowedOutput) -> Result<()> {
        self.unavailable_error()
    }

    fn zero(&self) -> Result<bool> {
        Ok(false)
    }
}

// ---------------------------------------------------- fixture (mock)

/// The Buttplug fixture provider: the mock transport's counterpart for
/// the unified surface. Serves fixture devices, records every plan it
/// is handed (so tests can assert exactly what the gate allowed), and
/// can inject execute failures to exercise the session-drop path. Used
/// wherever the server runs in mock mode, and labelled `fixture`
/// everywhere its data appears.
pub struct FakeButtplug {
    executed: Arc<Mutex<Vec<AllowedOutput>>>,
    zero_calls: Arc<Mutex<u32>>,
    pattern_active: Arc<Mutex<bool>>,
    pattern_cancelled: Arc<Mutex<bool>>,
    fail_execute: Arc<AtomicBool>,
}

impl Default for FakeButtplug {
    fn default() -> FakeButtplug {
        FakeButtplug::new()
    }
}

impl FakeButtplug {
    pub fn new() -> FakeButtplug {
        FakeButtplug {
            executed: Arc::new(Mutex::new(Vec::new())),
            zero_calls: Arc::new(Mutex::new(0)),
            pattern_active: Arc::new(Mutex::new(false)),
            pattern_cancelled: Arc::new(Mutex::new(false)),
            fail_execute: Arc::new(AtomicBool::new(false)),
        }
    }

    /// The fixture devices: a vibrate-only unit and a vibrate+rotate
    /// unit, mirroring the Lovense mock's two-toy fixture.
    pub fn fixture_devices() -> Vec<Device> {
        let capability = |feature: &str, native: &str| Capability {
            feature: feature.to_string(),
            max: Some(20),
            native: native.to_string(),
            steps: Some(20),
        };
        vec![
            Device {
                id: "buttplug:0".to_string(),
                provider: ProviderId::Buttplug,
                name: "Fixture Vibrator".to_string(),
                kind: Some("fixture".to_string()),
                battery: None,
                capabilities: vec![capability("Vibrate", "Vibrate")],
                capability_source: "fixture",
                class_marks: Vec::new(),
                diagnostics: None,
            },
            Device {
                id: "buttplug:1".to_string(),
                provider: ProviderId::Buttplug,
                name: "Fixture Duo".to_string(),
                kind: Some("fixture".to_string()),
                battery: Some(63),
                capabilities: vec![
                    capability("Vibrate", "Vibrate"),
                    capability("Rotate", "Rotate"),
                ],
                capability_source: "fixture",
                class_marks: Vec::new(),
                diagnostics: None,
            },
        ]
    }

    /// A shared handle on the log of executed plans, in order.
    #[cfg(test)]
    pub fn executed_log(&self) -> Arc<Mutex<Vec<AllowedOutput>>> {
        Arc::clone(&self.executed)
    }

    /// A shared handle on the zero-call count.
    #[cfg(test)]
    pub fn zero_log(&self) -> Arc<Mutex<u32>> {
        Arc::clone(&self.zero_calls)
    }

    /// A shared handle on the pattern-cancellation flag: set when a
    /// zero lands while a pattern is active.
    #[cfg(test)]
    pub fn pattern_cancelled_flag(&self) -> Arc<Mutex<bool>> {
        Arc::clone(&self.pattern_cancelled)
    }

    /// A shared handle on the failure flag, so a test can inject
    /// execute failures (the session-drop path) after the provider
    /// has been handed to the server.
    #[cfg(test)]
    pub fn fail_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.fail_execute)
    }

    fn record(&self, plan: &AllowedOutput) {
        let mut executed = self
            .executed
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        executed.push(plan.clone());
    }
}

impl DeviceProvider for FakeButtplug {
    fn probe(&self) -> ProviderProbe {
        ProviderProbe {
            provider: ProviderId::Buttplug,
            state: "mock",
            available: true,
            note: "fixture provider: fixture devices only; no device or app is contacted"
                .to_string(),
        }
    }

    fn discover(&self) -> Result<Vec<Device>> {
        Ok(FakeButtplug::fixture_devices())
    }

    fn execute(&self, plan: &AllowedOutput) -> Result<()> {
        // Record before the failure check: an attempted execute is a
        // fact the battery asserts on, even when the drop swallows it.
        self.record(plan);
        if self.fail_execute.load(Ordering::SeqCst) {
            return err(
                ErrorCode::TargetUnreachable,
                "fixture buttplug: execute failed (injected session drop)",
            );
        }
        if matches!(plan, AllowedOutput::Pattern { .. }) {
            let mut active = self
                .pattern_active
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            *active = true;
        }
        Ok(())
    }

    fn zero(&self) -> Result<bool> {
        let mut calls = self
            .zero_calls
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        *calls += 1;
        let mut active = self
            .pattern_active
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if *active {
            *active = false;
            let mut cancelled = self
                .pattern_cancelled
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            *cancelled = true;
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::MockTransport;

    fn lovense_mock() -> LovenseProvider {
        LovenseProvider::new(&Config::default(), Some(Box::new(MockTransport::new())))
    }

    // --- validation ---------------------------------------------------

    #[test]
    fn lovense_devices_carry_reported_capabilities_as_data() {
        let provider = lovense_mock();
        let devices = provider.discover().unwrap();
        assert_eq!(devices.len(), 2);
        let lush = &devices[0];
        assert_eq!(lush.id, "lovense:mock-toy-1");
        assert_eq!(lush.provider, ProviderId::Lovense);
        assert_eq!(lush.capability_source, "reported");
        assert_eq!(lush.capabilities.len(), 1);
        assert_eq!(lush.capabilities[0].feature, "Vibrate");
        assert_eq!(lush.capabilities[0].max, Some(20));
        // The gate's caps for the device hold exactly the reported set.
        let caps = lush.caps();
        assert_eq!(caps.max_for("Vibrate"), Some(20));
        assert_eq!(caps.max_for("Rotate"), None);
        assert!(caps.supports_presets());
    }

    #[test]
    fn fixture_devices_cover_two_capability_shapes() {
        let devices = FakeButtplug::fixture_devices();
        assert_eq!(devices[0].caps().max_for("Rotate"), None);
        assert_eq!(devices[1].caps().max_for("Rotate"), Some(20));
        assert!(!devices[0].caps().supports_presets());
    }

    #[test]
    fn inert_provider_reports_unavailable_never_empty_success() {
        let provider = InertProvider::unavailable(ProviderId::Buttplug, "boom");
        assert!(!provider.probe().available);
        assert_eq!(
            provider.discover().unwrap_err().code,
            ErrorCode::ProviderUnavailable
        );
        assert!(!provider.zero().unwrap());
    }
}

// origin_lane: ntranch; content_label: nsfw
// Evidence: dispatch COVERAGE-MATRIX.md verdict queue; mock-only tests.
#[cfg(test)]
mod step2_tests {
    use super::*;
    use crate::decide::{FunctionIntent, decide_plan};
    use crate::transport::MockTransport;

    fn cap(native: &str, max: u8) -> Capability {
        Capability {
            feature: native.to_string(),
            native: native.to_string(),
            max: Some(max),
            steps: Some(20),
        }
    }
    fn device(model: &str, capabilities: Vec<Capability>) -> Device {
        Device {
            kind: Some(model.to_string()),
            name: model.to_string(),
            capabilities,
            ..FakeButtplug::fixture_devices().remove(0)
        }
    }
    fn toy(functions: Option<Vec<String>>) -> Toy {
        Toy {
            id: "runtime".into(),
            name: "unverified".into(),
            toy_type: None,
            battery: None,
            functions,
        }
    }
    fn snapshot() -> GateSnapshot {
        GateSnapshot {
            armed: true,
            target_configured: true,
            ceiling: 20,
        }
    }
    fn intent(action: &str, strength: i64, time_ms: i64) -> OutputIntent {
        OutputIntent::Function(FunctionIntent {
            feature: action.into(),
            strength,
            time_ms,
            toy: None,
        })
    }

    // Validation (5).
    #[test]
    fn reported_depth_stroke_preserve_their_api_ranges() {
        let d = toy_to_device(&toy(Some(vec!["Depth".into(), "Stroke".into()])));
        assert_eq!(d.caps().max_for("Depth"), Some(3));
        assert_eq!(d.caps().max_for("Stroke"), Some(100));
        assert_eq!(d.capability_source, "reported");
    }
    #[test]
    fn named_bindings_require_and_preserve_runtime_outputs() {
        for binding in ACTION_BINDINGS {
            let mut caps = vec![cap(binding.native, binding.max)];
            bind_capabilities(binding.model, &mut caps);
            let d = device(binding.model, caps);
            assert_eq!(d.caps().max_for(binding.action), Some(binding.max));
            let json = d.to_json();
            assert_eq!(json["action_bindings"][0]["evidence"], binding.evidence);
            assert_eq!(json["action_bindings"][0]["origin_lane"], "ntranch");
        }
    }
    #[test]
    fn mapped_actions_have_equal_clamping_and_execute_on_mock_providers() {
        let transport = MockTransport::new();
        let sent = transport.sent_log();
        let lovense = LovenseProvider::new(&Config::default(), Some(Box::new(transport)));
        let buttplug = FakeButtplug::new();
        for binding in ACTION_BINDINGS
            .iter()
            .filter(|binding| binding.action != "RollingBead")
        {
            let mut caps = vec![cap(binding.native, binding.max)];
            // Real enumeration maps Constrict to Pump before alias binding.
            if binding.native == "Constrict" {
                caps[0].feature = "Pump".into();
            }
            bind_capabilities(binding.model, &mut caps);
            let ble = device(binding.model, caps);
            let gm = toy_to_device(&toy(Some(vec![binding.action.into()])));
            for strength in [0, 2, 3, 20] {
                let output = intent(binding.action, strength, 5);
                let a = decide_plan(&snapshot(), &output, &gm.caps()).unwrap();
                let b = decide_plan(&snapshot(), &output, &ble.caps()).unwrap();
                assert_eq!(a, b);
                lovense.execute(&a).unwrap();
                buttplug.execute(&b).unwrap();
            }
            // Above the ceiling both routes refuse identically
            // (2026-11-29 ruling) and nothing is executed for it.
            let output = intent(binding.action, 99, 5);
            assert_eq!(
                decide_plan(&snapshot(), &output, &gm.caps())
                    .unwrap_err()
                    .code,
                ErrorCode::OverCeiling
            );
            assert_eq!(
                decide_plan(&snapshot(), &output, &ble.caps())
                    .unwrap_err()
                    .code,
                ErrorCode::OverCeiling
            );
        }
        let driven = ACTION_BINDINGS
            .iter()
            .filter(|binding| binding.action != "RollingBead")
            .count();
        assert_eq!(sent.lock().unwrap().len(), 4 * driven);
    }
    #[test]
    fn named_route_reductions_appear_in_device_data() {
        for (model, missing) in [
            ("Lovense Osci", "Oscillate"),
            ("Lovense Osci 2", "Oscillate"),
            ("Lovense Vulse", "Thrusting"),
            ("Lovense Tenera 2", "Suction"),
            ("Lovense Tenera", "Suction"),
        ] {
            let json = device(model, vec![cap("Vibrate", 20)]).to_json();
            assert_eq!(json["route_reductions"][0]["dropped_features"][0], missing);
            assert_eq!(json["route_reductions"][0]["evidence"], MAPPING_EVIDENCE);
        }
    }
    #[test]
    fn rolling_bead_is_allowed_only_by_the_named_ble_binding() {
        let mut caps = vec![cap("Rotate", 20)];
        bind_capabilities("Lovense Velvo", &mut caps);
        let plan = decide_plan(
            &snapshot(),
            &intent("RollingBead", 20, 5),
            &device("Lovense Velvo", caps).caps(),
        )
        .unwrap();
        assert!(matches!(plan, AllowedOutput::Function { strength: 20, .. }));
        assert_eq!(
            action_binding("Lovense Velvo", "RollingBead")
                .unwrap()
                .native,
            "Rotate"
        );
    }

    // Adversarial (5).
    #[test]
    fn absent_functions_are_unreported_not_assumed() {
        let d = toy_to_device(&toy(None));
        assert!(d.capabilities.is_empty());
        assert_eq!(d.capability_source, "unreported");
        for action in ["Depth", "Stroke", "Vibrate"] {
            assert_eq!(
                decide_plan(&snapshot(), &intent(action, 1, 5), &d.caps())
                    .unwrap_err()
                    .code,
                ErrorCode::CapabilityUnsupported
            );
        }
    }
    #[test]
    fn mappings_never_create_an_unenumerated_output_or_use_display_name() {
        for binding in ACTION_BINDINGS {
            let mut caps = vec![cap("Vibrate", 20)];
            bind_capabilities(binding.model, &mut caps);
            assert_eq!(caps.len(), 1);
            let mut caps = vec![cap(binding.native, binding.max)];
            bind_capabilities("unknown", &mut caps);
            assert_eq!(caps.len(), 1);
        }
        let mut d = device("unknown", vec![cap("Rotate", 20)]);
        d.name = "Lovense Velvo".into();
        assert!(d.bindings_json().is_empty());
    }
    #[test]
    fn named_refusals_are_equal_and_send_nothing_on_mock_providers() {
        let transport = MockTransport::new();
        let sent = transport.sent_log();
        let lovense = LovenseProvider::new(&Config::default(), Some(Box::new(transport)));
        let ble = FakeButtplug::new();
        for action in ["Heating", "Tapping", "RollingBead"] {
            for provider in [&lovense as &dyn DeviceProvider, &ble] {
                let caps = provider.discover().unwrap()[0].caps();
                let error = decide_plan(&snapshot(), &intent(action, 1, 5), &caps).unwrap_err();
                assert_eq!(error.code, ErrorCode::CapabilityUnsupported);
                assert!(error.message.contains(action));
            }
        }
        assert!(sent.lock().unwrap().is_empty());
        assert!(ble.executed_log().lock().unwrap().is_empty());
    }
    #[test]
    fn mapped_actions_refuse_invalid_duration_negative_strength_and_disarmed_equally() {
        for binding in ACTION_BINDINGS.iter().filter(|b| b.action != "RollingBead") {
            let caps = TargetCaps::new(vec![(binding.action.into(), binding.max)], false);
            for bad in [
                intent(binding.action, -1, 5),
                intent(binding.action, 1, 0),
                intent(binding.action, 1, 3_600_001),
            ] {
                let a = decide_plan(&snapshot(), &bad, &TargetCaps::lovense()).unwrap_err();
                let b = decide_plan(&snapshot(), &bad, &caps).unwrap_err();
                assert_eq!(a.code, ErrorCode::RequestInvalid);
                assert_eq!(a.code, b.code);
            }
            let disarmed = GateSnapshot {
                armed: false,
                ..snapshot()
            };
            assert_eq!(
                decide_plan(&disarmed, &intent(binding.action, 1, 5), &caps)
                    .unwrap_err()
                    .code,
                ErrorCode::NotArmed
            );
        }
    }
    #[test]
    fn generic_model_reduction_does_not_claim_tenera_identity_or_suction() {
        let d = device("Lovense Device", vec![cap("Vibrate", 20)]);
        let json = d.to_json();
        assert!(
            json["route_reductions"][0]["status"]
                .as_str()
                .unwrap()
                .contains("UNVERIFIED")
        );
        assert_eq!(d.caps().max_for("Suction"), None);
        let restored = device("Lovense Osci 2", vec![cap("Oscillate", 20)]);
        assert!(restored.reductions_json().is_empty());
    }
}

// origin_lane: ntranch; content_label: nsfw
// Evidence: IoST Index census 2026-11-25 for-her scope; pinned 12.0.1 config
// (joyhub.yml, hismith-mini.yml, fredorch.yml). Mock-only tests.
#[cfg(test)]
mod for_her_tests {
    use super::*;
    use crate::decide::{FunctionIntent, PatternIntent, decide_plan};

    /// A capability exactly as `map_device` reports a Buttplug output.
    fn reported(native: &str) -> Capability {
        let (feature, max, steps) = match native {
            "Constrict" => ("Pump", Some(3), 5),
            POSITION_NATIVE => (POSITION_NATIVE, None, 15),
            _ => (native, Some(20), 255),
        };
        Capability {
            feature: feature.to_string(),
            max,
            native: native.to_string(),
            steps: Some(steps),
        }
    }
    fn enumerated(model: &str, natives: &[&str]) -> Device {
        let mut capabilities: Vec<Capability> = natives.iter().map(|n| reported(n)).collect();
        bind_capabilities(model, &mut capabilities);
        Device {
            id: "buttplug:7".to_string(),
            provider: ProviderId::Buttplug,
            name: model.to_string(),
            kind: Some(model.to_string()),
            battery: None,
            capabilities,
            capability_source: "reported",
            class_marks: Vec::new(),
            diagnostics: None,
        }
    }
    fn fredorch() -> Device {
        enumerated("Fredorch Device", &[POSITION_NATIVE])
    }
    fn snapshot(ceiling: u8) -> GateSnapshot {
        GateSnapshot {
            armed: true,
            target_configured: true,
            ceiling,
        }
    }
    fn function(feature: &str, strength: i64) -> OutputIntent {
        OutputIntent::Function(FunctionIntent {
            feature: feature.into(),
            strength,
            time_ms: 30,
            toy: Some("buttplug:7".into()),
        })
    }

    // Validation (5).
    #[test]
    fn suction_bindings_publish_on_the_reported_constrict_output() {
        for model in ["JoyHub RoseBUD", "JoyHub RoseLin"] {
            let d = enumerated(model, &["Vibrate", "Rotate", "Constrict"]);
            let caps = d.caps();
            assert_eq!(caps.max_for("Suction"), Some(20));
            // The raw Pump route is unchanged beside the named alias.
            assert_eq!(caps.max_for("Pump"), Some(3));
            assert_eq!(
                d.to_json()["action_bindings"][0]["evidence"],
                JOYHUB_EVIDENCE
            );
        }
    }
    #[test]
    fn eropair_thrusting_binds_its_thruster_oscillate_output() {
        let d = enumerated(
            "Eropair Thrusting Vibrating Dildo",
            &["Oscillate", "Vibrate"],
        );
        assert_eq!(d.caps().max_for("Thrusting"), Some(20));
        assert_eq!(d.caps().max_for("Oscillate"), Some(20));
        assert_eq!(
            d.to_json()["action_bindings"][0]["evidence"],
            HISMITH_MINI_EVIDENCE
        );
    }
    #[test]
    fn fredorch_position_axis_publishes_thrusting_only() {
        let d = fredorch();
        let caps = d.caps();
        assert_eq!(caps.max_for("Thrusting"), Some(20));
        assert_eq!(caps.max_for(POSITION_NATIVE), None);
        let alias = d
            .capabilities
            .iter()
            .find(|cap| cap.feature == "Thrusting")
            .unwrap();
        // The device-reported step count travels with the alias.
        assert_eq!(alias.steps, Some(15));
        assert_eq!(d.to_json()["action_bindings"][0]["native"], POSITION_NATIVE);
    }
    #[test]
    fn fredorch_thrusting_full_scale_plans_unclamped() {
        let plan = decide_plan(
            &snapshot(20),
            &function("Thrusting", 20),
            &fredorch().caps(),
        )
        .unwrap();
        assert!(!plan.clamped());
        assert!(matches!(plan, AllowedOutput::Function { strength: 20, .. }));
    }
    #[test]
    fn new_bindings_are_evidenced_and_unique_per_model_action() {
        for (index, binding) in ACTION_BINDINGS.iter().enumerate() {
            assert!(
                binding
                    .evidence
                    .starts_with("https://docs.rs/crate/buttplug_server")
            );
            assert!(
                ACTION_BINDINGS[index + 1..]
                    .iter()
                    .all(|other| (other.model, other.action) != (binding.model, binding.action))
            );
        }
    }

    // Adversarial (5).
    #[test]
    fn position_above_the_ceiling_is_refused_by_the_gate() {
        // Owner ruling 2026-11-29: above the ceiling the gate refuses
        // — at a mid ceiling, at the scale top, and at zero.
        for (ceiling, asked) in [(12, 99), (20, 21), (0, 5)] {
            assert_eq!(
                decide_plan(
                    &snapshot(ceiling),
                    &function("Thrusting", asked),
                    &fredorch().caps(),
                )
                .unwrap_err()
                .code,
                ErrorCode::OverCeiling,
                "ceiling {ceiling}, asked {asked}"
            );
        }
        // Control: a request AT the ceiling plans at exactly that
        // strength (the device range tops out at 20, so no clamp).
        let plan = decide_plan(
            &snapshot(12),
            &function("Thrusting", 12),
            &fredorch().caps(),
        )
        .unwrap();
        assert!(!plan.clamped());
        let AllowedOutput::Function { strength, .. } = plan else {
            panic!("function plan expected");
        };
        assert_eq!(strength, 12);
    }
    #[test]
    fn raw_position_outputs_stay_refused_by_name() {
        for name in [POSITION_NATIVE, "Position", "Temperature", "Led", "Spray"] {
            let error =
                decide_plan(&snapshot(20), &function(name, 1), &fredorch().caps()).unwrap_err();
            assert_eq!(error.code, ErrorCode::RequestInvalid);
            assert!(error.message.contains(name));
        }
    }
    #[test]
    fn out_of_scope_position_devices_gain_nothing() {
        // Male-class and scope-unverified position axes: no binding, so the
        // Thrust family stays refused on them.
        for model in [
            "The Handy",
            "Kiiroo Keon",
            "Lovense Solace Pro",
            "Kinky Makers OSSM",
        ] {
            let d = enumerated(model, &[POSITION_NATIVE]);
            assert_eq!(d.capabilities.len(), 1);
            let error =
                decide_plan(&snapshot(20), &function("Thrusting", 1), &d.caps()).unwrap_err();
            assert_eq!(error.code, ErrorCode::CapabilityUnsupported);
        }
    }
    #[test]
    fn unbound_named_actions_are_refused_never_remapped() {
        // Suction without its binding (Rose Vore: undescribed constrict),
        // and Thrusting on a model whose only binding is Suction.
        let rose_vore = enumerated("JoyHub Rose Vore", &["Rotate", "Constrict"]);
        let rosebud = enumerated("JoyHub RoseBUD", &["Vibrate", "Rotate", "Constrict"]);
        for (d, action) in [
            (&rose_vore, "Suction"),
            (&rosebud, "Thrusting"),
            (&rosebud, "Fingering"),
        ] {
            let error = decide_plan(&snapshot(20), &function(action, 1), &d.caps()).unwrap_err();
            assert_eq!(error.code, ErrorCode::CapabilityUnsupported);
            assert!(error.message.contains(action));
        }
    }
    #[test]
    fn stop_is_supreme_over_every_new_binding() {
        let disarmed = GateSnapshot {
            armed: false,
            target_configured: false,
            ceiling: 0,
        };
        let provider = FakeButtplug::new();
        for d in [fredorch(), enumerated("JoyHub RoseBUD", &["Constrict"])] {
            assert_eq!(
                decide_plan(&disarmed, &OutputIntent::Stop, &d.caps()).unwrap(),
                AllowedOutput::Stop
            );
            assert_eq!(
                decide_plan(&disarmed, &function("Thrusting", 1), &d.caps())
                    .unwrap_err()
                    .code,
                ErrorCode::TargetUnconfigured
            );
            provider.execute(&AllowedOutput::Stop).unwrap();
            assert!(provider.zero().unwrap());
        }
        assert_eq!(*provider.zero_log().lock().unwrap(), 2);
    }

    // Deterministic replay: one fixture session through the gate and the
    // recording provider, three runs, byte-identical FNV-1a-64 stream hashes.
    fn fnv1a(bytes: &[u8]) -> u64 {
        bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
            (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3)
        })
    }
    fn replay_once() -> u64 {
        let provider = FakeButtplug::new();
        let log = provider.executed_log();
        let rosebud = enumerated("JoyHub RoseBUD", &["Vibrate", "Rotate", "Constrict"]);
        let eropair = enumerated(
            "Eropair Thrusting Vibrating Dildo",
            &["Oscillate", "Vibrate"],
        );
        let pattern = OutputIntent::Pattern(PatternIntent {
            features: "s".into(),
            interval_ms: 250,
            strengths: vec![4, 12, 18, 9],
            time_ms: 10,
            toy: Some("buttplug:7".into()),
        });
        let fredorch = fredorch();
        // Every step sits within the session ceiling of 18: since the
        // 2026-11-29 ruling an over-ceiling step refuses, and a refused
        // step is not a replayable execution.
        let session: [(&Device, OutputIntent); 6] = [
            (&rosebud, function("Suction", 15)),
            (&rosebud, pattern),
            (&eropair, function("Thrusting", 17)),
            (&fredorch, function("Thrusting", 7)),
            (&fredorch, function("Thrusting", 18)),
            (&fredorch, OutputIntent::Stop),
        ];
        for (d, intent) in &session {
            let plan = decide_plan(&snapshot(18), intent, &d.caps()).unwrap();
            provider.execute(&plan).unwrap();
        }
        let stream = format!("{:?}", log.lock().unwrap());
        fnv1a(stream.as_bytes())
    }
    #[test]
    fn fixture_session_replays_byte_identically_three_times() {
        let hashes = [replay_once(), replay_once(), replay_once()];
        println!("for_her replay fnv1a64: {:016x} x3", hashes[0]);
        assert!(hashes.iter().all(|hash| *hash == hashes[0]));
    }
}

// origin_lane: ntranch; content_label: nsfw
// Evidence: IoST expansion census 2026-11-30 rows 181 (Hush) and 195
// (Tenera) — the Lovense delta of ache growth Phase 2 batch 1;
// pinned buttplug_server_device_config 12.0.1 lovense.yml (named
// definitions "Lovense Hush" identifier Z and "Lovense Tenera"
// identifier Q, both inheriting the vibrate-only protocol defaults).
// Mock/fixture tests only.
#[cfg(test)]
mod growth_batch1_tests {
    use super::*;
    use crate::decide::{FunctionIntent, decide_plan};

    fn toy(name: &str, toy_type: &str, functions: Option<Vec<String>>) -> Toy {
        Toy {
            id: "growth-batch1".into(),
            name: name.into(),
            toy_type: Some(toy_type.into()),
            battery: Some(64),
            functions,
        }
    }
    fn snapshot() -> GateSnapshot {
        GateSnapshot {
            armed: true,
            target_configured: true,
            ceiling: 20,
        }
    }
    fn intent(action: &str) -> OutputIntent {
        OutputIntent::Function(FunctionIntent {
            feature: action.into(),
            strength: 10,
            time_ms: 5,
            toy: None,
        })
    }
    fn cap(feature: &str, max: u8) -> Capability {
        Capability {
            feature: feature.to_string(),
            native: feature.to_string(),
            max: Some(max),
            steps: Some(20),
        }
    }
    fn ble_device(model: &str, capabilities: Vec<Capability>) -> Device {
        Device {
            kind: Some(model.to_string()),
            name: model.to_string(),
            capabilities,
            ..FakeButtplug::fixture_devices().remove(0)
        }
    }

    // Validation.

    #[test]
    fn hush_reported_vibrate_maps_through_the_gate() {
        let d = toy_to_device(&toy("Lovense Hush", "hush", Some(vec!["Vibrate".into()])));
        assert_eq!(d.capability_source, "reported");
        assert_eq!(d.caps().max_for("Vibrate"), Some(20));
        assert!(decide_plan(&snapshot(), &intent("Vibrate"), &d.caps()).is_ok());
        // Nothing beyond the reported set exists: an unreported
        // function is refused by name.
        assert_eq!(
            decide_plan(&snapshot(), &intent("Suction"), &d.caps())
                .unwrap_err()
                .code,
            ErrorCode::CapabilityUnsupported
        );
    }

    #[test]
    fn tenera_reported_suction_maps_through_the_gate() {
        let d = toy_to_device(&toy(
            "Lovense Tenera",
            "tenera",
            Some(vec!["Suction".into()]),
        ));
        assert_eq!(d.capability_source, "reported");
        assert_eq!(d.caps().max_for("Suction"), Some(20));
        assert!(decide_plan(&snapshot(), &intent("Suction"), &d.caps()).is_ok());
        assert_eq!(
            decide_plan(&snapshot(), &intent("Vibrate"), &d.caps())
                .unwrap_err()
                .code,
            ErrorCode::CapabilityUnsupported
        );
    }

    #[test]
    fn tenera_ble_enumeration_reports_its_suction_reduction() {
        // The named BLE definition models vibration only (the
        // pinned config's defaults); the dropped suction is
        // reported as data on the device, never silently.
        let d = ble_device("Lovense Tenera", vec![cap("Vibrate", 20)]);
        let json = d.to_json();
        assert_eq!(
            json["route_reductions"][0]["dropped_features"][0],
            "Suction"
        );
        assert_eq!(json["route_reductions"][0]["evidence"], MAPPING_EVIDENCE);
        // If a future configuration models suction on this route,
        // the reduction disappears with the loss.
        let restored = ble_device(
            "Lovense Tenera",
            vec![cap("Vibrate", 20), cap("Suction", 20)],
        );
        assert!(restored.reductions_json().is_empty());
    }

    #[test]
    fn hush_ble_enumeration_reports_no_reduction() {
        // Hush's physical capability is vibration; the named BLE
        // definition models all of it, so nothing is dropped.
        let d = ble_device("Lovense Hush", vec![cap("Vibrate", 20)]);
        assert!(d.reductions_json().is_empty());
    }

    // Adversarial.

    #[test]
    fn delta_toys_with_unreported_functions_have_no_capabilities() {
        for (name, toy_type) in [("Lovense Hush", "hush"), ("Lovense Tenera", "tenera")] {
            let d = toy_to_device(&toy(name, toy_type, None));
            assert_eq!(d.capability_source, "unreported");
            assert!(d.capabilities.is_empty());
            for action in ["Vibrate", "Suction"] {
                assert_eq!(
                    decide_plan(&snapshot(), &intent(action), &d.caps())
                        .unwrap_err()
                        .code,
                    ErrorCode::CapabilityUnsupported
                );
            }
        }
    }
}
