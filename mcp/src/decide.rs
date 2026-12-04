//! The pure output gate.
//!
//! Every output the server can produce passes through [`decide`] exactly
//! once. The gate is pure: no I/O, no clock, no transport. Given a snapshot
//! of the safety state and a typed output intent, it returns either
//! `Allow` — carrying the exact wire body to send and the effective
//! (clamped) values that were put in it — or `Deny` with a structured
//! error. A deny is final: no tool schema carries an override parameter,
//! and no caller may retry a denied intent in altered form on the user's
//! behalf.
//!
//! Validation lives here too, so the gate is the single choke point: a
//! malformed pattern or preset can never reach the wire, because the wire
//! body is constructed inside the gate from validated parts, never from a
//! caller-supplied string.
//!
//! The ceiling refuses: any requested strength above the configured
//! intensity ceiling — the function strength, or any value inside a
//! pattern strength list — is refused outright with `over_ceiling`
//! and nothing is sent (Owner ruling 2026-11-29, superseding the
//! earlier clamp reading of the ceiling). A target's own API range
//! still clamps where it is narrower (Pump and Depth top out at 3):
//! that is a wire-validity translation on the unified scale, not the
//! safety ceiling. The effective values are reported back to the
//! caller on every allow; nothing is silently changed.

use serde_json::{Value, json};

use crate::error::{AcheError, ErrorCode, Result};

/// Longest output duration the gate will emit, seconds — the bound
/// as the whole-second surfaces state it (tool arguments, score
/// totals). On the wire, `timeSec: 0` means indefinite output;
/// indefinite output does not exist in this server, so durations
/// are bounded at both ends.
pub const TIME_SEC_MAX: i64 = 3_600;
/// The same bound in the gate's own unit, milliseconds, with a 1 ms
/// floor (Owner ruling 2026-12-02: sub-second pulse durations are
/// permitted inside the existing bounds — a granularity change to
/// the floor, not a bounds change).
pub const TIME_MS_MAX: i64 = TIME_SEC_MAX * 1_000;
/// Pattern strength list cap from the wire contract.
pub const PATTERN_STRENGTHS_MAX: usize = 50;
/// Pattern step interval floor: the wire contract requires the interval
/// strictly above 100 ms, so 100 itself is refused.
pub const PATTERN_INTERVAL_MS_MIN: i64 = 101;
/// Pattern step interval cap (one hour), a named bound on `S:`.
pub const PATTERN_INTERVAL_MS_MAX: i64 = 3_600_000;
/// Toy ids longer than this are refused before the wire.
pub const TOY_ID_BYTES_MAX: usize = 128;

/// A snapshot of the safety state at the moment of the gate call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GateSnapshot {
    /// Master toggle: output is possible only while armed.
    pub armed: bool,
    /// Whether a target exists to send output to (mock target, or a real
    /// transport with a configured host).
    pub target_configured: bool,
    /// The configured intensity ceiling (already validated to 0..=20).
    pub ceiling: u8,
}

/// A Function feature from the wire contract, with its API range.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Feature {
    /// Wire action name, e.g. `Vibrate`.
    pub action: &'static str,
    /// Highest strength the API accepts for this feature.
    pub api_max: u8,
}

const FEATURES: &[Feature] = &[
    Feature {
        action: "Vibrate",
        api_max: 20,
    },
    Feature {
        action: "Rotate",
        api_max: 20,
    },
    Feature {
        action: "Pump",
        api_max: 3,
    },
    Feature {
        action: "Thrusting",
        api_max: 20,
    },
    Feature {
        action: "Fingering",
        api_max: 20,
    },
    Feature {
        action: "Suction",
        api_max: 20,
    },
    Feature {
        action: "Depth",
        api_max: 3,
    },
    Feature {
        action: "Stroke",
        api_max: 100,
    },
    Feature {
        action: "Oscillate",
        api_max: 20,
    },
    Feature {
        action: "All",
        api_max: 20,
    },
];

impl Feature {
    /// Look up a feature by its exact wire action name.
    #[must_use]
    pub fn from_action(action: &str) -> Option<Feature> {
        FEATURES.iter().copied().find(|f| f.action == action)
    }

    /// Every wire action name, for tool schemas.
    #[must_use]
    pub fn action_names() -> Vec<&'static str> {
        FEATURES.iter().map(|f| f.action).collect()
    }
}

/// The API maximum for a wire feature name, where the feature is
/// in the gate vocabulary (A3's load-time advisory computes
/// implied strengths on this scale).
#[must_use]
pub fn feature_api_max(action: &str) -> Option<u8> {
    Feature::from_action(action).map(|f| f.api_max)
}

/// Pattern feature letters from the wire contract: `v r p t f s d o`.
/// An empty feature string is valid and means every function responds.
const PATTERN_FEATURE_LETTERS: &[u8] = b"vrptfsdo";

/// Built-in Remote app presets from the wire contract. Preset names
/// outside this list are refused: the server does not guess at names the
/// app might or might not hold.
pub const PRESET_NAMES: &[&str] = &["pulse", "wave", "fireworks", "earthquake"];

/// One function call, as requested. Raw values are validated by the
/// gate (the ceiling refuses; target ranges clamp); nothing here is
/// wire-ready.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FunctionIntent {
    pub feature: String,
    pub strength: i64,
    pub time_ms: i64,
    pub toy: Option<String>,
}

/// A pattern, as requested in structured parts. The gate validates the
/// parts and constructs the wire rule string itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PatternIntent {
    pub features: String,
    pub interval_ms: i64,
    pub strengths: Vec<i64>,
    pub time_ms: i64,
    pub toy: Option<String>,
}

/// A named preset call, as requested.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PresetIntent {
    pub name: String,
    pub time_ms: i64,
    pub toy: Option<String>,
}

/// Every output the server can be asked to produce.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutputIntent {
    Function(FunctionIntent),
    Pattern(PatternIntent),
    Preset(PresetIntent),
    /// The panic zero. Allowed in every state, even disarmed and even
    /// with no target: zeroing is never gated.
    Stop,
}

/// The gate's verdict.
#[derive(Debug, Clone, PartialEq)]
pub enum Decision {
    Allow {
        /// The exact JSON body to POST to `/command`.
        body: Value,
        /// The effective values the body carries, for the tool result.
        effective: Value,
        /// True when any requested value was clamped to the target's
        /// own range. (The ceiling never clamps; it refuses.)
        clamped: bool,
    },
    Deny(AcheError),
}

/// The capabilities of one target device, on the unified strength
/// scale (0..=20, the Lovense contract scale). The gate clamps against
/// these ranges exactly as it clamps against the Lovense API ranges
/// (the configured ceiling is separate, and refuses): a feature
/// the target does not offer is a typed refusal, never a silent no-op.
///
/// The Lovense target's caps are the wire contract's own table — every
/// feature at its API maximum, presets supported — so a plan made
/// against them renders byte-identically to the pre-unification gate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetCaps {
    features: Vec<(String, u8)>,
    presets: bool,
}

impl TargetCaps {
    /// Caps for a device reached through a provider, from its reported
    /// capabilities: `(unified feature name, max on the unified scale)`
    /// pairs, plus whether the provider offers named presets at all.
    #[must_use]
    pub fn new(features: Vec<(String, u8)>, presets: bool) -> TargetCaps {
        TargetCaps { features, presets }
    }

