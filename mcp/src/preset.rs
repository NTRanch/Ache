//! The Lovense preset importers: compile-time translation of the
//! Lovense pattern-preset forms into frozen ache data. This is the
//! retroactive Ache port of the device-pattern engine measured in
//! the clean-room programme's game #1 (CumPartment v2.0.4; record:
//! `originals-cleanroom-programme-20261204/cumpartment-2.0.4-android`),
//! landed under the Owner ruling of 2026-12-04 21:18 PT: toy use in
//! a programme item is adapted into Ache, reconciled with ache's
//! surface — never a parallel system.
//!
//! The measured source forms (metadata census of the original):
//!
//! - **V1** (`LovensePatternV1Data`): `functions[]`, `strengths[]`,
//!   `durationSec`, `intervalMs`; the manager default interval is
//!   [`V1_DEFAULT_INTERVAL_MS`] = 1000 ms. Strengths step at the
//!   interval for the duration.
//! - **V2** (`LovensePatternV2Data`): steps of `{TimeMs, Position}`;
//!   validation bound [`V2_MAX_TIMESTAMP_MS`] = 7,200,000 ms.
//! - **Custom presets** unify both forms behind a type tag, and a
//!   **preset library** carries the presets, the dialogue-key
//!   bindings (`{Key, Pattern}`), and the muted-toy store.
//!
//! Translation law, following the funscript adapter's precedent:
//! an import is never executed, streamed, or trusted at run time —
//! its only output is validated ache data. V1 strengths become
//! Square blocks stepped at the interval; V2 steps follow the
//! funscript law (Linear between steps, falling form when
//! descending, Square hold when equal, a Square hold at 0 before a
//! first step with `time_ms > 0`). A raw Lovense rule string is
//! never parsed: the importers consume the structured fields only,
//! the same law the gate applies to `lovense_pattern`.
//!
//! Strength scales: the source forms carry Lovense strengths
//! (0..= the function's own maximum — Vibrate 20, Pump 3, …);
//! ache patterns carry 0..=100 setpoints. Conversion is
//! `percent = round(strength * 100 / api_max)` per function, the
//! exact inverse of the load-advisory conversion in `server.rs`.
//!
//! Two duration bounds, each enforced at its own layer: the V2
//! source validation refuses a step past [`V2_MAX_TIMESTAMP_MS`]
//! (the measured game bound); the resulting pattern must then also
//! satisfy ache's own 30-minute pattern bound at `Pattern::load`.
//! A source-valid V2 longer than 30 minutes is therefore refused
//! inside ache, naming ache's bound — ache's bounded-duration law
//! governs here, and the divergence is recorded, not smoothed over.
//!
//! Bindings and mute: [`compile_program`] turns a library's
//! key→preset bindings into an `ache.automation/v1` spec (one
//! `external_event` trigger per key, one job playing the preset's
//! patterns) plus an `ache.session/v1` spec (one automation lane
//! per assignment, the keys registered as session inputs). The
//! mute store is applied at this compile: an assignment whose
//! device is muted produces no lane and no play action, and is
//! reported in `skipped_muted` — a muted device receives nothing,
//! because nothing in the compiled program can address it.

use std::collections::{BTreeMap, BTreeSet};

use serde::Deserialize;
use serde_json::{Value, json};

use crate::automation::AUTOMATION_FORMAT;
use crate::decide::feature_api_max;
use crate::error::{AcheError, ErrorCode, Result};
use crate::pattern::{
    Block, BlockKind, Function, LoopPolicy, PATTERN_FORMAT, Pattern, PatternSpec, Provenance,
    Section, invalid, valid_id,
};
use crate::session::SESSION_FORMAT;

/// The measured manager default for a V1 preset's step interval.
pub const V1_DEFAULT_INTERVAL_MS: u64 = 1000;
/// The Lovense wire law for pattern rules: at most 50 strengths.
pub const V1_STRENGTHS_MAX: usize = 50;
/// The Lovense wire law for pattern rules: the interval must be
/// strictly above 100 ms.
pub const V1_INTERVAL_MS_MIN: u64 = 101;
/// The measured V2 validation bound: no step past 7,200,000 ms.
pub const V2_MAX_TIMESTAMP_MS: u64 = 7_200_000;
/// Runs a binding job may fire inside one program (the automation
/// bound is `JOB_MAX_RUNS_MAX` = 10,000; a binding is a narrative
/// trigger, and this is its whole budget).
pub const BINDING_JOB_MAX_RUNS: u32 = 10_000;

// ---------------------------------------------------------------- V1

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawV1 {
    #[serde(default)]
    name: Option<String>,
    functions: Vec<String>,
    strengths: Vec<i64>,
    #[serde(default)]
    duration_sec: Option<f64>,
    #[serde(default)]
    interval_ms: Option<u64>,
}