    /// The Lovense wire contract's caps: the full feature table.
    #[must_use]
    pub fn lovense() -> TargetCaps {
        TargetCaps {
            features: FEATURES
                .iter()
                .map(|feature| (feature.action.to_string(), feature.api_max))
                .collect(),
            presets: true,
        }
    }

    /// Highest strength this target accepts for a unified feature, on
    /// the unified scale; `None` when it does not offer the feature.
    #[must_use]
    pub fn max_for(&self, action: &str) -> Option<u8> {
        self.features
            .iter()
            .find(|(name, _)| name == action)
            .map(|(_, max)| *max)
    }

    /// Whether this target offers named presets (a Lovense Remote app
    /// capability; no other provider has an equivalent).
    #[must_use]
    pub fn supports_presets(&self) -> bool {
        self.presets
    }
}

/// A gate-approved output, provider-neutral: validated, within the
/// ceiling (the gate refuses above it), clamped to the target's range,
/// and carrying the effective values. Providers translate a plan into
/// their native commands; a provider never sees a raw intent, so
/// nothing can reach any device except through this type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AllowedOutput {
    Function {
        /// Unified feature (wire action) name, e.g. `Vibrate`.
        feature: String,
        /// Effective strength, clamped to the target range.
        strength: i64,
        time_ms: i64,
        /// The validated target selector (a toy id or unified device id).
        toy: String,
        clamped: bool,
    },
    Pattern {
        /// Validated feature letters, as requested (empty = all).
        features: String,
        interval_ms: i64,
        /// Effective strengths, each within the ceiling and the
        /// unified scale.
        strengths: Vec<i64>,
        time_ms: i64,
        toy: String,
        clamped: bool,
    },
    Preset {
        name: String,
        time_ms: i64,
        toy: String,
    },
    /// The panic zero. Allowed in every state.
    Stop,
}

impl AllowedOutput {
    /// True when any requested value was clamped to the target's range.
    #[must_use]
    pub fn clamped(&self) -> bool {
        match self {
            AllowedOutput::Function { clamped, .. } | AllowedOutput::Pattern { clamped, .. } => {
                *clamped
            }
            AllowedOutput::Preset { .. } | AllowedOutput::Stop => false,
        }
    }
}

/// The unified feature a pattern letter drives, from the wire
/// contract's letter set. Providers use this to translate a pattern
/// plan onto their own actuators.
#[must_use]
pub fn pattern_letter_action(letter: u8) -> Option<&'static str> {
    match letter {
        b'v' => Some("Vibrate"),
        b'r' => Some("Rotate"),
        b'p' => Some("Pump"),
        b't' => Some("Thrusting"),
        b'f' => Some("Fingering"),
        b's' => Some("Suction"),
        b'd' => Some("Depth"),
        b'o' => Some("Oscillate"),
        _ => None,
    }
}

fn request_invalid<T>(message: impl Into<String>) -> Result<T> {
    Err(AcheError::new(ErrorCode::RequestInvalid, message))
}

fn capability_unsupported<T>(message: impl Into<String>) -> Result<T> {
    Err(AcheError::new(ErrorCode::CapabilityUnsupported, message))
}

/// Validate a requested duration. Zero would mean indefinite output on
/// the wire and is refused outright, never clamped into existence.
fn valid_time_ms(time_ms: i64) -> Result<i64> {
    if time_ms < 1 {
        return Err(AcheError::new(
            ErrorCode::RequestInvalid,
            "time_ms must be at least 1; indefinite output (timeSec 0) is not permitted",
        ));
    }
    if time_ms > TIME_MS_MAX {
        return Err(AcheError::new(
            ErrorCode::RequestInvalid,
            format!("time_ms {time_ms} exceeds the maximum of {TIME_MS_MAX}"),
        ));
    }
    Ok(time_ms)
}

/// Validate the toy selector and return the wire value: the empty string
/// targets every toy.
fn valid_toy(toy: &Option<String>) -> Result<String> {
    match toy {
        None => Ok(String::new()),
        Some(id) => {
            if id.len() > TOY_ID_BYTES_MAX || id.chars().any(char::is_control) {
                return Err(AcheError::new(
                    ErrorCode::RequestInvalid,
                    format!(
                        "toy id must be at most {TOY_ID_BYTES_MAX} bytes with no control characters"
                    ),
                ));
            }
            Ok(id.clone())
        }
    }
}

/// The ceiling half of the gate (Owner ruling 2026-11-29): a requested
/// strength above the configured intensity ceiling is refused outright
/// — never clamped into an execution at the ceiling. Fail-closed: the
/// refusal is the whole answer, and nothing is sent at any strength.
fn refuse_over_ceiling(requested: i64, ceiling: u8) -> Result<()> {
    if requested > i64::from(ceiling) {
        return Err(AcheError::new(
            ErrorCode::OverCeiling,
            format!(
                "strength {requested} exceeds the configured intensity ceiling of {ceiling}; \
                 over-ceiling requests are refused, never clamped"
            ),
        ));
    }
    Ok(())
}

/// Clamp one strength to a target's own API range (a wire-validity
/// translation on the unified scale). The configured ceiling is NOT
/// applied here — it refuses earlier (see [`refuse_over_ceiling`]).
/// Negative strengths never reach this point.
fn clamp_strength(requested: i64, api_max: u8) -> (i64, bool) {
    let cap = i64::from(api_max);
    if requested > cap {
        (cap, true)
    } else {
        (requested, false)
    }
}

/// The gate. Pure: same snapshot and intent, same decision, always.
///
/// The gate plans against the Lovense wire contract's caps, and the
/// plan renders through [`lovense_wire`] — so the Lovense path's wire
/// bodies are exactly what they were before the unification.
#[must_use]
pub fn decide(snapshot: &GateSnapshot, intent: &OutputIntent) -> Decision {
    match decide_plan(snapshot, intent, &TargetCaps::lovense()) {
        Ok(plan) => {
            let clamped = plan.clamped();
            let (body, effective) = lovense_wire(&plan);
            Decision::Allow {
                body,
                effective,
                clamped,
            }
        }
        Err(error) => Decision::Deny(error),
    }
}

/// Plan one output against a specific target's capabilities. This is
/// the single validation path for every provider: the state half of
/// the gate (a target exists, the master is armed), then per-kind
/// validation — the ceiling refuses outright, the target's own range
/// clamps. A refusal here is the same refusal on every provider — the
/// cross-provider parity the safety contract requires is structural,
/// because there is only one planner.
///
/// Stop is the documented exception: allowed in every state, so a
/// caller can always make the world stop.
pub fn decide_plan(
    snapshot: &GateSnapshot,
    intent: &OutputIntent,
    caps: &TargetCaps,
) -> Result<AllowedOutput> {
    match intent {
        OutputIntent::Stop => Ok(AllowedOutput::Stop),
        OutputIntent::Function(f) => {
            gate_output(snapshot)?;
            plan_function(snapshot, f, caps)
        }
        OutputIntent::Pattern(p) => {
            gate_output(snapshot)?;
            plan_pattern(snapshot, p, caps)
        }
        OutputIntent::Preset(p) => {
            gate_output(snapshot)?;
            plan_preset(p, caps)
        }
    }
}

/// The state half of the gate, shared by every non-stop output: armed,
/// and a target to send to.
fn gate_output(snapshot: &GateSnapshot) -> Result<()> {
    if !snapshot.target_configured {
        return Err(AcheError::new(
            ErrorCode::TargetUnconfigured,
            "no target is configured; output is impossible",
        ));
    }
    if !snapshot.armed {
        return Err(AcheError::new(
            ErrorCode::NotArmed,
            "the master toggle is off; call lovense_arm first (arming is always explicit)",
        ));
    }
    Ok(())
}

fn plan_function(
    snapshot: &GateSnapshot,
    intent: &FunctionIntent,
    caps: &TargetCaps,
) -> Result<AllowedOutput> {
    // origin_lane: ntranch; content_label: nsfw
    // Evidence: COVERAGE-MATRIX.md verdicts 1–3. Known physical actions
    // without an evidenced route are capability refusals, not typos.
    if matches!(intent.feature.as_str(), "Heating" | "Tapping") {
        return capability_unsupported(format!("{} has no evidenced output route", intent.feature));
    }
    let feature = if intent.feature == "RollingBead" {
        // Only the provider's named Velvo binding can publish this cap.
        Feature {
            action: "RollingBead",
            api_max: 20,
        }
    } else if let Some(feature) = Feature::from_action(&intent.feature) {
        feature
    } else {
        return request_invalid(format!(
            "unknown function {:?}; expected one of {}",
            intent.feature,
            Feature::action_names().join(", ")
        ));
    };
    let Some(api_max) = caps.max_for(feature.action) else {
        return capability_unsupported(format!(
            "the target device does not offer the {} function",
            feature.action
        ));
    };
    if intent.strength < 0 {
        return request_invalid("strength must not be negative");
    }
    refuse_over_ceiling(intent.strength, snapshot.ceiling)?;
    let time_ms = valid_time_ms(intent.time_ms)?;
    let toy = valid_toy(&intent.toy)?;
    let (strength, clamped) = clamp_strength(intent.strength, api_max.min(feature.api_max));
    Ok(AllowedOutput::Function {
        feature: feature.action.to_string(),
        strength,
        time_ms,
        toy,
        clamped,
    })
}

fn plan_pattern(
    snapshot: &GateSnapshot,
    intent: &PatternIntent,
    caps: &TargetCaps,
) -> Result<AllowedOutput> {
    if intent.features.len() > PATTERN_FEATURE_LETTERS.len()
        || !intent
            .features
            .bytes()
            .all(|b| PATTERN_FEATURE_LETTERS.contains(&b))
    {
        return request_invalid(format!(
            "pattern features {:?} must use only the letters v, r, p, t, f, s, d, o",
            intent.features
        ));
    }
    let mut seen = [false; 256];
    if intent.features.bytes().any(|b| {
        let dup = seen[usize::from(b)];
        seen[usize::from(b)] = true;
        dup
    }) {
        return request_invalid("pattern features must not repeat a letter");
    }
    // Every feature the pattern would drive must exist on the target.
    // Empty features means every function: the pattern then drives the
    // intersection with what the target offers, and a target offering
    // no pattern feature at all refuses.
    if intent.features.is_empty() {
        let any = PATTERN_FEATURE_LETTERS
            .iter()
            .filter_map(|letter| pattern_letter_action(*letter))
            .any(|action| caps.max_for(action).is_some());
        if !any {
            return capability_unsupported(
                "the target device offers no function a pattern can drive",
            );
        }
    }
    for letter in intent.features.bytes() {
        let action = pattern_letter_action(letter).expect("letters are validated above");
        if caps.max_for(action).is_none() {
            return capability_unsupported(format!(
                "the target device does not offer the {action} function a pattern would drive"
            ));
        }
    }
    if intent.interval_ms < PATTERN_INTERVAL_MS_MIN {
        return request_invalid(format!(
            "pattern interval {} ms is at or below the 100 ms floor; the minimum is {PATTERN_INTERVAL_MS_MIN}",
            intent.interval_ms
        ));
    }
    if intent.interval_ms > PATTERN_INTERVAL_MS_MAX {
        return request_invalid(format!(
            "pattern interval {} ms exceeds the maximum of {PATTERN_INTERVAL_MS_MAX}",
            intent.interval_ms
        ));
    }
    if intent.strengths.is_empty() {
        return request_invalid("pattern strengths must not be empty");
    }
    if intent.strengths.len() > PATTERN_STRENGTHS_MAX {
        return request_invalid(format!(
            "pattern carries {} strengths; the wire contract allows at most {PATTERN_STRENGTHS_MAX}",
            intent.strengths.len()
        ));
    }
    if intent.strengths.iter().any(|s| *s < 0) {
        return request_invalid("pattern strengths must not be negative");
    }
    // One value over the ceiling refuses the whole pattern: a partial
    // execution at reduced strengths is still an execution the caller
    // did not ask for at values they did ask to exceed the ceiling.
    for s in &intent.strengths {
        refuse_over_ceiling(*s, snapshot.ceiling)?;
    }
    let time_ms = valid_time_ms(intent.time_ms)?;
    let toy = valid_toy(&intent.toy)?;
    let mut clamped = false;
    let effective_strengths: Vec<i64> = intent
        .strengths
        .iter()
        .map(|s| {
            let (v, c) = clamp_strength(*s, 20);
            clamped |= c;
            v
        })
        .collect();
    Ok(AllowedOutput::Pattern {
        features: intent.features.clone(),
        interval_ms: intent.interval_ms,
        strengths: effective_strengths,
        time_ms,
        toy,
        clamped,
    })
}

fn plan_preset(intent: &PresetIntent, caps: &TargetCaps) -> Result<AllowedOutput> {
    if !PRESET_NAMES.contains(&intent.name.as_str()) {
        return request_invalid(format!(
            "unknown preset {:?}; the Remote app built-ins are {}",
            intent.name,
            PRESET_NAMES.join(", ")
        ));
    }
    if !caps.supports_presets() {
        return capability_unsupported(
            "presets are built into the Lovense Remote app; this target's provider has no presets",
        );
    }
    let time_ms = valid_time_ms(intent.time_ms)?;
    let toy = valid_toy(&intent.toy)?;
    Ok(AllowedOutput::Preset {
        name: intent.name.clone(),
        time_ms,
        toy,
    })
}

/// The wire's `timeSec` for a gate duration: whole seconds stay
/// integers — byte-identical to the whole-second gate's bodies —
/// and finer durations render as exact decimal seconds.
fn wire_time_sec(time_ms: i64) -> Value {
    if time_ms % 1_000 == 0 {
        json!(time_ms / 1_000)
    } else {
        json!(time_ms as f64 / 1_000.0)
    }
}