/// The pattern function a Lovense command type drives, or a refusal
/// naming why it has none. `Fingering` and `Depth` are gate features
/// with no `ache.pattern/v1` function; `All` is a gate feature, and
/// a pattern is per-function by construction.
fn lovense_function(name: &str) -> Result<Function> {
    match name {
        "Vibrate" => Ok(Function::Vibrate),
        "Rotate" => Ok(Function::Rotate),
        "Oscillate" => Ok(Function::Oscillate),
        "Suction" => Ok(Function::Suction),
        "Pump" => Ok(Function::Inflate),
        "Thrusting" => Ok(Function::StrokeSpeed),
        "Stroke" => Ok(Function::StrokePosition),
        other => invalid(format!(
            "lovense function {other:?} has no ache.pattern/v1 function \
             (Fingering and Depth are gate features only; All is per-function by construction)"
        )),
    }
}

fn percent_of(strength: i64, api_max: u8) -> u8 {
    let max = i64::from(api_max);
    ((strength * 100 + max / 2) / max) as u8
}

/// Import one V1 preset document: one pattern per listed function,
/// each carrying the shared stepped timeline. Pattern ids are
/// `{id}-{function}` (lowercased function name).
pub fn import_v1(id: &str, document: &Value) -> Result<Vec<Pattern>> {
    valid_id("lovense pattern", id)?;
    let raw: RawV1 = serde_json::from_value(document.clone()).map_err(|e| {
        AcheError::new(
            ErrorCode::RequestInvalid,
            format!("invalid lovense pattern v1: {e}"),
        )
    })?;
    if raw.functions.is_empty() {
        return invalid("lovense pattern v1 needs at least one function");
    }
    if raw.strengths.is_empty() || raw.strengths.len() > V1_STRENGTHS_MAX {
        return invalid(format!(
            "lovense pattern v1 needs 1..={V1_STRENGTHS_MAX} strengths, got {}",
            raw.strengths.len()
        ));
    }
    let interval_ms = raw.interval_ms.unwrap_or(V1_DEFAULT_INTERVAL_MS);
    if !(V1_INTERVAL_MS_MIN..=3_600_000).contains(&interval_ms) {
        return invalid(format!(
            "lovense pattern v1 interval_ms {interval_ms} must be {V1_INTERVAL_MS_MIN}..=3600000 \
             (the wire law: strictly above 100 ms)"
        ));
    }
    let timeline_ms = interval_ms * raw.strengths.len() as u64;
    let total_ms = match raw.duration_sec {
        Some(sec) => {
            if !sec.is_finite() || sec <= 0.0 {
                return invalid("lovense pattern v1 duration_sec must be positive");
            }
            let ms = (sec * 1000.0).round() as u64;
            if ms < interval_ms {
                return invalid(
                    "lovense pattern v1 duration_sec is shorter than one step interval",
                );
            }
            ms
        }
        None => timeline_ms,
    };
    let mut patterns = Vec::new();
    for name in &raw.functions {
        let function = lovense_function(name)?;
        let feature = function.gate_feature().expect("mapped functions have one");
        let api_max = feature_api_max(feature).expect("gate features have a maximum");
        let mut blocks: Vec<Block> = Vec::new();
        for (i, strength) in raw.strengths.iter().enumerate() {
            if *strength < 0 || *strength > i64::from(api_max) {
                return invalid(format!(
                    "lovense pattern v1 strength {strength} is outside 0..={api_max} for {name}"
                ));
            }
            let start = interval_ms * i as u64;
            if start >= total_ms {
                break;
            }
            let duration_ms = interval_ms.min(total_ms - start);
            blocks.push(Block {
                kind: BlockKind::Square,
                top: percent_of(*strength, api_max),
                bottom: 0,
                duration_ms,
                speed: 1.0,
                loops: 1,
                falling: false,
            });
        }
        if let Some(last) = blocks.last_mut()
            && timeline_ms < total_ms
        {
            // The duration outlasts the steps: hold the last strength
            // to the bound (the wire plays the rule for `durationSec`).
            last.duration_ms += total_ms - timeline_ms;
        }
        let spec = PatternSpec {
            format: PATTERN_FORMAT.to_string(),
            id: format!("{id}-{}", function.as_str().to_lowercase()),
            function,
            sections: Some(vec![Section { blocks }]),
            scripted: None,
            loop_policy: LoopPolicy::Once,
            provenance: Some(Provenance {
                source: Some("lovense-pattern-v1".to_string()),
                title: raw.name.clone(),
                creator: None,
            }),
        };
        patterns.push(Pattern::load(spec)?);
    }
    Ok(patterns)
}