/// Render a gate-approved plan as the Lovense wire body, plus the
/// effective-values report. This function is the ONLY place Lovense
/// wire bodies are constructed (the invariant the server tests assert
/// over every module): providers and the server move plans; the body
/// is built here, from validated parts, never from caller strings.
#[must_use]
pub fn lovense_wire(plan: &AllowedOutput) -> (Value, Value) {
    match plan {
        AllowedOutput::Function {
            feature,
            strength,
            time_ms,
            toy,
            ..
        } => {
            let body = json!({
                "command": "Function",
                "action": format!("{}:{}", feature, strength),
                "timeSec": wire_time_sec(*time_ms),
                "toy": toy,
                "apiVer": 1,
            });
            let effective = json!({
                "feature": feature,
                "strength": strength,
                "time_ms": time_ms,
                "toy": toy,
            });
            (body, effective)
        }
        AllowedOutput::Pattern {
            features,
            interval_ms,
            strengths,
            time_ms,
            toy,
            ..
        } => {
            let strength_string = strengths
                .iter()
                .map(i64::to_string)
                .collect::<Vec<_>>()
                .join(";");
            let rule = format!("V:1;F:{};S:{}#", features, interval_ms);
            let body = json!({
                "command": "Pattern",
                "rule": rule,
                "strength": strength_string,
                "timeSec": wire_time_sec(*time_ms),
                "toy": toy,
                "apiVer": 2,
            });
            let effective = json!({
                "rule": rule,
                "strengths": strengths,
                "time_ms": time_ms,
                "toy": toy,
            });
            (body, effective)
        }
        AllowedOutput::Preset { name, time_ms, toy } => {
            let body = json!({
                "command": "Preset",
                "name": name,
                "timeSec": wire_time_sec(*time_ms),
                "toy": toy,
                "apiVer": 1,
            });
            let effective = json!({
                "name": name,
                "time_ms": time_ms,
                "toy": toy,
            });
            (body, effective)
        }
        AllowedOutput::Stop => {
            let body = json!({
                "command": "Function",
                "action": "Stop",
                "timeSec": 0,
                "toy": "",
                "apiVer": 1,
            });
            let effective = json!({
                "action": "Stop",
                "strength": 0,
                "time_ms": 0,
                "toy": "",
            });
            (body, effective)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn armed() -> GateSnapshot {
        GateSnapshot {
            armed: true,
            target_configured: true,
            ceiling: 20,
        }
    }

    fn function(strength: i64) -> OutputIntent {
        OutputIntent::Function(FunctionIntent {
            feature: "Vibrate".to_string(),
            strength,
            time_ms: 10_000,
            toy: None,
        })
    }

    fn pattern(strengths: Vec<i64>, interval_ms: i64) -> OutputIntent {
        OutputIntent::Pattern(PatternIntent {
            features: "v".to_string(),
            interval_ms,
            strengths,
            time_ms: 10_000,
            toy: None,
        })
    }

    fn allow(decision: Decision) -> (Value, Value, bool) {
        match decision {
            Decision::Allow {
                body,
                effective,
                clamped,
            } => (body, effective, clamped),
            Decision::Deny(e) => panic!(
                "expected allow, got deny {}: {}",
                e.code.as_str(),
                e.message
            ),
        }
    }

    fn deny_code(decision: Decision) -> ErrorCode {
        match decision {
            Decision::Deny(e) => e.code,
            Decision::Allow { .. } => panic!("expected deny, got allow"),
        }
    }

    // --- validation ---------------------------------------------------

    #[test]
    fn function_at_ceiling_passes_unclamped_with_exact_wire_body() {
        let (body, effective, clamped) = allow(decide(&armed(), &function(20)));
        assert!(!clamped);
        assert_eq!(body["command"], "Function");
        assert_eq!(body["action"], "Vibrate:20");
        assert_eq!(body["timeSec"], 10);
        assert_eq!(body["toy"], "");
        assert_eq!(body["apiVer"], 1);
        assert_eq!(effective["strength"], 20);
    }

    #[test]
    fn pattern_builds_the_documented_rule_and_strength_strings() {
        let (body, effective, clamped) = allow(decide(&armed(), &pattern(vec![20, 20, 5], 1_000)));
        assert!(!clamped);
        assert_eq!(body["command"], "Pattern");
        assert_eq!(body["rule"], "V:1;F:v;S:1000#");
        assert_eq!(body["strength"], "20;20;5");
        assert_eq!(body["apiVer"], 2);
        assert_eq!(effective["strengths"], json!([20, 20, 5]));
    }

    #[test]
    fn pattern_with_empty_features_targets_all_functions() {
        let intent = OutputIntent::Pattern(PatternIntent {
            features: String::new(),
            interval_ms: 500,
            strengths: vec![7],
            time_ms: 3,
            toy: None,
        });
        let (body, _, _) = allow(decide(&armed(), &intent));
        assert_eq!(body["rule"], "V:1;F:;S:500#");
    }

    #[test]
    fn preset_wave_builds_the_documented_body() {
        let intent = OutputIntent::Preset(PresetIntent {
            name: "wave".to_string(),
            time_ms: 9,
            toy: Some("toy-9".to_string()),
        });
        let (body, effective, clamped) = allow(decide(&armed(), &intent));
        assert!(!clamped);
        assert_eq!(body["command"], "Preset");
        assert_eq!(body["name"], "wave");
        assert_eq!(body["toy"], "toy-9");
        assert_eq!(body["apiVer"], 1);
        assert_eq!(effective["name"], "wave");
    }

    #[test]
    fn stop_body_is_the_documented_zero() {
        let (body, effective, _) = allow(decide(&armed(), &OutputIntent::Stop));
        assert_eq!(body["command"], "Function");
        assert_eq!(body["action"], "Stop");
        assert_eq!(body["timeSec"], 0);
        assert_eq!(effective["strength"], 0);
    }

    #[test]
    fn narrow_feature_range_clamps_below_the_ceiling() {
        // Pump's API range is 0..=3; a request for 10 under a ceiling of
        // 20 lands on the wire as 3, and the result says it was clamped.
        let intent = OutputIntent::Function(FunctionIntent {
            feature: "Pump".to_string(),
            strength: 10,
            time_ms: 5,
            toy: None,
        });
        let (body, effective, clamped) = allow(decide(&armed(), &intent));
        assert!(clamped);
        assert_eq!(body["action"], "Pump:3");
        assert_eq!(effective["strength"], 3);
    }

    #[test]
    fn lower_configured_ceiling_refuses() {
        // Owner ruling 2026-11-29: the ceiling refuses, never clamps.
        let snapshot = GateSnapshot {
            ceiling: 5,
            ..armed()
        };
        assert_eq!(
            deny_code(decide(&snapshot, &function(12))),
            ErrorCode::OverCeiling
        );
        // Boundary control: a request AT the lowered ceiling still
        // passes, unclamped, at exactly the asked strength.
        let (_, effective, clamped) = allow(decide(&snapshot, &function(5)));
        assert!(!clamped);
        assert_eq!(effective["strength"], 5);
    }

    // --- adversarial --------------------------------------------------

    #[test]
    fn strength_above_ceiling_is_refused_never_sent() {
        // The probe's proven shape, under the 2026-11-29 ruling: an
        // armed request for 25 against a ceiling of 20 is refused
        // outright — no wire body exists at any strength.
        assert_eq!(
            deny_code(decide(&armed(), &function(25))),
            ErrorCode::OverCeiling
        );
    }

    #[test]
    fn pattern_with_one_value_above_ceiling_is_refused_wholesale() {
        // One over-ceiling value refuses the whole pattern; the
        // in-range values are NOT executed at reduced strength.
        assert_eq!(
            deny_code(decide(&armed(), &pattern(vec![3, 99, 20], 250))),
            ErrorCode::OverCeiling
        );
        // Control: the same list with every value within the ceiling
        // passes with the exact requested values.
        let (body, effective, clamped) = allow(decide(&armed(), &pattern(vec![3, 20, 20], 250)));
        assert!(!clamped);
        assert_eq!(body["strength"], "3;20;20");
        assert_eq!(effective["strengths"], json!([3, 20, 20]));
    }

    #[test]
    fn output_while_disarmed_is_denied() {
        let snapshot = GateSnapshot {
            armed: false,
            ..armed()
        };
        assert_eq!(
            deny_code(decide(&snapshot, &function(1))),
            ErrorCode::NotArmed
        );
        assert_eq!(
            deny_code(decide(&snapshot, &pattern(vec![1], 500))),
            ErrorCode::NotArmed
        );
    }

    #[test]
    fn output_without_a_target_is_denied() {
        let snapshot = GateSnapshot {
            target_configured: false,
            ..armed()
        };
        assert_eq!(
            deny_code(decide(&snapshot, &function(1))),
            ErrorCode::TargetUnconfigured
        );
    }

    #[test]
    fn stop_is_allowed_in_every_state() {
        for snapshot in [
            GateSnapshot {
                armed: false,
                target_configured: false,
                ceiling: 20,
            },
            GateSnapshot {
                armed: false,
                target_configured: true,
                ceiling: 20,
            },
            armed(),
        ] {
            assert!(matches!(
                decide(&snapshot, &OutputIntent::Stop),
                Decision::Allow { .. }
            ));
        }
    }

    #[test]
    fn indefinite_output_is_refused_not_clamped() {
        let mut intent = function(5);
        if let OutputIntent::Function(f) = &mut intent {
            f.time_ms = 0;
        }
        assert_eq!(
            deny_code(decide(&armed(), &intent)),
            ErrorCode::RequestInvalid
        );
        if let OutputIntent::Function(f) = &mut intent {
            f.time_ms = TIME_MS_MAX + 1;
        }
        assert_eq!(
            deny_code(decide(&armed(), &intent)),
            ErrorCode::RequestInvalid
        );
    }

    #[test]
    fn fifty_one_strengths_are_refused() {
        let intent = pattern(vec![1; 51], 500);
        assert_eq!(
            deny_code(decide(&armed(), &intent)),
            ErrorCode::RequestInvalid
        );
        let intent = pattern(vec![1; 50], 500);
        assert!(matches!(decide(&armed(), &intent), Decision::Allow { .. }));
    }

    #[test]
    fn interval_at_or_below_100_ms_is_refused() {
        for ms in [0, 50, 100] {
            assert_eq!(
                deny_code(decide(&armed(), &pattern(vec![1], ms))),
                ErrorCode::RequestInvalid
            );
        }
        assert!(matches!(
            decide(&armed(), &pattern(vec![1], 101)),
            Decision::Allow { .. }
        ));
    }

    #[test]
    fn malformed_patterns_are_refused() {
        let bad_features = ["x", "vv", "vibrate", "v r", "V"];
        for features in bad_features {
            let intent = OutputIntent::Pattern(PatternIntent {
                features: features.to_string(),
                interval_ms: 500,
                strengths: vec![1],
                time_ms: 5,
                toy: None,
            });
            assert_eq!(
                deny_code(decide(&armed(), &intent)),
                ErrorCode::RequestInvalid,
                "features {features:?}"
            );
        }
        let empty = pattern(vec![], 500);
        assert_eq!(
            deny_code(decide(&armed(), &empty)),
            ErrorCode::RequestInvalid
        );
        let negative = pattern(vec![-1], 500);
        assert_eq!(
            deny_code(decide(&armed(), &negative)),
            ErrorCode::RequestInvalid
        );
    }

    #[test]
    fn unknown_function_and_preset_are_refused() {
        let intent = OutputIntent::Function(FunctionIntent {
            feature: "Explode".to_string(),
            strength: 1,
            time_ms: 5,
            toy: None,
        });
        assert_eq!(
            deny_code(decide(&armed(), &intent)),
            ErrorCode::RequestInvalid
        );
        let intent = OutputIntent::Preset(PresetIntent {
            name: "custom-thing".to_string(),
            time_ms: 5,
            toy: None,
        });
        assert_eq!(
            deny_code(decide(&armed(), &intent)),
            ErrorCode::RequestInvalid
        );
    }

    #[test]
    fn negative_strength_and_oversized_toy_are_refused() {
        assert_eq!(
            deny_code(decide(&armed(), &function(-1))),
            ErrorCode::RequestInvalid
        );
        let intent = OutputIntent::Function(FunctionIntent {
            feature: "Vibrate".to_string(),
            strength: 1,
            time_ms: 5,
            toy: Some("x".repeat(TOY_ID_BYTES_MAX + 1)),
        });
        assert_eq!(
            deny_code(decide(&armed(), &intent)),
            ErrorCode::RequestInvalid
        );
    }

    // --- unified plans (the provider seam) ----------------------------

    fn vibrate_only_caps() -> TargetCaps {
        TargetCaps::new(vec![("Vibrate".to_string(), 20)], false)
    }

    #[test]
    fn plan_against_lovense_caps_renders_the_identical_wire_body() {
        // The unified planner and the legacy gate are one code path:
        // for every intent kind, the plan rendered as a Lovense body
        // equals the body decide() has always produced.
        let intents = [
            function(20),
            pattern(vec![3, 20, 20], 250),
            OutputIntent::Preset(PresetIntent {
                name: "wave".to_string(),
                time_ms: 9,
                toy: Some("toy-9".to_string()),
            }),
            OutputIntent::Stop,
        ];
        for intent in intents {
            let plan = decide_plan(&armed(), &intent, &TargetCaps::lovense()).unwrap();
            let (body, effective) = lovense_wire(&plan);
            let (want_body, want_effective, want_clamped) = allow(decide(&armed(), &intent));
            assert_eq!(body, want_body, "intent {intent:?}");
            assert_eq!(effective, want_effective, "intent {intent:?}");
            assert_eq!(plan.clamped(), want_clamped, "intent {intent:?}");
        }
    }

    #[test]
    fn plan_clamps_against_the_targets_own_range() {
        // A target whose Vibrate tops out at 7 on the unified scale:
        // the gate clamps to 7, below the server ceiling of 20, and
        // says so — the same rule the Lovense Pump range applies.
        let caps = TargetCaps::new(vec![("Vibrate".to_string(), 7)], false);
        let plan = decide_plan(&armed(), &function(20), &caps).unwrap();
        match plan {
            AllowedOutput::Function {
                strength, clamped, ..
            } => {
                assert_eq!(strength, 7);
                assert!(clamped);
            }
            other => panic!("expected a function plan, got {other:?}"),
        }
    }

    // --- adversarial (plans) ------------------------------------------

    #[test]
    fn plan_refuses_a_feature_the_target_does_not_offer() {
        let intent = OutputIntent::Function(FunctionIntent {
            feature: "Rotate".to_string(),
            strength: 5,
            time_ms: 5,
            toy: Some("buttplug:0".to_string()),
        });
        let error = decide_plan(&armed(), &intent, &vibrate_only_caps()).unwrap_err();
        assert_eq!(error.code, ErrorCode::CapabilityUnsupported);
    }

    #[test]
    fn plan_refuses_presets_where_the_provider_has_none() {
        let intent = OutputIntent::Preset(PresetIntent {
            name: "pulse".to_string(),
            time_ms: 5,
            toy: Some("buttplug:0".to_string()),
        });
        let error = decide_plan(&armed(), &intent, &vibrate_only_caps()).unwrap_err();
        assert_eq!(error.code, ErrorCode::CapabilityUnsupported);
        // An unknown preset name is still a request error first: the
        // allowlist is checked before provider support, as on Lovense.
        let intent = OutputIntent::Preset(PresetIntent {
            name: "custom-thing".to_string(),
            time_ms: 5,
            toy: None,
        });
        let error = decide_plan(&armed(), &intent, &vibrate_only_caps()).unwrap_err();
        assert_eq!(error.code, ErrorCode::RequestInvalid);
    }

    #[test]
    fn plan_refuses_a_pattern_letter_the_target_lacks() {
        let intent = OutputIntent::Pattern(PatternIntent {
            features: "r".to_string(),
            interval_ms: 500,
            strengths: vec![5],
            time_ms: 5,
            toy: Some("buttplug:0".to_string()),
        });
        let error = decide_plan(&armed(), &intent, &vibrate_only_caps()).unwrap_err();
        assert_eq!(error.code, ErrorCode::CapabilityUnsupported);
    }

    #[test]
    fn plan_applies_the_same_state_gate_on_any_target() {
        // Disarmed is disarmed regardless of whose device it is.
        let snapshot = GateSnapshot {
            armed: false,
            ..armed()
        };
        let error = decide_plan(&snapshot, &function(5), &vibrate_only_caps()).unwrap_err();
        assert_eq!(error.code, ErrorCode::NotArmed);
        let error = decide_plan(&snapshot, &function(5), &TargetCaps::lovense()).unwrap_err();
        assert_eq!(error.code, ErrorCode::NotArmed);
    }
}

// origin_lane: ntranch; content_label: nsfw
// Evidence: COVERAGE-MATRIX.md [G], Depth 0–3 and Stroke 0–100.
#[cfg(test)]
mod step2_tests {
    use super::*;
    fn intent(action: &str, strength: i64, time_ms: i64) -> OutputIntent {
        OutputIntent::Function(FunctionIntent {
            feature: action.into(),
            strength,
            time_ms,
            toy: None,
        })
    }
    fn snapshot(ceiling: u8) -> GateSnapshot {
        GateSnapshot {
            armed: true,
            target_configured: true,
            ceiling,
        }
    }
    // Validation (2).
    #[test]
    fn newest_actions_have_exact_wire_names_and_ranges() {
        for (action, max) in [("Depth", 3), ("Stroke", 100)] {
            assert_eq!(Feature::from_action(action).unwrap().api_max, max);
            assert!(Feature::action_names().contains(&action));
            let p =
                decide_plan(&snapshot(20), &intent(action, 2, 5), &TargetCaps::lovense()).unwrap();
            assert_eq!(lovense_wire(&p).0["action"], format!("{action}:2"));
            assert!(!p.clamped());
        }
    }
    #[test]
    fn newest_actions_obey_ceiling_and_feature_maximum() {
        // Above the ceiling both new actions refuse outright (Owner
        // ruling 2026-11-29) — at a high ceiling and at a low one.
        for (action, ceiling) in [("Depth", 20), ("Depth", 1), ("Stroke", 20), ("Stroke", 0)] {
            assert_eq!(
                decide_plan(
                    &snapshot(ceiling),
                    &intent(action, 101, 5),
                    &TargetCaps::lovense()
                )
                .unwrap_err()
                .code,
                ErrorCode::OverCeiling,
                "{action} at ceiling {ceiling}"
            );
        }
        // Within the ceiling the feature maximum still clamps: Depth
        // tops out at 3 however high the in-ceiling request.
        let p = decide_plan(
            &snapshot(20),
            &intent("Depth", 10, 5),
            &TargetCaps::lovense(),
        )
        .unwrap();
        assert_eq!(lovense_wire(&p).1["strength"], 3);
        assert!(p.clamped());
        // Stroke's own range runs to 100, so an in-ceiling request
        // passes at exactly the asked strength.
        let p = decide_plan(
            &snapshot(20),
            &intent("Stroke", 15, 5),
            &TargetCaps::lovense(),
        )
        .unwrap();
        assert_eq!(lovense_wire(&p).1["strength"], 15);
        assert!(!p.clamped());
    }
    // Adversarial (2).
    #[test]
    fn newest_actions_refuse_unreported_support_and_unbounded_duration() {
        for action in ["Depth", "Stroke"] {
            for time in [0, 3_600_001] {
                assert_eq!(
                    decide_plan(
                        &snapshot(20),
                        &intent(action, 1, time),
                        &TargetCaps::lovense()
                    )
                    .unwrap_err()
                    .code,
                    ErrorCode::RequestInvalid
                );
            }
            assert_eq!(
                decide_plan(
                    &snapshot(20),
                    &intent(action, -1, 5),
                    &TargetCaps::lovense()
                )
                .unwrap_err()
                .code,
                ErrorCode::RequestInvalid
            );
            assert_eq!(
                decide_plan(
                    &snapshot(20),
                    &intent(action, 1, 5),
                    &TargetCaps::new(vec![], false)
                )
                .unwrap_err()
                .code,
                ErrorCode::CapabilityUnsupported
            );
        }
    }
    #[test]
    fn reported_maximum_cannot_expand_the_documented_range() {
        let caps = TargetCaps::new(vec![("Depth".into(), 255)], false);
        // 10 is within the ceiling (20) but above Depth's documented
        // range: the wire carries the documented 3, never the reported
        // 255 and never the requested 10.
        let plan = decide_plan(&snapshot(20), &intent("Depth", 10, 5), &caps).unwrap();
        assert_eq!(lovense_wire(&plan).1["strength"], 3);
    }
}

// ------------------------------------------------------------ axes
//
// The TCode multi-axis half of the gate (KoiSync landing; spec in
// docs/SPEC-KOISYNC.md). Same shape as the planner above: the state
// half (a target exists, the master is armed) is the shared
// `gate_output`, then per-axis validation and clamping, and the wire
// frame is rendered here and nowhere else. Axis values are positions
// on a 0..=100 scale, so the per-axis "ceiling" is a travel window
// `[min, max]` plus a per-frame slew bound — not the 0..=20 intensity
// ceiling, which does not apply to positions.

/// The six TCode axes in KoiSync's order (`src/Shared/Motion.cs:66`).
pub const TCODE_AXES: [&str; 6] = ["L0", "L1", "L2", "R0", "R1", "R2"];
/// The TCode stop frame (`src/KoiSync.Plugin/Devices.cs:50`).
pub const TCODE_STOP: &[u8] = b"DSTOP\n";
/// TCode interval bounds, ms (`src/Shared/Motion.cs:334`).
pub const TCODE_INTERVAL_MS_MIN: i64 = 5;
pub const TCODE_INTERVAL_MS_MAX: i64 = 250;

/// One axis's limits: the travel window and the largest change one
/// frame may make, all on the 0..=100 position scale.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AxisLimit {
    pub min: u8,
    pub max: u8,
    pub max_step: u8,
}

/// A requested axis frame: `(axis index, position)` pairs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AxesIntent {
    pub values: Vec<(usize, i64)>,
    pub interval_ms: i64,
}

/// A gate-approved axis frame. Only `decide_axes` constructs one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AllowedAxes {
    /// `(axis index, effective position)`, in axis order.
    pub values: Vec<(usize, u8)>,
    pub interval_ms: u16,
    /// How many values were clamped (window or slew) to fit.
    pub clamps: u32,
}

/// Plan one axis frame. `supported` lists the axes the device has;
/// `last` holds the previous effective frame (the slew reference;
/// `None` after a stop, when the window midpoint is the reference).
pub fn decide_axes(
    snapshot: &GateSnapshot,
    intent: &AxesIntent,
    supported: &[usize],
    limits: &[AxisLimit; 6],
    last: &[Option<u8>; 6],
) -> Result<AllowedAxes> {
    gate_output(snapshot)?;
    if intent.values.is_empty() {
        return request_invalid("an axis frame needs at least one axis");
    }
    if !(TCODE_INTERVAL_MS_MIN..=TCODE_INTERVAL_MS_MAX).contains(&intent.interval_ms) {
        return request_invalid(format!(
            "axis interval {} ms is outside {TCODE_INTERVAL_MS_MIN}..={TCODE_INTERVAL_MS_MAX}",
            intent.interval_ms
        ));
    }
    let mut seen = [false; 6];
    let mut values = Vec::with_capacity(intent.values.len());
    let mut clamps = 0u32;
    for &(axis, requested) in &intent.values {
        if axis >= TCODE_AXES.len() {
            return request_invalid(format!("axis index {axis} does not exist"));
        }
        if seen[axis] {
            return request_invalid(format!(
                "axis {} appears twice in one frame",
                TCODE_AXES[axis]
            ));
        }
        seen[axis] = true;
        if !supported.contains(&axis) {
            return capability_unsupported(format!(
                "the target device does not offer axis {}",
                TCODE_AXES[axis]
            ));
        }
        if requested < 0 {
            return request_invalid("axis positions must not be negative");
        }
        let limit = limits[axis];
        debug_assert!(limit.min <= limit.max && limit.max <= 100);
        let windowed = requested.clamp(i64::from(limit.min), i64::from(limit.max));
        let reference = i64::from(last[axis].unwrap_or((limit.min + limit.max) / 2));
        let step = i64::from(limit.max_step);
        let effective = windowed.clamp(reference - step, reference + step);
        let effective = effective.clamp(i64::from(limit.min), i64::from(limit.max));
        if effective != requested {
            clamps += 1;
        }
        values.push((axis, u8::try_from(effective).expect("clamped into 0..=100")));
    }
    values.sort_by_key(|(axis, _)| *axis);
    Ok(AllowedAxes {
        values,
        interval_ms: u16::try_from(intent.interval_ms).expect("bounded above"),
        clamps,
    })
}