// ---------------------------------------------------------------- V2

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawStep {
    time_ms: i64,
    position: i64,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawV2 {
    #[serde(default)]
    name: Option<String>,
    steps: Vec<RawStep>,
}

/// Validate V2 steps against the measured source law, including the
/// [`V2_MAX_TIMESTAMP_MS`] bound. Kept separate from the pattern
/// load so the source bound is testable apart from ache's own
/// (tighter) pattern-duration bound.
pub fn validate_v2_steps(steps: &[V2Step]) -> Result<()> {
    if steps.len() < 2 {
        return invalid("lovense pattern v2 needs at least two steps");
    }
    let mut previous: Option<u64> = None;
    for (i, (time_ms, _)) in steps.iter().enumerate() {
        if let Some(prev) = previous
            && *time_ms <= prev
        {
            return invalid(format!(
                "lovense pattern v2 step {i}: time_ms {time_ms} is not after {prev}; \
                 timestamps must increase strictly"
            ));
        }
        previous = Some(*time_ms);
    }
    let last = steps.last().expect("at least two steps").0;
    if last > V2_MAX_TIMESTAMP_MS {
        return invalid(format!(
            "lovense pattern v2 last step at {last} ms exceeds the validation bound \
             MaxTimestampMs = {V2_MAX_TIMESTAMP_MS}"
        ));
    }
    Ok(())
}

/// One V2 step: (timestamp ms, position 0..=100).
type V2Step = (u64, u8);
/// V2 steps as parsed, in document order.
type V2Steps = Vec<V2Step>;

fn parse_v2_steps(document: &Value) -> Result<(Option<String>, V2Steps)> {
    let raw: RawV2 = serde_json::from_value(document.clone()).map_err(|e| {
        AcheError::new(
            ErrorCode::RequestInvalid,
            format!("invalid lovense pattern v2: {e}"),
        )
    })?;
    let mut steps = Vec::with_capacity(raw.steps.len());
    for (i, step) in raw.steps.iter().enumerate() {
        if step.time_ms < 0 {
            return invalid(format!(
                "lovense pattern v2 step {i}: time_ms {} is negative",
                step.time_ms
            ));
        }
        if !(0..=100).contains(&step.position) {
            return invalid(format!(
                "lovense pattern v2 step {i}: position {} is outside 0..=100",
                step.position
            ));
        }
        steps.push((step.time_ms as u64, step.position as u8));
    }
    validate_v2_steps(&steps)?;
    Ok((raw.name, steps))
}

/// Import one V2 preset document for one function, following the
/// funscript translation law.
pub fn import_v2(id: &str, function: Function, document: &Value) -> Result<Pattern> {
    valid_id("lovense pattern v2", id)?;
    let (name, steps) = parse_v2_steps(document)?;
    let mut blocks: Vec<Block> = Vec::new();
    let (first_time, _) = steps[0];
    if first_time > 0 {
        blocks.push(Block {
            kind: BlockKind::Square,
            top: 0,
            bottom: 0,
            duration_ms: first_time,
            speed: 1.0,
            loops: 1,
            falling: false,
        });
    }
    for pair in steps.windows(2) {
        let (t0, p0) = pair[0];
        let (t1, p1) = pair[1];
        let duration_ms = t1 - t0;
        if p0 == p1 {
            blocks.push(Block {
                kind: BlockKind::Square,
                top: p0,
                bottom: 0,
                duration_ms,
                speed: 1.0,
                loops: 1,
                falling: false,
            });
        } else {
            blocks.push(Block {
                kind: BlockKind::Linear,
                top: p0.max(p1),
                bottom: p0.min(p1),
                duration_ms,
                speed: 1.0,
                loops: 1,
                falling: p1 < p0,
            });
        }
    }
    let spec = PatternSpec {
        format: PATTERN_FORMAT.to_string(),
        id: id.to_string(),
        function,
        sections: Some(vec![Section { blocks }]),
        scripted: None,
        loop_policy: LoopPolicy::Once,
        provenance: Some(Provenance {
            source: Some("lovense-pattern-v2".to_string()),
            title: name,
            creator: None,
        }),
    };
    Pattern::load(spec)
}

// ------------------------------------------------------- library form

/// One dialogue-key binding: when `key` fires, play `pattern` (a
/// preset id from the same library).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyBinding {
    pub key: String,
    pub pattern: String,
}

/// A validated preset library: the imported patterns, the
/// dialogue-key bindings, and the muted-toy store (source toy ids,
/// as carried in the library document).
#[derive(Clone, Debug)]
pub struct PresetLibrary {
    pub patterns: Vec<Pattern>,
    /// Pattern ids grouped by the preset id they were imported
    /// from (a V1 preset with two functions yields two patterns).
    pub preset_patterns: BTreeMap<String, Vec<String>>,
    pub bindings: Vec<KeyBinding>,
    pub muted_toys: Vec<String>,
    /// The optional operator program request carried by the
    /// library document (see [`ProgramRequest`]).
    pub program: Option<ProgramRequest>,
}