/// Render an approved frame as TCode: `AXIS + DDDD + I + interval`,
/// space-joined, newline-terminated — KoiSync's encoder law
/// (`src/Shared/Motion.cs:325-337`), with `DDDD = min(pos × 100, 9999)`
/// (the integer form of `round(clamp(v, 0, 0.9999) × 10000)`).
#[must_use]
pub fn tcode_wire(frame: &AllowedAxes) -> String {
    let mut parts = Vec::with_capacity(frame.values.len());
    for &(axis, position) in &frame.values {
        let digits = (u32::from(position) * 100).min(9_999);
        parts.push(format!(
            "{}{digits:04}I{}",
            TCODE_AXES[axis], frame.interval_ms
        ));
    }
    let mut text = parts.join(" ");
    text.push('\n');
    text
}

#[cfg(test)]
mod axes_tests {
    use super::*;

    const OPEN: AxisLimit = AxisLimit {
        min: 0,
        max: 100,
        max_step: 100,
    };

    fn armed() -> GateSnapshot {
        GateSnapshot {
            armed: true,
            target_configured: true,
            ceiling: 20,
        }
    }

    fn frame(values: &[(usize, i64)]) -> AxesIntent {
        AxesIntent {
            values: values.to_vec(),
            interval_ms: 20,
        }
    }

    const ALL: [usize; 6] = [0, 1, 2, 3, 4, 5];

    // --- validation ---------------------------------------------------

    #[test]
    fn frames_render_koisync_tcode() {
        let plan = decide_axes(
            &armed(),
            &frame(&[(3, 50), (0, 0), (1, 100)]),
            &ALL,
            &[OPEN; 6],
            &[None; 6],
        )
        .unwrap();
        assert_eq!(tcode_wire(&plan), "L00000I20 L19999I20 R05000I20\n");
        assert_eq!(plan.clamps, 0);
    }

    #[test]
    fn window_and_slew_clamp_and_count() {
        let mut limits = [OPEN; 6];
        limits[0] = AxisLimit {
            min: 10,
            max: 90,
            max_step: 4,
        };
        // From a last value of 50, a request for 99 moves at most 4.
        let plan = decide_axes(
            &armed(),
            &frame(&[(0, 99)]),
            &ALL,
            &limits,
            &[Some(50), None, None, None, None, None],
        )
        .unwrap();
        assert_eq!(plan.values, vec![(0, 54)]);
        assert_eq!(plan.clamps, 1);
        // With no reference, the window midpoint is the reference.
        let plan = decide_axes(&armed(), &frame(&[(0, 0)]), &ALL, &limits, &[None; 6]).unwrap();
        assert_eq!(plan.values, vec![(0, 46)]);
        // Inside the window and the step: untouched.
        let plan = decide_axes(
            &armed(),
            &frame(&[(0, 52)]),
            &ALL,
            &limits,
            &[Some(50), None, None, None, None, None],
        )
        .unwrap();
        assert_eq!((plan.values[0].1, plan.clamps), (52, 0));
    }

    // --- adversarial --------------------------------------------------

    #[test]
    fn axis_frames_pass_the_same_state_gate() {
        let disarmed = GateSnapshot {
            armed: false,
            ..armed()
        };
        let error =
            decide_axes(&disarmed, &frame(&[(0, 50)]), &ALL, &[OPEN; 6], &[None; 6]).unwrap_err();
        assert_eq!(error.code, ErrorCode::NotArmed);
        let untargeted = GateSnapshot {
            target_configured: false,
            ..armed()
        };
        let error = decide_axes(
            &untargeted,
            &frame(&[(0, 50)]),
            &ALL,
            &[OPEN; 6],
            &[None; 6],
        )
        .unwrap_err();
        assert_eq!(error.code, ErrorCode::TargetUnconfigured);
    }