/// An operator's request to compile a library's bindings into a
/// runnable program: the assignments (which device plays which
/// preset lane) and the muted ache device ids. Device assignment
/// is the operator's, as everywhere in ache.
#[derive(Clone, Debug)]
pub struct ProgramRequest {
    pub id: String,
    pub duration_ms: u64,
    pub assignments: Vec<Assignment>,
    pub muted_devices: BTreeSet<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawAssignment {
    preset: String,
    device: String,
    function: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawProgram {
    id: String,
    duration_ms: u64,
    assignments: Vec<RawAssignment>,
    #[serde(default)]
    muted_devices: Vec<String>,
}

/// The head of a custom preset, peeked before dispatch; the body
/// fields are validated by the importer for the named type.
#[derive(Debug, Deserialize)]
struct RawCustom {
    id: String,
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    function: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawBinding {
    key: String,
    pattern: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawLibrary {
    presets: Vec<Value>,
    #[serde(default)]
    bindings: Vec<RawBinding>,
    #[serde(default)]
    muted_toys: Vec<String>,
    #[serde(default)]
    program: Option<RawProgram>,
}

/// Import one custom preset (the unified form): `type` is
/// `"pattern"` (V1) or `"pattern_v2"` (V2, with a `function`).
pub fn import_custom(document: &Value) -> Result<(String, Vec<Pattern>)> {
    let head: RawCustom = serde_json::from_value(document.clone()).map_err(|e| {
        AcheError::new(
            ErrorCode::RequestInvalid,
            format!("invalid lovense custom preset: {e}"),
        )
    })?;
    // The body importers validate their own fields strictly; the
    // custom head (the id, type, and function fields) is not part
    // of either body, so it is stripped before dispatch.
    let mut body = document.clone();
    if let Some(object) = body.as_object_mut() {
        object.remove("id");
        object.remove("type");
        object.remove("function");
    }
    match head.kind.as_str() {
        "pattern" => Ok((head.id.clone(), import_v1(&head.id, &body)?)),
        "pattern_v2" => {
            let name = head.function.as_deref().ok_or_else(|| {
                AcheError::new(
                    ErrorCode::RequestInvalid,
                    "lovense custom preset of type pattern_v2 needs a function".to_string(),
                )
            })?;
            let function = lovense_function(name)?;
            Ok((head.id.clone(), vec![import_v2(&head.id, function, &body)?]))
        }
        other => invalid(format!(
            "lovense custom preset type {other:?} must be \"pattern\" or \"pattern_v2\""
        )),
    }
}

/// Import a whole preset library document.
pub fn import_library(document: &Value) -> Result<PresetLibrary> {
    let raw: RawLibrary = serde_json::from_value(document.clone()).map_err(|e| {
        AcheError::new(
            ErrorCode::RequestInvalid,
            format!("invalid lovense preset library: {e}"),
        )
    })?;
    if raw.presets.is_empty() {
        return invalid("lovense preset library needs at least one preset");
    }
    let mut patterns = Vec::new();
    let mut preset_patterns: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for preset in &raw.presets {
        let (preset_id, imported) = import_custom(preset)?;
        if preset_patterns.contains_key(&preset_id) {
            return invalid(format!(
                "lovense preset library declares preset {preset_id:?} twice"
            ));
        }
        preset_patterns.insert(
            preset_id,
            imported.iter().map(|p| p.id().to_string()).collect(),
        );
        patterns.extend(imported);
    }
    let mut bindings = Vec::new();
    let mut keys = BTreeSet::new();
    for binding in &raw.bindings {
        valid_id("binding key", &binding.key)?;
        if !keys.insert(binding.key.clone()) {
            return invalid(format!(
                "lovense preset library binds key {:?} twice",
                binding.key
            ));
        }
        if !preset_patterns.contains_key(&binding.pattern) {
            return invalid(format!(
                "binding {:?} names preset {:?}, which the library does not carry",
                binding.key, binding.pattern
            ));
        }
        bindings.push(KeyBinding {
            key: binding.key.clone(),
            pattern: binding.pattern.clone(),
        });
    }
    let program = match raw.program {
        Some(raw_program) => {
            valid_id("bound program", &raw_program.id)?;
            if raw_program.duration_ms == 0 {
                return invalid("lovense preset library program duration_ms must be at least 1");
            }
            let mut assignments = Vec::new();
            for raw_assignment in &raw_program.assignments {
                if !preset_patterns.contains_key(&raw_assignment.preset) {
                    return invalid(format!(
                        "program assignment names preset {:?}, which the library does not carry",
                        raw_assignment.preset
                    ));
                }
                assignments.push(Assignment {
                    preset: raw_assignment.preset.clone(),
                    device: raw_assignment.device.clone(),
                    function: Function::parse(&raw_assignment.function)?,
                });
            }
            Some(ProgramRequest {
                id: raw_program.id,
                duration_ms: raw_program.duration_ms,
                assignments,
                muted_devices: raw_program.muted_devices.into_iter().collect(),
            })
        }
        None => None,
    };
    Ok(PresetLibrary {
        patterns,
        preset_patterns,
        bindings,
        muted_toys: raw.muted_toys,
        program,
    })
}

// ------------------------------------------------- binding compilation

/// One operator assignment: play preset `preset`'s `function` lane
/// on `device`. Device assignment is the operator's, as everywhere
/// in ache — a spec never claims a device.
#[derive(Clone, Debug)]
pub struct Assignment {
    pub preset: String,
    pub device: String,
    pub function: Function,
}

/// A compiled binding program: an `ache.automation/v1` spec and an
/// `ache.session/v1` spec, plus the assignments the mute store
/// removed.
#[derive(Clone, Debug)]
pub struct BoundProgram {
    pub automation: Value,
    pub session: Value,
    /// Lane ids dropped because their device is muted, in
    /// assignment order. A muted device receives nothing: no lane
    /// exists for it in either spec.
    pub skipped_muted: Vec<String>,
}

/// The live lanes of one preset: (session lane id, pattern id).
type LanePatterns = Vec<(String, String)>;

fn lane_id(preset: &str, function: Function, device: &str) -> String {
    let device: String = device
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.') {
                c
            } else {
                '-'
            }
        })
        .collect();
    format!("{preset}-{}-{device}", function.as_str().to_lowercase())
}

/// Compile a library's bindings into an automation + session pair.
///
/// `muted_devices` holds ache unified device ids. The library's own
/// `muted_toys` are source-side ids; translating them to ache
/// device ids is the operator's act, and the translated set is what
/// is passed here.
pub fn compile_program(
    library: &PresetLibrary,
    id: &str,
    duration_ms: u64,
    assignments: &[Assignment],
    muted_devices: &BTreeSet<String>,
) -> Result<BoundProgram> {
    valid_id("bound program", id)?;
    let automation_id = format!("{id}-bindings");
    valid_id("automation", &automation_id)?;
    // Lanes per preset, mute applied.
    let mut lanes_of: BTreeMap<String, LanePatterns> = BTreeMap::new();
    let mut session_bindings: Vec<Value> = Vec::new();
    let mut skipped_muted: Vec<String> = Vec::new();
    for assignment in assignments {
        let pattern_ids = library
            .preset_patterns
            .get(&assignment.preset)
            .ok_or_else(|| {
                AcheError::new(
                    ErrorCode::RequestInvalid,
                    format!(
                        "assignment names preset {:?}, which the library does not carry",
                        assignment.preset
                    ),
                )
            })?;
        let pattern_id = pattern_ids
            .iter()
            .find(|p| {
                library
                    .patterns
                    .iter()
                    .find(|pattern| pattern.id() == p.as_str())
                    .is_some_and(|pattern| pattern.function() == assignment.function)
            })
            .ok_or_else(|| {
                AcheError::new(
                    ErrorCode::RequestInvalid,
                    format!(
                        "preset {:?} carries no {} pattern",
                        assignment.preset,
                        assignment.function.as_str()
                    ),
                )
            })?;
        let lane = lane_id(&assignment.preset, assignment.function, &assignment.device);
        if muted_devices.contains(&assignment.device) {
            skipped_muted.push(lane);
            continue;
        }
        session_bindings.push(json!({
            "id": lane,
            "device": assignment.device,
            "function": assignment.function.as_str(),
            "source": "automation",
        }));
        lanes_of
            .entry(assignment.preset.clone())
            .or_default()
            .push((lane, pattern_id.clone()));
    }
    // One trigger + one job per binding key, over its live lanes.
    let mut triggers: Vec<Value> = Vec::new();
    let mut jobs: Vec<Value> = Vec::new();
    let mut inputs: Vec<Value> = Vec::new();
    for binding in &library.bindings {
        let lanes = lanes_of.get(&binding.pattern).cloned().unwrap_or_default();
        if lanes.is_empty() {
            // Every lane for this key is muted (or unassigned): the
            // key registers nothing and can fire nothing.
            continue;
        }
        let trigger_id = format!("on-{}", binding.key);
        triggers.push(json!({
            "id": trigger_id,
            "on": {"external_event": binding.key},
        }));
        let actions: Vec<Value> = lanes
            .iter()
            .map(|(lane, pattern_id)| {
                json!({"play_pattern": {"pattern": pattern_id, "target": lane}})
            })
            .collect();
        jobs.push(json!({
            "id": format!("fire-{}", binding.key),
            "trigger": trigger_id,
            "actions": actions,
            "repeat": "once",
            "max_runs": BINDING_JOB_MAX_RUNS,
            "max_span_ms": duration_ms,
        }));
        inputs.push(json!({"id": binding.key}));
    }
    if session_bindings.is_empty() {
        return invalid(
            "bound program has no live lanes (every assignment is muted or unassigned)",
        );
    }
    let automation = json!({
        "format": AUTOMATION_FORMAT,
        "id": automation_id,
        "triggers": triggers,
        "jobs": jobs,
        "controls": [{"id": "stop", "kind": "stop_button"}],
    });
    let session = json!({
        "format": SESSION_FORMAT,
        "id": id,
        "duration_ms": duration_ms,
        "bindings": session_bindings,
        "automation": automation_id,
        "inputs": inputs,
    });
    Ok(BoundProgram {
        automation,
        session,
        skipped_muted,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::automation::Automation;
    use crate::decide::AxisLimit;
    use crate::session::tests::{devices, replay};
    use crate::session::{CompiledSession, Library};

    fn v1_doc(strengths: &[i64]) -> Value {
        json!({
            "name": "fixture",
            "functions": ["Vibrate"],
            "strengths": strengths,
        })
    }

    // --- V1: the measured stepping law --------------------------------
    //
    // Game #1 record §4/§6: V1 strengths step at intervalMs, manager
    // default 1000 ms; the slice demo fired steps at t+0/1000/2000/
    // 3000 ms and stopped at 4000 ms. Strengths are Lovense-scale
    // (Vibrate max 20); ache setpoints are percent.

    #[test]
    fn v1_steps_at_the_measured_default_interval() {
        let patterns = import_v1("demo", &v1_doc(&[4, 8, 12, 16])).unwrap();
        assert_eq!(patterns.len(), 1);
        let p = &patterns[0];
        assert_eq!(p.id(), "demo-vibrate");
        assert_eq!(p.total_ms(), 4000);
        let s = p.sample(250, 0);
        assert_eq!(s.len(), 16);
        assert!(s[0..4].iter().all(|v| *v == 20), "step 0: {s:?}");
        assert!(s[4..8].iter().all(|v| *v == 40), "step 1: {s:?}");
        assert!(s[8..12].iter().all(|v| *v == 60), "step 2: {s:?}");
        assert!(s[12..16].iter().all(|v| *v == 80), "step 3: {s:?}");
    }

    #[test]
    fn v1_explicit_interval_and_duration_truncation_and_hold() {
        // Explicit interval: 4 steps at 500 ms = 2000 ms total.
        let mut doc = v1_doc(&[4, 8, 12, 16]);
        doc["interval_ms"] = json!(500);
        let p = import_v1("fast", &doc).unwrap().remove(0);
        assert_eq!(p.total_ms(), 2000);
        // Duration truncates the timeline: only the first two steps.
        let mut doc = v1_doc(&[4, 8, 12, 16]);
        doc["duration_sec"] = json!(2.0);
        let p = import_v1("cut", &doc).unwrap().remove(0);
        assert_eq!(p.total_ms(), 2000);
        assert_eq!(p.sample(1000, 0), vec![20, 40]);
        // Duration outlasts the steps: the last strength holds.
        let mut doc = v1_doc(&[4, 8, 12, 16]);
        doc["duration_sec"] = json!(6.0);
        let p = import_v1("held", &doc).unwrap().remove(0);
        assert_eq!(p.total_ms(), 6000);
        let s = p.sample(1000, 0);
        assert_eq!(s, vec![20, 40, 60, 80, 80, 80]);
    }

    #[test]
    fn v1_strengths_convert_on_each_functions_own_scale() {
        // Pump tops out at 3: strengths 1/2/3 -> 33/67/100 percent.
        let doc = json!({
            "name": "pump", "functions": ["Pump"], "strengths": [1, 2, 3],
        });
        let p = import_v1("pump", &doc).unwrap().remove(0);
        assert_eq!(p.function(), Function::Inflate);
        assert_eq!(p.sample(1000, 0), vec![33, 67, 100]);
        // A multi-function preset yields one pattern per function.
        let doc = json!({
            "name": "duo", "functions": ["Vibrate", "Rotate"], "strengths": [10],
        });
        let patterns = import_v1("duo", &doc).unwrap();
        assert_eq!(patterns.len(), 2);
        assert!(patterns.iter().all(|p| p.total_ms() == 1000));
    }

    #[test]
    fn v1_refusals_name_the_measured_laws() {
        // Strength above the unified Lovense maximum.
        assert!(import_v1("x", &v1_doc(&[21])).is_err());
        // Strength above the function's own maximum (Pump: 3).
        let doc = json!({"functions": ["Pump"], "strengths": [4]});
        assert!(import_v1("x", &doc).is_err());
        // The 50-strength wire cap.
        assert!(import_v1("x", &v1_doc(&[1; 51])).is_err());
        // The interval wire law (strictly above 100 ms).
        let mut doc = v1_doc(&[4]);
        doc["interval_ms"] = json!(100);
        assert!(import_v1("x", &doc).is_err());
        // Functions with no pattern function are refused by name.
        let doc = json!({"functions": ["Fingering"], "strengths": [4]});
        let err = import_v1("x", &doc).unwrap_err();
        assert!(err.message.contains("Fingering"), "{}", err.message);
        // No functions at all.
        let doc = json!({"functions": [], "strengths": [4]});
        assert!(import_v1("x", &doc).is_err());
    }

    // --- V2: the measured timestamp bound ------------------------------

    #[test]
    fn v2_steps_follow_the_funscript_translation_law() {
        let doc = json!({"steps": [
            {"time_ms": 0, "position": 0},
            {"time_ms": 800, "position": 50},
            {"time_ms": 1600, "position": 100},
        ]});
        let p = import_v2("ramp", Function::Vibrate, &doc).unwrap();
        assert_eq!(p.total_ms(), 1600);
        assert_eq!(p.sample(400, 0), vec![0, 25, 50, 75]);
        // Falling segments use the falling Linear form.
        let doc = json!({"steps": [
            {"time_ms": 0, "position": 100},
            {"time_ms": 1000, "position": 0},
        ]});
        let p = import_v2("fall", Function::Vibrate, &doc).unwrap();
        assert_eq!(p.sample(250, 0), vec![100, 75, 50, 25]);
        // A first step after 0 is preceded by a hold at 0; equal
        // positions hold as a Square.
        let doc = json!({"steps": [
            {"time_ms": 500, "position": 40},
            {"time_ms": 1500, "position": 40},
        ]});
        let p = import_v2("late", Function::Vibrate, &doc).unwrap();
        assert_eq!(p.sample(250, 0), vec![0, 0, 40, 40, 40, 40]);
    }

    #[test]
    fn v2_source_bound_is_the_measured_7200000() {
        // Exactly at MaxTimestampMs: source-valid.
        assert!(validate_v2_steps(&[(0, 0), (V2_MAX_TIMESTAMP_MS, 50)]).is_ok());
        // One millisecond past it: refused, naming the bound.
        let err = validate_v2_steps(&[(0, 0), (V2_MAX_TIMESTAMP_MS + 1, 50)]).unwrap_err();
        assert!(err.message.contains("7200000"), "{}", err.message);
        // …but a source-valid two-hour pattern still meets ache's
        // own 30-minute pattern bound at load, and is refused there.
        let doc = json!({"steps": [
            {"time_ms": 0, "position": 0},
            {"time_ms": 7200000, "position": 50},
        ]});
        let err = import_v2("long", Function::Vibrate, &doc).unwrap_err();
        assert!(err.message.contains("1800000"), "{}", err.message);
        // Non-monotonic, duplicate, out-of-range, and single steps.
        let doc = json!({"steps": [
            {"time_ms": 500, "position": 0},
            {"time_ms": 500, "position": 50},
        ]});
        assert!(import_v2("x", Function::Vibrate, &doc).is_err());
        let doc = json!({"steps": [
            {"time_ms": 0, "position": 0},
            {"time_ms": 500, "position": 101},
        ]});
        assert!(import_v2("x", Function::Vibrate, &doc).is_err());
        let doc = json!({"steps": [{"time_ms": 0, "position": 0}]});
        assert!(import_v2("x", Function::Vibrate, &doc).is_err());
    }

    // --- library, bindings, mute ---------------------------------------

    fn library_doc() -> Value {
        json!({
            "presets": [
                {"id": "pulse", "type": "pattern", "name": "Pulse",
                 "functions": ["Vibrate"], "strengths": [10, 20, 10, 20]},
                {"id": "swell", "type": "pattern_v2", "function": "Vibrate",
                 "steps": [{"time_ms": 0, "position": 0},
                           {"time_ms": 2000, "position": 100}]},
            ],
            "bindings": [{"key": "scene-start", "pattern": "pulse"}],
            "muted_toys": ["toy-02"],
        })
    }

    #[test]
    fn library_import_carries_patterns_bindings_and_the_mute_store() {
        let lib = import_library(&library_doc()).unwrap();
        assert_eq!(lib.patterns.len(), 2);
        assert_eq!(lib.bindings.len(), 1);
        assert_eq!(lib.bindings[0].key, "scene-start");
        assert_eq!(lib.muted_toys, vec!["toy-02".to_string()]);
        // A binding to a preset the library does not carry refuses.
        let mut doc = library_doc();
        doc["bindings"] = json!([{"key": "k", "pattern": "ghost"}]);
        assert!(import_library(&doc).is_err());
        // A key bound twice refuses.
        let mut doc = library_doc();
        doc["bindings"] = json!([
            {"key": "scene-start", "pattern": "pulse"},
            {"key": "scene-start", "pattern": "swell"},
        ]);
        assert!(import_library(&doc).is_err());
    }

    #[test]
    fn library_program_request_parses_and_validates() {
        let mut doc = library_doc();
        doc["program"] = json!({
            "id": "bound",
            "duration_ms": 10000,
            "assignments": [
                {"preset": "pulse", "device": "buttplug:0", "function": "Vibrate"},
                {"preset": "pulse", "device": "buttplug:1", "function": "Vibrate"},
            ],
            "muted_devices": ["buttplug:1"],
        });
        let lib = import_library(&doc).unwrap();
        let request = lib.program.as_ref().expect("program request carried");
        assert_eq!(request.assignments.len(), 2);
        assert!(request.muted_devices.contains("buttplug:1"));
        // The parsed request compiles to the same program as the
        // direct call in the mute test below.
        let program = compile_program(
            &lib,
            &request.id,
            request.duration_ms,
            &request.assignments,
            &request.muted_devices,
        )
        .unwrap();
        assert_eq!(program.skipped_muted, vec!["pulse-vibrate-buttplug-1"]);
        // An assignment naming an uncarried preset refuses the load.
        let mut doc = library_doc();
        doc["program"] = json!({
            "id": "bound",
            "duration_ms": 10000,
            "assignments": [
                {"preset": "ghost", "device": "buttplug:0", "function": "Vibrate"},
            ],
        });
        assert!(import_library(&doc).is_err());
    }

    fn bound_program(muted: &BTreeSet<String>) -> (PresetLibrary, BoundProgram) {
        let lib = import_library(&library_doc()).unwrap();
        let assignments = [
            Assignment {
                preset: "pulse".to_string(),
                device: "buttplug:0".to_string(),
                function: Function::Vibrate,
            },
            Assignment {
                preset: "pulse".to_string(),
                device: "buttplug:1".to_string(),
                function: Function::Vibrate,
            },
        ];
        let program = compile_program(&lib, "bound", 10_000, &assignments, muted).unwrap();
        (lib, program)
    }

    fn replay_program(lib: &PresetLibrary, program: &BoundProgram) -> Vec<String> {
        let mut library = Library::default();
        for p in &lib.patterns {
            library.patterns.insert(p.id().to_string(), p.clone());
        }
        let automation = Automation::from_json(&program.automation).unwrap();
        library
            .automations
            .insert(automation.id().to_string(), automation);
        let compiled = CompiledSession::compile(&program.session, &library, &devices()).unwrap();
        let event = compiled.event("external", "scene-start", None).unwrap();
        let limits = [AxisLimit {
            min: 0,
            max: 100,
            max_step: 100,
        }; 6];
        replay(&compiled, 20, &[(0, event)], limits).lines
    }

    #[test]
    fn a_muted_device_receives_nothing_and_the_unmuted_one_plays() {
        // The measured mute semantics (game #1 record §4/§6): the
        // muted toy receives nothing; the other toy plays the
        // pattern, steps at the 1000 ms default interval.
        let muted: BTreeSet<String> = ["buttplug:1".to_string()].into_iter().collect();
        let (lib, program) = bound_program(&muted);
        assert_eq!(program.skipped_muted, vec!["pulse-vibrate-buttplug-1"]);
        let lines = replay_program(&lib, &program);
        assert!(!lines.is_empty(), "the unmuted device plays");
        assert!(
            lines.iter().all(|l| !l.contains("buttplug:1")),
            "muted device received: {lines:?}"
        );
        assert!(
            lines
                .iter()
                .any(|l| l.contains("buttplug:0") && l.contains("Vibrate:20")),
            "peak step at full strength: {lines:?}"
        );
        assert!(
            lines
                .iter()
                .any(|l| l.contains("buttplug:0") && l.contains("Vibrate:10")),
            "half step at half strength: {lines:?}"
        );
        // Control: without the mute, both devices receive — the
        // silence above is the mute's doing, not the fixture's.
        let (lib, program) = bound_program(&BTreeSet::new());
        assert!(program.skipped_muted.is_empty());
        let lines = replay_program(&lib, &program);
        assert!(lines.iter().any(|l| l.contains("buttplug:1")));
        assert!(lines.iter().any(|l| l.contains("buttplug:0")));
    }
}