    #[test]
    fn malformed_frames_are_refused() {
        let osr2 = [0, 4, 5];
        for (intent, supported, code) in [
            (frame(&[]), &ALL[..], ErrorCode::RequestInvalid),
            (frame(&[(6, 1)]), &ALL[..], ErrorCode::RequestInvalid),
            (
                frame(&[(0, 1), (0, 2)]),
                &ALL[..],
                ErrorCode::RequestInvalid,
            ),
            (frame(&[(0, -1)]), &ALL[..], ErrorCode::RequestInvalid),
            (
                frame(&[(1, 50)]),
                &osr2[..],
                ErrorCode::CapabilityUnsupported,
            ),
            (
                AxesIntent {
                    values: vec![(0, 1)],
                    interval_ms: 4,
                },
                &ALL[..],
                ErrorCode::RequestInvalid,
            ),
            (
                AxesIntent {
                    values: vec![(0, 1)],
                    interval_ms: 251,
                },
                &ALL[..],
                ErrorCode::RequestInvalid,
            ),
        ] {
            let error =
                decide_axes(&armed(), &intent, supported, &[OPEN; 6], &[None; 6]).unwrap_err();
            assert_eq!(error.code, code, "{intent:?}");
        }
    }

    #[test]
    fn over_range_positions_clamp_silently_never_reach_the_wire_raw() {
        let plan = decide_axes(
            &armed(),
            &frame(&[(0, 1_000_000)]),
            &ALL,
            &[OPEN; 6],
            &[Some(100), None, None, None, None, None],
        )
        .unwrap();
        assert_eq!(plan.values, vec![(0, 100)]);
        assert_eq!(tcode_wire(&plan), "L09999I20\n");
        assert_eq!(plan.clamps, 1);
    }
}

/// A score is bounded to one hour per part, with no duplicate device streams.
#[derive(Debug, Clone, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScoreSegment {
    pub action: String,
    pub level: i64,
    pub duration: i64,
}

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScorePart {
    pub device: String,
    pub segments: Vec<ScoreSegment>,
}

#[derive(Debug)]
pub struct PlannedPart {
    pub device: String,
    pub segments: Vec<AllowedOutput>,
}

/// Pure, atomic planning. Discovery results are inputs, never inferred here.
/// All refused parts are named; no partial plan escapes on any refusal.
pub fn decide_score(
    snapshot: &GateSnapshot,
    parts: &[ScorePart],
    targets: &[(String, String, TargetCaps)],
) -> Result<Vec<PlannedPart>> {
    if parts.is_empty() || parts.len() > 32 {
        return Err(AcheError::new(
            ErrorCode::RequestInvalid,
            "score needs 1–32 parts",
        ));
    }
    let mut refusals = Vec::new();
    let mut planned = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for part in parts {
        let mut segments = Vec::new();
        let mut reasons = Vec::new();
        if !seen.insert(&part.device) {
            reasons.push("duplicate device stream".to_string());
        }
        if part.segments.is_empty() || part.segments.len() > 128 {
            reasons.push("part needs 1–128 segments".to_string());
        }
        let total = part
            .segments
            .iter()
            .try_fold(0_i64, |total, s| total.checked_add(s.duration));
        if !matches!(total, Some(1..=TIME_SEC_MAX)) {
            reasons.push("part total duration must be 1–3600 seconds".to_string());
        }
        match targets.iter().find(|(id, _, _)| id == &part.device) {
            None => reasons.push("device unknown or discovery failed".to_string()),
            Some((_, selector, caps)) => {
                for (index, segment) in part.segments.iter().enumerate() {
                    let intent = OutputIntent::Function(FunctionIntent {
                        feature: segment.action.clone(),
                        strength: segment.level,
                        time_ms: segment.duration.saturating_mul(1_000),
                        toy: Some(selector.clone()),
                    });
                    match decide_plan(snapshot, &intent, caps) {
                        Ok(plan) => segments.push(plan),
                        Err(error) => reasons.push(format!("segment {index}: {error:?}")),
                    }
                }
            }
        }
        if reasons.is_empty() {
            planned.push(PlannedPart {
                device: part.device.clone(),
                segments,
            });
        } else {
            refusals.push(format!("{}: {}", part.device, reasons.join("; ")));
        }
    }
    if !refusals.is_empty() {
        return Err(AcheError::new(
            ErrorCode::RequestInvalid,
            format!("whole score refused: {}", refusals.join(" | ")),
        ));
    }
    Ok(planned)
}

#[cfg(test)]
mod subsecond_tests {
    use super::*;

    fn snapshot() -> GateSnapshot {
        GateSnapshot {
            armed: true,
            target_configured: true,
            ceiling: 20,
        }
    }

    #[test]
    fn subsecond_function_duration_passes_the_gate_intact() {
        let intent = OutputIntent::Function(FunctionIntent {
            feature: "Vibrate".into(),
            strength: 5,
            time_ms: 250,
            toy: None,
        });
        let Decision::Allow {
            body, effective, ..
        } = decide(&snapshot(), &intent)
        else {
            panic!("a 250 ms function must be allowed");
        };
        // The wire renders the exact decimal; the report carries the
        // gate's own unit, unrounded.
        assert_eq!(body["timeSec"], json!(0.25));
        assert_eq!(effective["time_ms"], 250);
    }

    #[test]
    fn subsecond_pattern_duration_passes_the_gate_intact() {
        let intent = OutputIntent::Pattern(PatternIntent {
            features: "v".into(),
            interval_ms: 500,
            strengths: vec![5],
            time_ms: 250,
            toy: None,
        });
        let Decision::Allow { body, .. } = decide(&snapshot(), &intent) else {
            panic!("a 250 ms pattern must be allowed");
        };
        assert_eq!(body["timeSec"], json!(0.25));
    }

    #[test]
    fn duration_bounds_are_the_same_bounds_in_milliseconds() {
        for (time_ms, renders) in [
            (1_i64, json!(0.001)),
            (10_000, json!(10)),
            (TIME_MS_MAX, json!(3600)),
        ] {
            let intent = OutputIntent::Function(FunctionIntent {
                feature: "Vibrate".into(),
                strength: 5,
                time_ms,
                toy: None,
            });
            let Decision::Allow { body, .. } = decide(&snapshot(), &intent) else {
                panic!("time_ms {time_ms} must be allowed");
            };
            // Whole seconds render as integers, byte-identical to
            // the whole-second gate; finer durations render exactly.
            assert_eq!(body["timeSec"], renders, "time_ms {time_ms}");
        }
        for time_ms in [0_i64, -250, TIME_MS_MAX + 1] {
            let intent = OutputIntent::Function(FunctionIntent {
                feature: "Vibrate".into(),
                strength: 5,
                time_ms,
                toy: None,
            });
            let error = decide_plan(&snapshot(), &intent, &TargetCaps::lovense()).unwrap_err();
            assert_eq!(error.code, ErrorCode::RequestInvalid, "time_ms {time_ms}");
        }
    }

    #[test]
    fn over_ceiling_with_a_subsecond_duration_still_refuses() {
        let intent = OutputIntent::Function(FunctionIntent {
            feature: "Vibrate".into(),
            strength: 21,
            time_ms: 250,
            toy: None,
        });
        let error = decide_plan(&snapshot(), &intent, &TargetCaps::lovense()).unwrap_err();
        assert_eq!(error.code, ErrorCode::OverCeiling);
    }
}
