//! Generic-BLE device profiles: the `ble-device-profile/1`
//! loader and channel encodings, landed from the generic-BLE
//! provider programme (tranche T4, 2026-12-03).
//!
//! A profile is the enrolment artefact for one physical unit
//! class: channels, encodings, stop encodings, ranges, identity
//! anchor, pulse caps, hold behaviour, and the per-channel
//! stop-verification state. Profiles are frozen by hash: the
//! loader recomputes the SHA-256 over the canonical form (the
//! document minus its `freeze_sha256` field, keys sorted,
//! compact separators) and refuses a mismatch by name. A
//! profile is never edited in place; a changed device
//! re-enrols into a new frozen profile.
//!
//! A channel is *offered* only if its stop was verified at
//! enrolment. A channel whose stop could not be verified is
//! carried unmapped and refused by name — per-channel,
//! independently: one bad channel never condemns a verified
//! sibling. A profile with no verified channel at all is not
//! enrolable, and [`BleProfile::require_enrolable`] refuses it
//! with `enrolment_refused_no_verified_stop`.
//!
//! The law here mirrors the programme's reference loader rule
//! for rule (capability vocabulary, unified-max ranges, the
//! enrolable families A/C/E, and Family E's device_max of
//! exactly 2 — the Bluetooth alert-level range, reconciled in
//! T4). Two deliberate strengthenings, both fail-closed: a
//! missing or wrongly-typed field refuses as `profile_invalid`
//! where the reference loader would raise an untyped error,
//! and a Family A channel without a verb refuses at load
//! instead of failing at encode time.
//!
//! Canonical-form note: the reference freeze is computed over
//! ASCII documents (the enrolment wizard writes ASCII only).
//! A document carrying non-ASCII text would hash differently
//! under the two canonicalisers and so refuses as a freeze
//! mismatch — closed, never silently accepted.
//!
//! Scope of the T4 landing: the loader, the freeze check, and
//! the pure channel encodings, with known-answer tests over
//! profiles frozen by the reference enrolment wizard. The T4
//! record named a remainder — the `[[ble.device]]` config
//! section, provider-set wiring in the server, enrolment
//! tooling on the operator surface, and a live BLE backend;
//! the first three landed in the Rust landing tranche below,
//! and a live backend remains not landed.
//!
//! Since T5 this module is the crate's one public surface:
//! the `ache-boudoir-bind` consumer verifies an enrolled
//! boudoir device-profile by completing the frozen document
//! with the operator's concrete anchor and running it
//! through this loader — verify-then-bind, on this core.
//!
//! The Rust landing tranche (2026-12-03, A1 follow-ons) lands
//! the named remainder below the loader in this same module:
//! the runtime provider (bindings, session identity, via-aware
//! stop, supervised stop recheck) over the transport seam in
//! `ble_transport`, plus — in `ble_enrol` — the enrolment wizard
//! itself. The `[[ble.device]]` config section lives in
//! `config`, the provider-set wiring in `server`. A live BLE
//! backend remains not landed: the seam's real-backend posture
//! is `ble_transport::UnavailableTransport` (adapter check,
//! honest refusal), and over-the-air operation is HELD-UNTESTED
//! (tranche T6).
//!
//! Two A1 document additions ride in the frozen profile, covered
//! by the freeze hash, and are modelled by the loader here:
//! `stop.via` (a combined stop: the channel's stop is a write of
//! declared bytes to a *different* characteristic) and `derived`
//! (a channel derived by oscillation synthesis over a verified
//! base channel). The runtime resolves the first — a
//! combined-stop profile's stop writes the declared stop
//! characteristic, never the channel's own inert encoding — and
//! refuses the second by name
//! (`derived_channel_runtime_unmodelled`): runtime oscillation
//! synthesis is not modelled, and a derived channel is never
//! silently degraded to a plain channel over its base
//! characteristic.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex};

use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::ble_enrol::uuid_alias;
use crate::ble_pyjson::hex_decode;
use crate::ble_transport::{BleConnection, BleTransport, ProviderUnavailable, ScanAd, new_inbox};
use crate::decide::AllowedOutput;
use crate::error::{AcheError, ErrorCode};
use crate::provider::{Capability, Device, DeviceProvider, ProviderId, ProviderProbe};

pub const PROFILE_FORMAT: &str = "ble-device-profile/1";

/// Gate-vocabulary feature maxima on the unified scale.
/// Mirrors the reference loader's table exactly.
fn feature_api_max(capability: &str) -> Option<u32> {
    Some(match capability {
        "Vibrate" => 20,
        "Rotate" => 20,
        "Pump" => 3,
        "Thrusting" => 20,
        "Fingering" => 20,
        "Suction" => 20,
        "Depth" => 3,
        "Stroke" => 100,
        "Oscillate" => 20,
        "All" => 20,
        _ => return None,
    })
}

/// A named profile refusal. `code` is the stable refusal name
/// the programme's records cite (`profile_invalid`,
/// `profile_freeze_mismatch`,
/// `enrolment_refused_no_verified_stop`, ...).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BleProfileError {
    pub code: &'static str,
    pub message: String,
}

impl BleProfileError {
    fn new(code: &'static str, message: String) -> Self {
        BleProfileError { code, message }
    }

    fn invalid(message: String) -> Self {
        BleProfileError::new("profile_invalid", message)
    }
}

impl std::fmt::Display for BleProfileError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for BleProfileError {}

/// The encoding family of a channel: A (ASCII verb), C
/// (single-write byte), E (Bluetooth alert level).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BleFamily {
    A,
    C,
    E,
}

/// A combined stop (`stop.via`): the channel's stop is a write
/// of `bytes` to `char_uuid` — a different characteristic than
/// the channel's own — the unit's documented combined stop
/// command, exercised per channel at enrolment (A1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BleStopVia {
    pub kind: String,
    pub char_uuid: String,
    pub bytes: Vec<u8>,
}

/// A derived channel's derivation, frozen into the profile
/// bytes: oscillation synthesis over the named base channel,
/// with the centre/span on the base channel's unified scale and
/// the synthesis rate bounds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BleDerived {
    pub from_channel: String,
    pub centre: u32,
    pub span: u32,
    pub rate_bounds_ms: Vec<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BleChannel {
    pub name: String,
    pub capability: String,
    pub service_uuid: String,
    pub char_uuid: String,
    pub notify_uuid: Option<String>,
    pub family: BleFamily,
    pub verb: Option<String>,
    pub device_max: u32,
    pub unified_max: u32,
    pub stop_verified: bool,
    pub stop_evidence: String,
    /// The combined-stop resolution, when the stop lives on
    /// another characteristic.
    pub stop_via: Option<BleStopVia>,
    /// The derivation, when this channel is a derived channel.
    pub derived: Option<BleDerived>,
    pub hold_behaviour: String,
    pub max_pulse_ms: u64,
}

impl BleChannel {
    /// A channel is offered iff its stop was verified at
    /// enrolment. No verified stop = not offered, no
    /// exceptions.
    pub fn offered(&self) -> bool {
        self.stop_verified
    }

    /// Map a unified strength onto the encoding's own range.
    /// Pure integer math (floor) — deterministic by
    /// construction. A config binding may narrow what is
    /// *allowed*, never this mapping.
    pub fn device_value(&self, unified_strength: u32) -> Result<u32, BleProfileError> {
        if unified_strength > self.unified_max {
            return Err(BleProfileError::new(
                "strength_out_of_range",
                format!(
                    "strength {unified_strength} outside channel scale 0..={}",
                    self.unified_max
                ),
            ));
        }
        Ok(unified_strength * self.device_max / self.unified_max)
    }

    /// The wire bytes for a unified strength, constructed from
    /// the frozen profile data alone.
    pub fn encode_level(&self, unified_strength: u32) -> Result<Vec<u8>, BleProfileError> {
        let dv = self.device_value(unified_strength)?;
        match self.family {
            BleFamily::A => {
                let verb = self.verb.as_deref().unwrap_or_default();
                Ok(format!("{verb}:{dv};").into_bytes())
            }
            BleFamily::C => {
                if dv > 255 {
                    return Err(BleProfileError::new(
                        "strength_out_of_range",
                        "family C value exceeds one byte".to_string(),
                    ));
                }
                Ok(vec![dv as u8])
            }
            BleFamily::E => {
                // The alert level itself, on the spec's 0..=2
                // range (device_max is pinned to 2 at load).
                if dv > 2 {
                    return Err(BleProfileError::new(
                        "strength_out_of_range",
                        "family E value exceeds the alert range".to_string(),
                    ));
                }
                Ok(vec![dv as u8])
            }
        }
    }

    /// The wire bytes that stop this channel *by its own
    /// encoding*, written to its own characteristic. For a
    /// combined-stop channel this encoding is inert by
    /// construction; the stop that halts the channel is
    /// [`BleChannel::stop_write`].
    pub fn encode_stop(&self) -> Vec<u8> {
        match self.family {
            BleFamily::A => {
                let verb = self.verb.as_deref().unwrap_or_default();
                format!("{verb}:0;").into_bytes()
            }
            // Alert level 0 is "no alert"; byte 0 is the
            // single-write stop.
            BleFamily::C | BleFamily::E => vec![0],
        }
    }

    /// The stop write that actually halts this channel, resolved
    /// through `stop.via` when the profile declares one: the
    /// characteristic to write, and the bytes to write to it.
    /// The runtime stop path uses this resolution, so a
    /// combined-stop profile's stop never touches the channel's
    /// own characteristic.
    pub fn stop_write(&self) -> (String, Vec<u8>) {
        match &self.stop_via {
            Some(via) => (via.char_uuid.clone(), via.bytes.clone()),
            None => (self.char_uuid.clone(), self.encode_stop()),
        }
    }
}

/// A2 telemetry as recorded in a frozen profile at enrolment
/// (feature-adaptation DESIGN.md §2): observed metadata only —
/// never a capability, never gate vocabulary. Profiles frozen
/// before A2 carry no `telemetry` member and load with `None`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BleProfileTelemetry {
    /// The Battery Level characteristic the enrolment read, when
    /// the unit carries a Battery Service.
    pub battery_char: Option<String>,
    /// The firmware revision string observed at enrolment — the
    /// value runtime reads are drift-compared against.
    pub firmware: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BleProfile {
    pub profile_id: String,
    pub device_name: String,
    pub anchor_kind: String,
    pub anchor: String,
    pub channels: Vec<BleChannel>,
    pub freeze_sha256: String,
    /// A2 observed telemetry metadata, when the enrolment
    /// recorded any.
    pub telemetry: Option<BleProfileTelemetry>,
}

impl BleProfile {
    /// Parse and verify one frozen profile document. Refusal
    /// order mirrors the reference loader: format, then
    /// freeze, then channel law.
    pub fn load(json: &str) -> Result<BleProfile, BleProfileError> {
        let doc: Value = serde_json::from_str(json)
            .map_err(|e| BleProfileError::invalid(format!("unparseable document: {e}")))?;
        let obj = doc
            .as_object()
            .ok_or_else(|| BleProfileError::invalid("document is not an object".to_string()))?;
        if obj.get("format").and_then(Value::as_str) != Some(PROFILE_FORMAT) {
            return Err(BleProfileError::invalid(format!(
                "format is not {PROFILE_FORMAT}"
            )));
        }
        let expected = obj
            .get("freeze_sha256")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                BleProfileError::invalid("document carries no freeze_sha256".to_string())
            })?;
        let actual = freeze_hash(&doc);
        if expected != actual {
            return Err(BleProfileError::new(
                "profile_freeze_mismatch",
                format!(
                    "frozen bytes hash {actual} != recorded {expected}; \
                     a profile is never edited in place"
                ),
            ));
        }
        let profile_id = req_str(obj, "profile_id")?;
        let channel_docs = obj
            .get("channels")
            .and_then(Value::as_array)
            .ok_or_else(|| BleProfileError::invalid("channels is not a list".to_string()))?;
        if channel_docs.is_empty() {
            return Err(BleProfileError::invalid(
                "profile carries no channels".to_string(),
            ));
        }
        let mut channels = Vec::with_capacity(channel_docs.len());
        for ch_doc in channel_docs {
            channels.push(channel_from_doc(ch_doc, &profile_id)?);
        }
        let identity = obj
            .get("identity")
            .and_then(Value::as_object)
            .ok_or_else(|| BleProfileError::invalid("identity is not an object".to_string()))?;
        let telemetry = obj.get("telemetry").map(|t| BleProfileTelemetry {
            battery_char: t["battery"]["char_uuid"].as_str().map(str::to_string),
            firmware: t["device_information"]["firmware"]
                .as_str()
                .map(str::to_string),
        });
        Ok(BleProfile {
            profile_id,
            device_name: req_str(obj, "device_name")?,
            anchor_kind: req_str(identity, "anchor_kind")?,
            anchor: req_str(identity, "anchor")?,
            channels,
            freeze_sha256: actual,
            telemetry,
        })
    }

    pub fn channel(&self, name: &str) -> Option<&BleChannel> {
        self.channels.iter().find(|ch| ch.name == name)
    }

    pub fn channel_for_capability(&self, capability: &str) -> Option<&BleChannel> {
        self.channels.iter().find(|ch| ch.capability == capability)
    }

    pub fn offered_channels(&self) -> Vec<&BleChannel> {
        self.channels.iter().filter(|ch| ch.offered()).collect()
    }

    /// A profile with no stop-verified channel can never be
    /// armed.
    pub fn enrolable(&self) -> bool {
        !self.offered_channels().is_empty()
    }

    /// The enrolment refusal, by name, for a profile that
    /// carries no verified stop on any channel.
    pub fn require_enrolable(&self) -> Result<(), BleProfileError> {
        if self.enrolable() {
            Ok(())
        } else {
            Err(BleProfileError::new(
                "enrolment_refused_no_verified_stop",
                format!(
                    "profile {} carries no channel with a verified stop; \
                     it can never be armed",
                    self.profile_id
                ),
            ))
        }
    }

    /// Load every frozen profile in a directory (`*.json`, in
    /// filename order), keyed by profile id. A duplicate id
    /// refuses the load.
    pub fn load_directory(dir: &Path) -> Result<BTreeMap<String, BleProfile>, BleProfileError> {
        let mut paths: Vec<std::path::PathBuf> = Vec::new();
        let entries = std::fs::read_dir(dir).map_err(|e| {
            BleProfileError::invalid(format!(
                "{}: cannot list profiles directory: {e}",
                dir.display()
            ))
        })?;
        for entry in entries {
            let path = entry
                .map_err(|e| BleProfileError::invalid(format!("profiles directory entry: {e}")))?
                .path();
            if path.extension().and_then(|x| x.to_str()) == Some("json") {
                paths.push(path);
            }
        }
        paths.sort();
        let mut out = BTreeMap::new();
        for path in paths {
            let text = std::fs::read_to_string(&path).map_err(|e| {
                BleProfileError::invalid(format!("{}: cannot read profile: {e}", path.display()))
            })?;
            let profile = BleProfile::load(&text)?;
            if out.contains_key(&profile.profile_id) {
                return Err(BleProfileError::invalid(format!(
                    "duplicate profile_id {}",
                    profile.profile_id
                )));
            }
            out.insert(profile.profile_id.clone(), profile);
        }
        Ok(out)
    }
}

fn channel_from_doc(doc: &Value, profile_id: &str) -> Result<BleChannel, BleProfileError> {
    let obj = doc.as_object().ok_or_else(|| {
        BleProfileError::invalid(format!("profile {profile_id}: channel is not an object"))
    })?;
    let capability = req_str(obj, "capability")?;
    let api_max = feature_api_max(&capability).ok_or_else(|| {
        BleProfileError::invalid(format!(
            "profile {profile_id}: capability {capability:?} is outside the gate vocabulary"
        ))
    })?;
    let unified_max = req_u32(obj, "unified_max", profile_id)?;
    if unified_max == 0 || unified_max > api_max {
        return Err(BleProfileError::invalid(format!(
            "profile {profile_id}: unified_max {unified_max} outside 1..={api_max} for {capability}"
        )));
    }
    let family = match req_str(obj, "family")?.as_str() {
        "A" => BleFamily::A,
        "C" => BleFamily::C,
        "E" => BleFamily::E,
        other => {
            return Err(BleProfileError::invalid(format!(
                "profile {profile_id}: family {other:?} is not an enrolable family \
                 (A/C/E only; framed-binary discovery is excluded)"
            )));
        }
    };
    let device_max = req_u32(obj, "device_max", profile_id)?;
    if family == BleFamily::E && device_max != 2 {
        // Family E is the spec alert range 0..=2 by
        // definition; a wider device_max is not an
        // alert-level channel (reconciled in T4).
        return Err(BleProfileError::invalid(format!(
            "profile {profile_id}: family E device_max must be 2 \
             (the alert-level range), got {device_max}"
        )));
    }
    let verb = opt_str(obj, "verb")?;
    if family == BleFamily::A && verb.as_deref().unwrap_or("").is_empty() {
        return Err(BleProfileError::invalid(format!(
            "profile {profile_id}: family A channel carries no verb"
        )));
    }
    let stop = obj.get("stop").and_then(Value::as_object).ok_or_else(|| {
        BleProfileError::invalid(format!("profile {profile_id}: stop is not an object"))
    })?;
    let stop_verified = stop
        .get("verified")
        .and_then(Value::as_bool)
        .ok_or_else(|| {
            BleProfileError::invalid(format!(
                "profile {profile_id}: stop.verified is not a boolean"
            ))
        })?;
    let stop_via = match stop.get("via") {
        None | Some(Value::Null) => None,
        Some(via) => {
            let via = via.as_object().ok_or_else(|| {
                BleProfileError::invalid(format!("profile {profile_id}: stop.via is not an object"))
            })?;
            let bytes_hex = req_str(via, "bytes_hex")?;
            let bytes = hex_decode(&bytes_hex).ok_or_else(|| {
                BleProfileError::invalid(format!(
                    "profile {profile_id}: stop.via bytes_hex is not hex"
                ))
            })?;
            Some(BleStopVia {
                kind: req_str(via, "kind")?,
                char_uuid: req_str(via, "char_uuid")?,
                bytes,
            })
        }
    };
    let derived = match obj.get("derived") {
        None | Some(Value::Null) => None,
        Some(d) => {
            let d = d.as_object().ok_or_else(|| {
                BleProfileError::invalid(format!("profile {profile_id}: derived is not an object"))
            })?;
            let rate_bounds_ms = d
                .get("rate_bounds_ms")
                .and_then(Value::as_array)
                .ok_or_else(|| {
                    BleProfileError::invalid(format!(
                        "profile {profile_id}: derived.rate_bounds_ms is not a list"
                    ))
                })?
                .iter()
                .map(|v| {
                    v.as_u64().ok_or_else(|| {
                        BleProfileError::invalid(format!(
                            "profile {profile_id}: derived.rate_bounds_ms carries a non-integer"
                        ))
                    })
                })
                .collect::<Result<Vec<u64>, _>>()?;
            Some(BleDerived {
                from_channel: req_str(d, "from_channel")?,
                centre: req_u32(d, "centre", profile_id)?,
                span: req_u32(d, "span", profile_id)?,
                rate_bounds_ms,
            })
        }
    };
    Ok(BleChannel {
        name: req_str(obj, "name")?,
        capability,
        service_uuid: req_str(obj, "service_uuid")?,
        char_uuid: req_str(obj, "char_uuid")?,
        notify_uuid: opt_str(obj, "notify_uuid")?,
        family,
        verb,
        device_max,
        unified_max,
        stop_verified,
        stop_evidence: req_str(stop, "evidence")?,
        stop_via,
        derived,
        hold_behaviour: req_str(obj, "hold_behaviour")?,
        max_pulse_ms: req_u64(obj, "max_pulse_ms", profile_id)?,
    })
}

fn req_str(obj: &Map<String, Value>, key: &str) -> Result<String, BleProfileError> {
    obj.get(key)
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| BleProfileError::invalid(format!("field {key} is missing or not a string")))
}

fn opt_str(obj: &Map<String, Value>, key: &str) -> Result<Option<String>, BleProfileError> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(BleProfileError::invalid(format!(
            "field {key} is not a string"
        ))),
    }
}

fn req_u64(obj: &Map<String, Value>, key: &str, profile_id: &str) -> Result<u64, BleProfileError> {
    let v = obj.get(key).ok_or_else(|| {
        BleProfileError::invalid(format!("profile {profile_id}: field {key} is missing"))
    })?;
    if let Some(n) = v.as_u64() {
        return Ok(n);
    }
    if let Some(f) = v.as_f64()
        && f >= 0.0
        && f.fract() == 0.0
        && f <= u64::MAX as f64
    {
        return Ok(f as u64);
    }
    Err(BleProfileError::invalid(format!(
        "profile {profile_id}: field {key} is not a non-negative integer"
    )))
}

fn req_u32(obj: &Map<String, Value>, key: &str, profile_id: &str) -> Result<u32, BleProfileError> {
    let n = req_u64(obj, key, profile_id)?;
    u32::try_from(n).map_err(|_| {
        BleProfileError::invalid(format!("profile {profile_id}: field {key} exceeds u32"))
    })
}

/// The canonical form the freeze is computed over: the
/// document serialised with object keys sorted at every
/// depth and compact separators. Rebuilding objects in
/// sorted-key order makes the result independent of the map
/// backend serde_json was compiled with.
fn canonical_bytes(doc: &Value) -> Vec<u8> {
    serde_json::to_string(&sorted_value(doc))
        .expect("a serde_json Value always serialises")
        .into_bytes()
}

fn sorted_value(v: &Value) -> Value {
    match v {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let mut out = Map::with_capacity(map.len());
            for k in keys {
                out.insert(k.clone(), sorted_value(&map[k]));
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(sorted_value).collect()),
        other => other.clone(),
    }
}

/// SHA-256 of the canonical form of the document minus its
/// `freeze_sha256` field — the freeze the loader verifies.
pub fn freeze_hash(doc: &Value) -> String {
    let mut body = doc.clone();
    if let Value::Object(map) = &mut body {
        map.remove("freeze_sha256");
    }
    let digest = Sha256::digest(canonical_bytes(&body));
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    // Known-answer fixtures: documents frozen by the
    // programme's reference enrolment wizard (T3/T4) and by
    // the T2 fixture set, byte-identical. If the Rust loader
    // or its canonical form diverges from the reference, the
    // freeze check refuses these and the tests fail.
    const UART: &str = include_str!("../ble-fixtures/uart.json");
    const SINGLE_WRITE: &str = include_str!("../ble-fixtures/single-write.json");
    const MULTI: &str = include_str!("../ble-fixtures/multi.json");
    const MULTI_UNVERIFIED_ROTATE: &str =
        include_str!("../ble-fixtures/multi-unverified-rotate.json");
    const ALERT: &str = include_str!("../ble-fixtures/alert.json");
    const DROP: &str = include_str!("../ble-fixtures/drop.json");
    const TWIN_SESSION: &str = include_str!("../ble-fixtures/twin-session.json");
    const NO_STOP: &str = include_str!("../ble-fixtures/no-stop.json");

    /// Recompute an honest freeze over a mutated document, so
    /// a test can isolate the channel law from the freeze
    /// check (the planted-control shape the programme uses).
    fn refreeze(json: &str, mutate: impl FnOnce(&mut Map<String, Value>)) -> String {
        let mut doc: Value = serde_json::from_str(json).expect("fixture parses");
        {
            let obj = doc.as_object_mut().expect("fixture is an object");
            mutate(obj);
            obj.remove("freeze_sha256");
        }
        let hash = freeze_hash(&doc);
        doc.as_object_mut()
            .expect("fixture is an object")
            .insert("freeze_sha256".to_string(), Value::String(hash));
        serde_json::to_string(&doc).expect("serialises")
    }

    #[test]
    fn uart_fixture_loads_and_encodes_family_a() {
        let p = BleProfile::load(UART).expect("wizard-frozen UART profile verifies");
        assert_eq!(p.anchor_kind, "static-address");
        assert!(p.enrolable());
        let ch = p.channel("vibrate").expect("vibrate channel");
        assert_eq!(ch.family, BleFamily::A);
        assert_eq!(ch.encode_level(12).unwrap(), b"Vibrate:12;");
        assert_eq!(ch.encode_level(20).unwrap(), b"Vibrate:20;");
        assert_eq!(ch.encode_stop(), b"Vibrate:0;");
        assert!(ch.encode_level(21).is_err());
    }

    #[test]
    fn single_write_fixture_loads_and_encodes_family_c() {
        let p = BleProfile::load(SINGLE_WRITE).expect("wizard-frozen SW profile verifies");
        let ch = p.channel("vibrate").expect("vibrate channel");
        assert_eq!(ch.family, BleFamily::C);
        assert_eq!(ch.device_value(10).unwrap(), 127);
        assert_eq!(ch.encode_level(10).unwrap(), vec![127]);
        assert_eq!(ch.encode_level(20).unwrap(), vec![255]);
        assert_eq!(ch.encode_stop(), vec![0]);
    }

    #[test]
    fn multi_fixture_carries_both_families() {
        let p = BleProfile::load(MULTI).expect("wizard-frozen MULTI profile verifies");
        let vib = p.channel_for_capability("Vibrate").expect("vibrate");
        let rot = p.channel_for_capability("Rotate").expect("rotate");
        assert_eq!(vib.encode_level(20).unwrap(), vec![255]);
        assert_eq!(rot.encode_level(7).unwrap(), b"Rotate:7;");
        assert_eq!(rot.encode_stop(), b"Rotate:0;");
        assert_eq!(p.offered_channels().len(), 2);
    }

    #[test]
    fn alert_fixture_loads_family_e_on_the_spec_range() {
        let p = BleProfile::load(ALERT).expect("wizard-frozen alert profile verifies");
        let ch = p.channel("vibrate").expect("alert channel");
        assert_eq!(ch.family, BleFamily::E);
        assert_eq!(ch.device_max, 2);
        assert_eq!(ch.unified_max, 2);
        assert_eq!(ch.encode_level(1).unwrap(), vec![1]);
        assert_eq!(ch.encode_level(2).unwrap(), vec![2]);
        assert_eq!(ch.encode_stop(), vec![0]);
        assert!(ch.encode_level(3).is_err());
    }

    #[test]
    fn drop_fixture_states_persists_with_its_pulse_cap() {
        let p = BleProfile::load(DROP).expect("wizard-frozen DROP profile verifies");
        let ch = p.channel("vibrate").expect("vibrate channel");
        assert_eq!(ch.hold_behaviour, "persists");
        assert_eq!(ch.max_pulse_ms, 1000);
    }

    #[test]
    fn twin_fixture_carries_a_session_anchor() {
        let p = BleProfile::load(TWIN_SESSION).expect("wizard-frozen twin profile verifies");
        assert_eq!(p.anchor_kind, "session");
        assert!(p.anchor.starts_with("fp:"));
    }

    #[test]
    fn unverified_sibling_is_carried_unmapped_not_offered() {
        let p = BleProfile::load(MULTI_UNVERIFIED_ROTATE)
            .expect("profile with one unverified channel still loads");
        let rot = p.channel_for_capability("Rotate").expect("rotate channel");
        assert!(!rot.offered());
        let offered = p.offered_channels();
        assert_eq!(offered.len(), 1);
        assert_eq!(offered[0].capability, "Vibrate");
        assert!(p.enrolable());
    }

    #[test]
    fn no_stop_profile_refuses_enrolment_by_name() {
        let p = BleProfile::load(NO_STOP).expect("no-stop fixture itself verifies");
        assert!(!p.enrolable());
        let err = p.require_enrolable().unwrap_err();
        assert_eq!(err.code, "enrolment_refused_no_verified_stop");
    }

    #[test]
    fn tampered_document_refuses_as_freeze_mismatch() {
        // Mutate a value but keep the recorded freeze: the
        // loader must refuse on the hash, before any law runs.
        let mut doc: Value = serde_json::from_str(UART).expect("fixture parses");
        doc["channels"][0]["device_max"] = Value::from(21);
        let tampered = serde_json::to_string(&doc).expect("serialises");
        let err = BleProfile::load(&tampered).unwrap_err();
        assert_eq!(err.code, "profile_freeze_mismatch");
    }

    #[test]
    fn family_e_with_a_wider_device_max_refuses() {
        let wide = refreeze(ALERT, |obj| {
            let ch = &mut obj["channels"][0];
            ch["device_max"] = Value::from(3);
            ch["unified_max"] = Value::from(3);
        });
        let err = BleProfile::load(&wide).unwrap_err();
        assert_eq!(err.code, "profile_invalid");
    }

    #[test]
    fn capability_outside_the_vocabulary_refuses() {
        let alien = refreeze(UART, |obj| {
            obj["channels"][0]["capability"] = Value::from("Fly");
        });
        let err = BleProfile::load(&alien).unwrap_err();
        assert_eq!(err.code, "profile_invalid");
    }

    #[test]
    fn wrong_format_refuses_before_the_freeze_check() {
        let other = refreeze(UART, |obj| {
            obj["format"] = Value::from("ble-device-profile/2");
        });
        let err = BleProfile::load(&other).unwrap_err();
        assert_eq!(err.code, "profile_invalid");
    }
}

// ---------------------------------------------------------------------
// The runtime provider: bindings, identity, execution, and the
// via-aware stop. This is the Rust landing of the lane's T2
// provider model (`provider/provider.py`), under ache's provider
// contract: enumerate into the unified model, execute gate-built
// plans only, and stop-strict.
//
// Stop honesty: a stop whose write completes is a synchronous
// zero. A stop attempted over a connection we held that cannot
// complete (link down, write error) is an **unconfirmed zero** —
// never dressed as synchronous — and latches the route off until
// the supervised recheck. A stop for a device that is simply not
// there is reported absent in the outcome and does not latch:
// nothing was being driven on it. (The Python model lumps the
// absent case into unconfirmed and latches; the production call
// recorded in the landing record keeps the latch for the case
// the law exists for — a device we were driving that we can no
// longer prove stopped.)
// ---------------------------------------------------------------------

/// One `[[ble.device]]` binding, resolved against its frozen
/// profile under the config law: the binding names the profile
/// by id and the unit by its enrolled identity anchor, and may
/// narrow channel ranges but never widen them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BleBinding {
    pub profile: BleProfile,
    pub anchor: String,
    pub channel_ceilings: Vec<(String, u32)>,
}

impl BleBinding {
    /// Resolve a binding declaration against a loaded profile.
    /// Refusals carry the config law's `config_invalid` code.
    pub fn resolve(
        profile: BleProfile,
        anchor: &str,
        channel_ceilings: Vec<(String, u32)>,
    ) -> Result<BleBinding, BleProfileError> {
        if anchor != profile.anchor {
            return Err(BleProfileError::new(
                "config_invalid",
                format!(
                    "anchor '{anchor}' does not match the frozen profile's enrolled \
                     anchor '{}'; the binding must name the bytes that were reviewed",
                    profile.anchor
                ),
            ));
        }
        for (name, ceiling) in &channel_ceilings {
            let channel = profile.channel(name).ok_or_else(|| {
                BleProfileError::new(
                    "config_invalid",
                    format!("profile {} has no channel '{name}'", profile.profile_id),
                )
            })?;
            if *ceiling > channel.unified_max {
                return Err(BleProfileError::new(
                    "config_invalid",
                    format!(
                        "ceiling {ceiling} widens the profile's range for channel \
                         '{name}' (max {}); a binding may narrow a profile, never \
                         widen it — config refused",
                        channel.unified_max
                    ),
                ));
            }
        }
        Ok(BleBinding {
            profile,
            anchor: anchor.to_string(),
            channel_ceilings,
        })
    }

    /// The unified id derives from the identity anchor, never
    /// from the model name.
    pub fn device_id(&self) -> String {
        let digest = Sha256::digest(self.anchor.as_bytes());
        let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
        format!("ble:{}", &hex[..12])
    }

    /// The binding-effective max for a channel: the profile max,
    /// narrowed by a declared ceiling where one exists.
    pub fn effective_max(&self, channel_name: &str, profile_max: u32) -> u32 {
        for (name, ceiling) in &self.channel_ceilings {
            if name == channel_name {
                return profile_max.min(*ceiling);
            }
        }
        profile_max
    }
}

/// How one binding resolved against one scan.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Resolution {
    Live,
    Absent,
    Ambiguous,
}

/// Parse a session anchor `fp:<name>:<svc,svc,...>` into the
/// (name, services) fingerprint it names, else None. The name is
/// everything before the anchor's last colon.
fn anchor_fingerprint(anchor: &str) -> Option<(String, Vec<String>)> {
    let rest = anchor.strip_prefix("fp:")?;
    let (name, services) = rest.rsplit_once(':')?;
    if name.is_empty() || services.is_empty() {
        return None;
    }
    Some((
        name.to_string(),
        services.split(',').map(str::to_string).collect(),
    ))
}

/// One channel's stop outcome.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChannelStopOutcome {
    /// The stop write completed: a synchronous zero.
    Confirmed,
    /// The device was not there to stop (no cached connection,
    /// and the connect attempt failed). Reported, never dressed
    /// as synchronous; does not latch the route.
    Absent { reason: String },
    /// A stop was attempted over a connection we held and could
    /// not be confirmed; the route latches off.
    UnconfirmedZero { reason: String },
}

impl ChannelStopOutcome {
    pub fn confirmed(&self) -> bool {
        matches!(self, ChannelStopOutcome::Confirmed)
    }
}

/// One device's stop outcome: per-channel, stop-strict.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StopOutcome {
    pub device: String,
    pub confirmed: bool,
    pub channels: Vec<(String, ChannelStopOutcome)>,
}

/// One channel's supervised-recheck verification.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecheckChannel {
    /// The state read back all-zero after the stop write.
    ReadbackZero,
    /// The characteristic offers no machine check; the write
    /// completed, and the record says exactly that.
    WriteCompleted,
    /// The state read back nonzero: the zero is NOT verified.
    ReadbackNonzero,
    Failed {
        reason: String,
    },
}

/// The supervised stop recheck's outcome for one device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecheckOutcome {
    pub device: String,
    pub confirmed: bool,
    pub channels: Vec<(String, RecheckChannel)>,
    pub reason: Option<String>,
}

/// The arm-decision context the enrolment gate consults (the
/// skeleton server's `arm()` inputs): computed from a fresh
/// enumeration, so ambiguity is current.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArmContext {
    pub binding_count: usize,
    pub ambiguous: Vec<String>,
    pub any_enrolable: bool,
    pub target: Option<TargetArm>,
    /// A2: device ids whose live firmware differs from the value
    /// their frozen profile recorded at enrolment
    /// (`profile_drift_firmware`); the gate refuses arm for a
    /// drifted target by that name.
    pub drifted: Vec<String>,
}

/// One arm target's state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TargetArm {
    Missing,
    Enrolable(bool),
}

struct BleInner {
    conns: HashMap<String, Box<dyn BleConnection>>,
    resolved: HashMap<String, String>,
    present: HashSet<String>,
    ambiguous: HashSet<String>,
    picked: HashMap<String, String>,
    route_latched_off: bool,
    last_stop: BTreeMap<String, StopOutcome>,
    /// A2: the latest telemetry snapshot per device id.
    telemetry: HashMap<String, TelemetrySnapshot>,
    /// A2: RSSI by address, from the most recent scan.
    rssi_by_address: HashMap<String, i64>,
}

/// A2 telemetry cadence (feature-adaptation DESIGN.md §2): the
/// runtime polls battery no more often than once per 30 s of
/// session time; on the transport's logical clock that is 30
/// ticks. Reads at enumeration and on arm are sanctioned points,
/// not cadence violations.
pub const TELEMETRY_CADENCE_TICKS: i64 = 30;

/// One device's latest A2 telemetry snapshot: observed metadata
/// for the unified record. Advisory only — telemetry never
/// raises a ceiling, extends a watchdog, or keeps output alive;
/// the one hard consequence is the firmware drift refusal.
#[derive(Clone, Debug, PartialEq)]
pub struct TelemetrySnapshot {
    pub battery: Option<u8>,
    pub firmware: Option<String>,
    pub rssi: Option<i64>,
    /// Live firmware differs from the enrolled value.
    pub drifted: bool,
    pub last_read_tick: Option<i64>,
}

/// The `ble:` provider: enrolled-profile BLE devices under the
/// one gate.
pub struct BleProvider {
    transport: Arc<dyn BleTransport>,
    bindings: Vec<BleBinding>,
    inner: Mutex<BleInner>,
}

impl BleProvider {
    pub fn new(transport: Arc<dyn BleTransport>, bindings: Vec<BleBinding>) -> BleProvider {
        BleProvider {
            transport,
            bindings,
            inner: Mutex::new(BleInner {
                conns: HashMap::new(),
                resolved: HashMap::new(),
                present: HashSet::new(),
                ambiguous: HashSet::new(),
                picked: HashMap::new(),
                route_latched_off: false,
                last_stop: BTreeMap::new(),
                telemetry: HashMap::new(),
                rssi_by_address: HashMap::new(),
            }),
        }
    }

    /// Build the provider from the validated config: load the
    /// frozen profiles from `ble.profiles_dir` and resolve every
    /// `[[ble.device]]` binding against them, under the config
    /// law. A refusal here refuses startup — the server never
    /// runs half-configured.
    pub fn from_config(
        config: &crate::config::Config,
        transport: Arc<dyn BleTransport>,
    ) -> Result<BleProvider, BleProfileError> {
        let profiles = if config.ble.devices.is_empty() {
            BTreeMap::new()
        } else {
            BleProfile::load_directory(std::path::Path::new(&config.ble.profiles_dir))?
        };
        let mut bindings = Vec::with_capacity(config.ble.devices.len());
        for decl in &config.ble.devices {
            let profile = profiles.get(&decl.profile).cloned().ok_or_else(|| {
                BleProfileError::new(
                    "config_invalid",
                    format!(
                        "[[ble.device]]: profile '{}' is not a loaded frozen profile",
                        decl.profile
                    ),
                )
            })?;
            let ceilings = decl
                .channels
                .iter()
                .map(|ch| (ch.name.clone(), ch.ceiling))
                .collect();
            bindings.push(BleBinding::resolve(profile, &decl.anchor, ceilings)?);
        }
        Ok(BleProvider::new(transport, bindings))
    }

    pub fn bindings(&self) -> &[BleBinding] {
        &self.bindings
    }

    pub fn binding_for(&self, device_id: &str) -> Option<&BleBinding> {
        self.bindings.iter().find(|b| b.device_id() == device_id)
    }

    /// Whether the route is latched off after an unconfirmed zero.
    pub fn route_latched_off(&self) -> bool {
        self.inner.lock().unwrap().route_latched_off
    }

    /// The most recent stop outcome per device, for surfaces that
    /// report stop honesty in detail.
    pub fn last_stop(&self, device_id: &str) -> Option<StopOutcome> {
        self.inner.lock().unwrap().last_stop.get(device_id).cloned()
    }

    // -- identity resolution -------------------------------------

    fn resolve(
        &self,
        inner: &BleInner,
        binding: &BleBinding,
        ads: &[ScanAd],
    ) -> (Resolution, Option<String>) {
        if binding.profile.anchor_kind != "session" {
            if ads.iter().any(|ad| ad.address == binding.anchor) {
                return (Resolution::Live, Some(binding.anchor.clone()));
            }
            return (Resolution::Absent, None);
        }
        let Some((name, services)) = anchor_fingerprint(&binding.anchor) else {
            return (Resolution::Absent, None);
        };
        let matches: Vec<&ScanAd> = ads
            .iter()
            .filter(|ad| ad.name == name && ad.fingerprint_services == services)
            .collect();
        if let Some(picked) = inner.picked.get(&binding.device_id()) {
            if matches.iter().any(|ad| &ad.address == picked) {
                return (Resolution::Live, Some(picked.clone()));
            }
            return (Resolution::Absent, None);
        }
        match matches.len() {
            1 => (Resolution::Live, Some(matches[0].address.clone())),
            n if n > 1 => (Resolution::Ambiguous, None),
            _ => (Resolution::Absent, None),
        }
    }

    /// Bound session devices whose last scan was ambiguous — the
    /// master refuses to arm them.
    pub fn ambiguous_devices(&self) -> HashSet<String> {
        self.inner.lock().unwrap().ambiguous.clone()
    }

    /// The operator's pick for an ambiguous session device: pin
    /// its resolution to one live unit among the fingerprint
    /// matches. A pick of a unit that does not match the
    /// profile's fingerprint is refused — the pick resolves
    /// ambiguity, it does not override identity. Returns the
    /// skeleton's dict shape (`{"ok": ...}`).
    pub fn pick_unit(&self, device_id: &str, address: &str) -> Value {
        let Some(binding) = self.binding_for(device_id) else {
            return serde_json::json!({
                "ok": false,
                "error": {"code": "device_not_found",
                          "message": format!("no bound device '{device_id}'")},
            });
        };
        let ads = match self.transport.scan() {
            Ok(ads) => ads,
            Err(e) => {
                return serde_json::json!({
                    "ok": false,
                    "error": {"code": e.code(), "message": e.message},
                });
            }
        };
        let fingerprint = anchor_fingerprint(&binding.anchor);
        let matches: HashSet<&str> = ads
            .iter()
            .filter(|ad| {
                fingerprint.as_ref().is_some_and(|(name, services)| {
                    &ad.name == name && &ad.fingerprint_services == services
                })
            })
            .map(|ad| ad.address.as_str())
            .collect();
        if !matches.contains(address) {
            return serde_json::json!({
                "ok": false,
                "error": {
                    "code": "identity_pick_not_a_match",
                    "message": format!(
                        "{address} is not among the live units matching \
                         {device_id}'s fingerprint"
                    ),
                },
            });
        }
        let mut inner = self.inner.lock().unwrap();
        inner
            .picked
            .insert(device_id.to_string(), address.to_string());
        inner.ambiguous.remove(device_id);
        inner
            .resolved
            .insert(device_id.to_string(), address.to_string());
        serde_json::json!({"ok": true, "device": device_id, "address": address})
    }

    // -- enumeration ----------------------------------------------

    /// Enumerate bound devices confirmed live, in the unified
    /// model. A transport that cannot enumerate reports its typed
    /// error rather than inventing an empty list. Derived
    /// channels are carried unmapped (max `None`): runtime
    /// oscillation synthesis is not modelled, and the refusal is
    /// by name at this load surface — never a silent plain
    /// channel over the base characteristic.
    pub fn enumerate(&self) -> Result<Vec<Device>, ProviderUnavailable> {
        let ads = self.transport.scan()?;
        let mut inner = self.inner.lock().unwrap();
        inner.present = ads.iter().map(|ad| ad.address.clone()).collect();
        inner.rssi_by_address = ads.iter().map(|ad| (ad.address.clone(), ad.rssi)).collect();
        let names: HashMap<&str, &str> = ads
            .iter()
            .map(|ad| (ad.address.as_str(), ad.name.as_str()))
            .collect();
        inner.ambiguous.clear();
        let mut out = Vec::new();
        for binding in &self.bindings {
            let (status, address) = self.resolve(&inner, binding, &ads);
            match status {
                Resolution::Absent => continue, // absent honestly: declared, not live
                Resolution::Ambiguous => {
                    inner.ambiguous.insert(binding.device_id());
                    out.push(unified_device(binding, None, None));
                }
                Resolution::Live => {
                    let address = address.expect("live resolution carries an address");
                    let scanned = names.get(address.as_str()).map(|n| (*n).to_string());
                    inner.resolved.insert(binding.device_id(), address);
                    // A2: enumeration is a sanctioned telemetry
                    // read point (cadence-throttled).
                    self.refresh_telemetry(&mut inner, binding, false);
                    let snapshot = inner.telemetry.get(&binding.device_id()).cloned();
                    out.push(unified_device(binding, scanned, snapshot.as_ref()));
                }
            }
        }
        Ok(out)
    }

    /// The arm-decision context for the enrolment gate, from a
    /// fresh enumeration.
    pub fn arm_context(&self, target: Option<&str>) -> ArmContext {
        let _ = self.enumerate();
        // A2: arm is the second sanctioned telemetry read point —
        // the drift comparison is made against a fresh read, not
        // a stale cache.
        {
            let mut inner = self.inner.lock().unwrap();
            for binding in &self.bindings {
                if inner.resolved.contains_key(&binding.device_id()) {
                    self.refresh_telemetry(&mut inner, binding, true);
                }
            }
        }
        let ambiguous = self.ambiguous_devices();
        let drifted = {
            let inner = self.inner.lock().unwrap();
            self.bindings
                .iter()
                .filter(|b| {
                    inner
                        .telemetry
                        .get(&b.device_id())
                        .is_some_and(|t| t.drifted)
                })
                .map(|b| b.device_id())
                .collect()
        };
        ArmContext {
            binding_count: self.bindings.len(),
            ambiguous: ambiguous.into_iter().collect(),
            any_enrolable: self.bindings.iter().any(|b| b.profile.enrolable()),
            target: target.map(|id| match self.binding_for(id) {
                None => TargetArm::Missing,
                Some(b) => TargetArm::Enrolable(b.profile.enrolable()),
            }),
            drifted,
        }
    }

    /// The latest A2 telemetry snapshot for a device, where a
    /// read has landed.
    pub fn telemetry(&self, device_id: &str) -> Option<TelemetrySnapshot> {
        self.inner.lock().unwrap().telemetry.get(device_id).cloned()
    }

    /// A2 telemetry read: battery + firmware over the cached
    /// connection, cadence-throttled unless `force` (the arm
    /// point). A failed connection or read leaves the previous
    /// snapshot untouched and unstamped, so a later point retries.
    /// Telemetry characteristics are only ever read here — this
    /// provider never writes to the Battery or Device Information
    /// services.
    fn refresh_telemetry(&self, inner: &mut BleInner, binding: &BleBinding, force: bool) {
        let device_id = binding.device_id();
        let now = self.transport.now_ticks();
        let due = force
            || match inner.telemetry.get(&device_id) {
                None => true,
                Some(s) => s
                    .last_read_tick
                    .is_none_or(|t| now - t >= TELEMETRY_CADENCE_TICKS),
            };
        if !due {
            return;
        }
        // Connection discipline: a telemetry read rides a
        // connection the runtime already holds. It may OPEN one
        // only for a unit whose frozen profile records telemetry
        // — a unit enrolled under A2, where telemetry is part of
        // the enrolled contract. For a pre-A2 profile the read
        // waits for the first output/stop connection; enumeration
        // and arm stay scan-only, exactly as the reference
        // implementation's ground truth records them.
        let live = inner
            .conns
            .get(&device_id)
            .is_some_and(|conn| conn.connected());
        if !live && binding.profile.telemetry.is_none() {
            return;
        }
        let address = self
            .connect_address(inner, binding)
            .unwrap_or_else(|_| binding.anchor.clone());
        let rssi = inner.rssi_by_address.get(&address).copied();
        let conn = match self.connection(inner, binding) {
            Ok(conn) => conn,
            Err(_) => return,
        };
        let services = conn.discover();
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
        // The enrolment-recorded battery characteristic wins; a
        // pre-A2 profile falls back to the standard location.
        let battery_uuid = binding
            .profile
            .telemetry
            .as_ref()
            .and_then(|t| t.battery_char.clone())
            .or_else(|| find_char(0x180F, 0x2A19));
        let battery = battery_uuid
            .and_then(|uuid| conn.read(&uuid).ok())
            .and_then(|bytes| bytes.first().copied());
        let firmware = find_char(0x180A, 0x2A26)
            .and_then(|uuid| conn.read(&uuid).ok())
            .map(|bytes| String::from_utf8_lossy(&bytes).into_owned());
        // Drift is a comparison, not a latch: a unit whose live
        // firmware again matches the enrolled value is the
        // enrolled unit. Battery and RSSI never drift.
        let drifted = match (
            binding
                .profile
                .telemetry
                .as_ref()
                .and_then(|t| t.firmware.as_ref()),
            firmware.as_ref(),
        ) {
            (Some(enrolled), Some(live)) => enrolled != live,
            _ => false,
        };
        inner.telemetry.insert(
            device_id,
            TelemetrySnapshot {
                battery,
                firmware,
                rssi,
                drifted,
                last_read_tick: Some(now),
            },
        );
    }

    /// A2 drift fence on the output path: refresh (cadence-
    /// throttled), then refuse a drifted device's output by name.
    /// Stop never passes through here — a drifted unit can always
    /// be stopped.
    fn guard_drift(&self, binding: &BleBinding) -> Result<(), AcheError> {
        let mut inner = self.inner.lock().unwrap();
        self.refresh_telemetry(&mut inner, binding, false);
        if inner
            .telemetry
            .get(&binding.device_id())
            .is_some_and(|t| t.drifted)
        {
            return Err(AcheError::new(
                ErrorCode::ProviderUnavailable,
                format!(
                    "profile_drift_firmware: device {} reports firmware that differs \
                     from the value recorded in its frozen profile at enrolment; \
                     output is refused until the unit is re-enrolled \
                     (feature-adaptation DESIGN.md §2)",
                    binding.device_id()
                ),
            ));
        }
        Ok(())
    }

    // -- connection management --------------------------------------

    /// The address to connect to: the anchor itself for
    /// address-anchored bindings; the resolved live address for
    /// session bindings (resolved against a fresh scan if the
    /// last enumeration is stale).
    fn connect_address(
        &self,
        inner: &mut BleInner,
        binding: &BleBinding,
    ) -> Result<String, ProviderUnavailable> {
        if binding.profile.anchor_kind != "session" {
            return Ok(binding.anchor.clone());
        }
        if let Some(address) = inner.resolved.get(&binding.device_id())
            && inner.present.contains(address)
        {
            return Ok(address.clone());
        }
        let ads = self.transport.scan()?;
        let (status, address) = self.resolve(inner, binding, &ads);
        if status != Resolution::Live {
            let status = match status {
                Resolution::Absent => "absent",
                Resolution::Ambiguous => "ambiguous",
                Resolution::Live => unreachable!(),
            };
            return Err(ProviderUnavailable::new(format!(
                "session device {} is {status}; it cannot be connected until \
                 it resolves uniquely (DESIGN.md §4)",
                binding.device_id()
            )));
        }
        let address = address.expect("live resolution carries an address");
        inner.resolved.insert(binding.device_id(), address.clone());
        Ok(address)
    }

    /// The cached live connection for a binding, connecting (and
    /// subscribing to every notify characteristic, as a real
    /// central would after discovery) when there is none.
    fn connection<'i>(
        &self,
        inner: &'i mut BleInner,
        binding: &BleBinding,
    ) -> Result<&'i mut (dyn BleConnection + 'static), ProviderUnavailable> {
        let device_id = binding.device_id();
        let live = inner
            .conns
            .get(&device_id)
            .is_some_and(|conn| conn.connected());
        if live {
            return Ok(&mut **inner.conns.get_mut(&device_id).expect("checked above"));
        }
        let address = self.connect_address(inner, binding)?;
        let mut conn = self.transport.connect(&address)?;
        let inbox = new_inbox();
        for svc in conn.discover() {
            for ch in svc.characteristics {
                if ch.properties.iter().any(|p| p == "notify") {
                    let _ = conn.subscribe(&ch.uuid, inbox.clone());
                }
            }
        }
        inner.conns.insert(device_id.clone(), conn);
        Ok(&mut **inner.conns.get_mut(&device_id).expect("just inserted"))
    }

    // -- execution: plans only ---------------------------------------

    fn write_level(
        &self,
        binding: &BleBinding,
        feature: &str,
        strength: i64,
    ) -> Result<(), AcheError> {
        let channel = binding
            .profile
            .channel_for_capability(feature)
            .ok_or_else(|| {
                AcheError::new(
                    ErrorCode::CapabilityUnsupported,
                    format!(
                        "device {} offers no channel for feature {feature}",
                        binding.device_id()
                    ),
                )
            })?;
        if let Some(derived) = &channel.derived {
            return Err(AcheError::new(
                ErrorCode::CapabilityUnsupported,
                format!(
                    "derived_channel_runtime_unmodelled: channel '{}' of device {} is a \
                     derived (oscillation) channel over '{}'; runtime oscillation \
                     synthesis is not modelled, and a derived channel is never driven \
                     as a plain channel over its base characteristic (A1 follow-on 2)",
                    channel.name,
                    binding.device_id(),
                    derived.from_channel
                ),
            ));
        }
        if !channel.offered() {
            return Err(AcheError::new(
                ErrorCode::CapabilityUnsupported,
                format!(
                    "capability_unsupported: channel '{}' (feature {feature}) of device {} \
                     was carried unmapped at enrolment — its stop was never verified",
                    channel.name,
                    binding.device_id()
                ),
            ));
        }
        let strength = u32::try_from(strength).map_err(|_| {
            AcheError::new(
                ErrorCode::RequestInvalid,
                format!("gate plan carries a negative strength {strength}"),
            )
        })?;
        let bytes = channel
            .encode_level(strength)
            .map_err(|e| AcheError::new(ErrorCode::CapabilityUnsupported, e.message.clone()))?;
        let char_uuid = channel.char_uuid.clone();
        let mut inner = self.inner.lock().unwrap();
        let conn = self
            .connection(&mut inner, binding)
            .map_err(|e| AcheError::new(ErrorCode::ProviderUnavailable, e.message))?;
        conn.write(&char_uuid, &bytes)
            .map_err(|e| AcheError::new(ErrorCode::ProviderUnavailable, e))
    }

    // -- stop ------------------------------------------------------------

    /// Zero every offered channel of one device, stop-strict:
    /// every channel is attempted even if one fails. Each
    /// channel's stop is resolved through its profile —
    /// `stop.via` first — so a combined-stop profile's stop
    /// writes the declared stop characteristic and bytes, never
    /// the channel's own inert encoding.
    pub fn stop_device(&self, device_id: &str) -> StopOutcome {
        let Some(binding) = self.binding_for(device_id) else {
            return StopOutcome {
                device: device_id.to_string(),
                confirmed: false,
                channels: Vec::new(),
            };
        };
        let mut channels = Vec::new();
        let mut confirmed = true;
        for channel in binding.profile.offered_channels() {
            let (uuid, bytes) = channel.stop_write();
            let outcome = self.write_stop(&mut self.inner.lock().unwrap(), binding, &uuid, &bytes);
            confirmed = confirmed && outcome.confirmed();
            channels.push((channel.name.clone(), outcome));
        }
        let outcome = StopOutcome {
            device: device_id.to_string(),
            confirmed,
            channels,
        };
        self.inner
            .lock()
            .unwrap()
            .last_stop
            .insert(device_id.to_string(), outcome.clone());
        outcome
    }

    fn write_stop(
        &self,
        inner: &mut BleInner,
        binding: &BleBinding,
        char_uuid: &str,
        stop_bytes: &[u8],
    ) -> ChannelStopOutcome {
        let device_id = binding.device_id();
        if !inner.conns.contains_key(&device_id) {
            // No cached connection: connect to deliver the stop.
            // A device that is not there reports absent — nothing
            // was being driven on it, and the route does not latch.
            if let Err(e) = self.connection(inner, binding) {
                return ChannelStopOutcome::Absent { reason: e.message };
            }
        }
        let conn = inner.conns.get_mut(&device_id).expect("connection ensured");
        if !conn.connected() {
            // A dead cached connection is never silently
            // reconnected over by a stop: reconnecting would
            // convert an unconfirmed zero into a confirmed one
            // without the supervised check DESIGN.md §4 requires.
            inner.route_latched_off = true;
            return ChannelStopOutcome::UnconfirmedZero {
                reason: "link is down".to_string(),
            };
        }
        match conn.write(char_uuid, stop_bytes) {
            Ok(()) => ChannelStopOutcome::Confirmed,
            Err(e) => {
                inner.route_latched_off = true;
                ChannelStopOutcome::UnconfirmedZero { reason: e }
            }
        }
    }

    /// DESIGN.md §4's cure for an unconfirmed zero: a fresh
    /// operator check — reconnect to the bound unit, send each
    /// offered channel's stop under supervision (resolved
    /// through `stop.via`, like every stop), and verify the zero
    /// where the protocol offers a machine check (a state
    /// read-back). The route unlatches only on a verified zero
    /// for every offered channel; anything else leaves the latch
    /// on and says why.
    pub fn supervised_stop_recheck(&self, device_id: &str) -> RecheckOutcome {
        let Some(binding) = self.binding_for(device_id) else {
            return RecheckOutcome {
                device: device_id.to_string(),
                confirmed: false,
                channels: Vec::new(),
                reason: Some("no binding".to_string()),
            };
        };
        let mut inner = self.inner.lock().unwrap();
        let address = match self.connect_address(&mut inner, binding) {
            Ok(address) => address,
            Err(e) => {
                return RecheckOutcome {
                    device: device_id.to_string(),
                    confirmed: false,
                    channels: Vec::new(),
                    reason: Some(format!("reconnect failed: {}", e.message)),
                };
            }
        };
        let mut conn = match self.transport.connect(&address) {
            Ok(conn) => conn,
            Err(e) => {
                return RecheckOutcome {
                    device: device_id.to_string(),
                    confirmed: false,
                    channels: Vec::new(),
                    reason: Some(format!("reconnect failed: {}", e.message)),
                };
            }
        };
        let inbox = new_inbox();
        let services = conn.discover();
        for svc in &services {
            for ch in &svc.characteristics {
                if ch.properties.iter().any(|p| p == "notify") {
                    let _ = conn.subscribe(&ch.uuid, inbox.clone());
                }
            }
        }
        let mut channels = Vec::new();
        let mut confirmed = true;
        for channel in binding.profile.offered_channels() {
            let (uuid, bytes) = channel.stop_write();
            let outcome = match conn.write(&uuid, &bytes) {
                Err(e) => {
                    confirmed = false;
                    RecheckChannel::Failed { reason: e }
                }
                Ok(()) => {
                    let readable = services.iter().any(|svc| {
                        svc.characteristics.iter().any(|ch| {
                            ch.uuid == channel.char_uuid
                                && ch.properties.iter().any(|p| p == "read")
                        })
                    });
                    if !readable {
                        RecheckChannel::WriteCompleted
                    } else {
                        match conn.read(&channel.char_uuid) {
                            Ok(value) if !value.is_empty() && value.iter().all(|b| *b == 0) => {
                                RecheckChannel::ReadbackZero
                            }
                            Ok(_) => {
                                confirmed = false;
                                RecheckChannel::ReadbackNonzero
                            }
                            Err(e) => {
                                confirmed = false;
                                RecheckChannel::Failed { reason: e }
                            }
                        }
                    }
                }
            };
            channels.push((channel.name.clone(), outcome));
        }
        inner.conns.insert(device_id.to_string(), conn);
        if confirmed {
            inner.route_latched_off = false;
        }
        RecheckOutcome {
            device: device_id.to_string(),
            confirmed,
            channels,
            reason: None,
        }
    }
}

/// The unified-model record for one bound device.
fn unified_device(
    binding: &BleBinding,
    scanned_name: Option<String>,
    telemetry: Option<&TelemetrySnapshot>,
) -> Device {
    let profile = &binding.profile;
    Device {
        id: binding.device_id(),
        provider: ProviderId::Ble,
        name: scanned_name.unwrap_or_else(|| profile.device_name.clone()),
        kind: Some(PROFILE_FORMAT.to_string()),
        // A2: the unified model's battery field, from the latest
        // telemetry read; `None` (JSON null) for a unit with no
        // Battery Service — it enrols and runs normally.
        battery: telemetry.and_then(|t| t.battery),
        capabilities: profile
            .channels
            .iter()
            .map(|ch| Capability {
                feature: ch.capability.clone(),
                // A derived channel is carried unmapped: refused
                // by name at this load surface, never offered.
                max: if ch.offered() && ch.derived.is_none() {
                    Some(
                        u8::try_from(binding.effective_max(&ch.name, ch.unified_max))
                            .unwrap_or(u8::MAX),
                    )
                } else {
                    None
                },
                native: ch.name.clone(),
                steps: None,
            })
            .collect(),
        capability_source: "enrolled",
        class_marks: Vec::new(),
        // A2 provider detail: RSSI + observed firmware as
        // diagnostics (never the unified scale, never gate
        // input); the drift state rides here by name.
        diagnostics: telemetry.map(|t| {
            let mut detail = serde_json::json!({
                "rssi": t.rssi,
                "firmware": t.firmware,
            });
            if t.drifted {
                detail["state"] = serde_json::json!("profile_drift_firmware");
            }
            detail
        }),
    }
}

impl DeviceProvider for BleProvider {
    fn probe(&self) -> ProviderProbe {
        if self.bindings.is_empty() {
            ProviderProbe {
                provider: ProviderId::Ble,
                state: "unconfigured",
                available: false,
                note: "no [[ble.device]] binding is configured; the ble provider \
                       has nothing to enumerate"
                    .to_string(),
            }
        } else {
            ProviderProbe {
                provider: ProviderId::Ble,
                state: "ready",
                available: true,
                note: format!(
                    "{} frozen profile binding(s); devices enumerate when live",
                    self.bindings.len()
                ),
            }
        }
    }

    fn discover(&self) -> crate::error::Result<Vec<Device>> {
        self.enumerate()
            .map_err(|e| AcheError::new(ErrorCode::ProviderUnavailable, e.message))
    }

    fn execute(&self, plan: &AllowedOutput) -> crate::error::Result<()> {
        if self.inner.lock().unwrap().route_latched_off {
            return Err(AcheError::new(
                ErrorCode::ProviderUnavailable,
                "the ble: route is latched off after an unconfirmed zero; a fresh \
                 operator check is required (DESIGN.md §4)",
            ));
        }
        match plan {
            AllowedOutput::Stop => self.zero().map(|_| ()),
            AllowedOutput::Function {
                feature,
                strength,
                toy,
                ..
            } => {
                let binding = self.binding_for(toy).ok_or_else(|| {
                    AcheError::new(
                        ErrorCode::ProviderUnavailable,
                        format!("no binding for {toy}"),
                    )
                })?;
                self.guard_drift(binding)?;
                self.write_level(binding, feature, *strength)
            }
            AllowedOutput::Pattern {
                features,
                strengths,
                toy,
                ..
            } => {
                let binding = self.binding_for(toy).ok_or_else(|| {
                    AcheError::new(
                        ErrorCode::ProviderUnavailable,
                        format!("no binding for {toy}"),
                    )
                })?;
                self.guard_drift(binding)?;
                for (letter, strength) in features.bytes().zip(strengths.iter()) {
                    let feature =
                        crate::decide::pattern_letter_action(letter).ok_or_else(|| {
                            AcheError::new(
                                ErrorCode::CapabilityUnsupported,
                                format!("pattern letter {:?} names no feature", letter as char),
                            )
                        })?;
                    self.write_level(binding, feature, *strength)?;
                }
                Ok(())
            }
            AllowedOutput::Preset { name, .. } => Err(AcheError::new(
                ErrorCode::CapabilityUnsupported,
                format!("ble devices offer no named presets (preset {name:?} refused)"),
            )),
        }
    }

    fn zero(&self) -> crate::error::Result<bool> {
        let mut issued = false;
        let mut unconfirmed: Vec<String> = Vec::new();
        for binding in &self.bindings {
            let outcome = self.stop_device(&binding.device_id());
            for (name, channel) in &outcome.channels {
                match channel {
                    ChannelStopOutcome::Confirmed => issued = true,
                    ChannelStopOutcome::UnconfirmedZero { reason } => {
                        unconfirmed.push(format!("{} channel {name}: {reason}", outcome.device));
                    }
                    ChannelStopOutcome::Absent { .. } => {}
                }
            }
        }
        if !unconfirmed.is_empty() {
            return Err(AcheError::new(
                ErrorCode::ProviderUnavailable,
                format!(
                    "ble stop unconfirmed — {}; the route is latched off pending a \
                     supervised stop recheck (DESIGN.md §4)",
                    unconfirmed.join("; ")
                ),
            ));
        }
        Ok(issued)
    }
}

// ---------------------------------------------------------------------
// Runtime gates for the production provider (the A1 follow-ons):
// the via-aware stop path, the derived-channel named refusal, the
// per-channel runtime mapping, binding resolution, session
// identity, and the unconfirmed-stop latch. Personas and profiles
// are the Python suites' own fixtures — the same ground truth the
// enrolment parity suites replay.
// ---------------------------------------------------------------------

#[cfg(test)]
mod runtime_tests {
    use super::*;
    use crate::ble_sim::{AddressKind, CombinedScope, Persona, Radio};
    use serde_json::json;
    use std::sync::Mutex;

    fn load_fixture(rel: &str) -> BleProfile {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(rel);
        BleProfile::load(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    fn radio_with(persona: Persona, address: &str) -> (Arc<Mutex<Radio>>, usize) {
        let radio = Arc::new(Mutex::new(Radio::new()));
        let slot = radio
            .lock()
            .unwrap()
            .add(persona, AddressKind::Static, address);
        (radio, slot)
    }

    fn provider_for(
        profile: BleProfile,
        anchor: &str,
        radio: Arc<Mutex<Radio>>,
    ) -> (BleProvider, BleBinding) {
        let binding = BleBinding::resolve(profile, anchor, Vec::new()).unwrap();
        let transport: Arc<dyn BleTransport> =
            Arc::new(crate::ble_sim::LoopbackTransport::new(radio));
        (BleProvider::new(transport, vec![binding.clone()]), binding)
    }

    fn function_plan(device_id: &str, feature: &str, strength: i64) -> AllowedOutput {
        AllowedOutput::Function {
            feature: feature.to_string(),
            strength,
            time_ms: 1000,
            toy: device_id.to_string(),
            clamped: false,
        }
    }

    fn writes_to(persona: &Persona, char_uuid: &str) -> Vec<Vec<u8>> {
        persona
            .log
            .writes()
            .iter()
            .filter(|w| w["char"] == char_uuid)
            .map(|w| crate::ble_pyjson::hex_decode(w["bytes_hex"].as_str().unwrap()).unwrap())
            .collect()
    }

    /// THE A1 planted control: a combined-stop profile driven
    /// through the production runtime stops via the declared stop
    /// characteristic — both channels halt, the shared stop char
    /// receives exactly the via bytes (once per channel), and
    /// neither channel's own (inert) stop encoding is ever sent.
    #[test]
    fn via_aware_stop_halts_both_channels_through_the_shared_stop_characteristic() {
        let profile = load_fixture("tests/fixtures/ble/a1/achesimcombinedstop-59640403.json");
        let vibrate = profile
            .channels
            .iter()
            .find(|c| c.name == "vibrate")
            .unwrap()
            .clone();
        let rotate = profile
            .channels
            .iter()
            .find(|c| c.name == "rotate")
            .unwrap()
            .clone();
        let via = vibrate.stop_via.clone().expect("combined-stop profile");
        assert_eq!(via.char_uuid, rotate.stop_via.as_ref().unwrap().char_uuid);
        let (radio, slot) = radio_with(
            Persona::combined_stop(CombinedScope::Both),
            "C0:00:00:00:00:43",
        );
        let (provider, binding) = provider_for(profile, "C0:00:00:00:00:43", radio.clone());
        let id = binding.device_id();

        provider.execute(&function_plan(&id, "Vibrate", 1)).unwrap();
        provider.execute(&function_plan(&id, "Rotate", 1)).unwrap();
        {
            let radio = radio.lock().unwrap();
            let persona = radio.persona(slot);
            assert_eq!(persona.level("vibrate"), 1);
            assert_eq!(persona.level("rotate"), 1);
        }

        let outcome = provider.stop_device(&id);
        assert!(
            outcome.confirmed,
            "the combined stop must confirm: {outcome:?}"
        );
        let radio = radio.lock().unwrap();
        let persona = radio.persona(slot);
        // The shared stop characteristic received exactly the via
        // bytes, once per channel.
        assert_eq!(
            writes_to(persona, &via.char_uuid),
            vec![vec![0u8], vec![0u8]],
            "the stop must be written on the via characteristic"
        );
        // The channels' own characteristics received their level
        // writes and NOTHING else — in particular not their own
        // inert stop encodings (a zero byte on vibrate, Rotate:0;
        // on rotate).
        assert_eq!(
            writes_to(persona, &vibrate.char_uuid),
            vec![vec![1u8]],
            "the channel's own stop byte must never be sent"
        );
        assert_eq!(
            writes_to(persona, &rotate.char_uuid),
            vec![b"Rotate:1;".to_vec()],
            "the channel's own Rotate:0; must never be sent"
        );
        assert_eq!(persona.level("vibrate"), 0);
        assert_eq!(persona.level("rotate"), 0);
    }

    /// A1 follow-on 2: a derived channel is never silently a plain
    /// channel — it is carried unmapped in discovery and refused
    /// by name at execution.
    #[test]
    fn derived_channel_is_refused_by_name_never_degraded() {
        let profile = load_fixture("tests/fixtures/ble/a1/achesimmulti-eced48fe.json");
        let (radio, _slot) = radio_with(Persona::multi(true), "C0:00:00:00:00:45");
        let (provider, binding) = provider_for(profile, "C0:00:00:00:00:45", radio);
        let id = binding.device_id();
        let devices = provider.discover().unwrap();
        let device = devices.iter().find(|d| d.id == id).unwrap();
        let oscillate = device
            .capabilities
            .iter()
            .find(|c| c.feature == "Oscillate")
            .expect("the derived channel is carried in discovery");
        assert_eq!(
            oscillate.max, None,
            "a derived channel is carried unmapped, never offered"
        );
        // (TargetCaps carries mapped channels only, so the gate
        // never sees a derived channel as a capability either.)
        let error = provider
            .execute(&function_plan(&id, "Oscillate", 5))
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::CapabilityUnsupported);
        assert!(
            error.message.contains("derived_channel_runtime_unmodelled"),
            "the refusal names itself: {}",
            error.message
        );
    }

    /// The A1 runtime mapping, production form: on MULTI-B the
    /// unverified channel refuses by name; the verified channel
    /// executes with the profile's floor mapping (5 → 63).
    #[test]
    fn unverified_channel_refused_verified_channel_executes_with_floor_mapping() {
        let profile = load_fixture("tests/fixtures/ble/a1/achesimmulti-1403e296.json");
        let (radio, slot) = radio_with(Persona::multi(false), "C0:00:00:00:00:42");
        let (provider, binding) = provider_for(profile, "C0:00:00:00:00:42", radio.clone());
        let id = binding.device_id();
        let error = provider
            .execute(&function_plan(&id, "Rotate", 5))
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::CapabilityUnsupported);
        assert!(
            error.message.contains("'rotate'"),
            "the refusal names the channel: {}",
            error.message
        );
        provider.execute(&function_plan(&id, "Vibrate", 5)).unwrap();
        let radio = radio.lock().unwrap();
        assert_eq!(
            radio.persona(slot).level("vibrate"),
            63,
            "floor(5 * 255 / 20) on the device, as enrolled"
        );
        drop(radio);
        assert!(provider.stop_device(&id).confirmed);
    }

    /// Binding resolution: anchor equality, unknown channels, and
    /// narrow-never-widen ceilings, all refused by name.
    #[test]
    fn binding_resolution_refuses_by_name() {
        let profile = load_fixture("tests/fixtures/ble/t2/multi-1.json");
        let error =
            BleBinding::resolve(profile.clone(), "C0:00:00:00:00:99", Vec::new()).unwrap_err();
        assert_eq!(error.code, "config_invalid");
        assert!(
            error.message.contains("does not match"),
            "{}",
            error.message
        );

        let error = BleBinding::resolve(
            profile.clone(),
            "C0:00:00:00:00:02",
            vec![("nope".to_string(), 1)],
        )
        .unwrap_err();
        assert_eq!(error.code, "config_invalid");
        assert!(
            error.message.contains("has no channel"),
            "{}",
            error.message
        );

        let error = BleBinding::resolve(
            profile.clone(),
            "C0:00:00:00:00:02",
            vec![("vibrate".to_string(), 21)],
        )
        .unwrap_err();
        assert_eq!(error.code, "config_invalid");
        assert!(error.message.contains("widens"), "{}", error.message);

        let binding = BleBinding::resolve(
            profile,
            "C0:00:00:00:00:02",
            vec![("vibrate".to_string(), 7)],
        )
        .unwrap();
        assert_eq!(binding.effective_max("vibrate", 20), 7);
        assert_eq!(binding.effective_max("rotate", 20), 20);
    }

    /// Session identity: two live units matching one fingerprint
    /// anchor enumerate as ambiguous; the operator's pick resolves
    /// exactly the picked unit; a pick that matches nothing
    /// refuses by name.
    #[test]
    fn session_identity_ambiguity_pick_and_refusal() {
        let profile = load_fixture("ble-fixtures/twin-session.json");
        let anchor = "fp:AcheSimTwin:6e400001-b5a3-f393-e0a9-e50e24dcca9e";
        let radio = Arc::new(Mutex::new(Radio::new()));
        {
            let mut radio = radio.lock().unwrap();
            radio.add(Persona::twin(), AddressKind::Static, "C0:00:00:00:00:20");
            radio.add(Persona::twin(), AddressKind::Rotating, "C0:00:00:00:00:30");
        }
        let (provider, binding) = provider_for(profile, anchor, radio);
        let id = binding.device_id();
        let ctx = provider.arm_context(None);
        assert!(
            ctx.ambiguous.contains(&id),
            "two matching live units are ambiguous: {:?}",
            ctx.ambiguous
        );
        let refused = provider.pick_unit(&id, "C0:00:00:00:00:99");
        assert_eq!(refused["ok"], json!(false));
        assert_eq!(refused["error"]["code"], json!("identity_pick_not_a_match"));
        let picked = provider.pick_unit(&id, "C0:00:00:00:00:20");
        assert_eq!(picked["ok"], json!(true));
        let ctx = provider.arm_context(None);
        assert!(ctx.ambiguous.is_empty());
        assert_eq!(ctx.target, None);
        let ctx = provider.arm_context(Some(&id));
        assert_eq!(ctx.target, Some(TargetArm::Enrolable(true)));
    }

    /// The stop-integrity latch: a stop that cannot be confirmed
    /// (the link died under held output) latches the route off;
    /// output refuses while latched; the supervised recheck —
    /// reconnect, stop, machine-verify — is the only way back.
    #[test]
    fn unconfirmed_stop_latches_until_supervised_recheck() {
        let profile = load_fixture("ble-fixtures/drop.json");
        let (radio, slot) = radio_with(Persona::drop(5), "C0:00:00:00:00:44");
        let (provider, binding) = provider_for(profile, "C0:00:00:00:00:44", radio.clone());
        let id = binding.device_id();
        provider.execute(&function_plan(&id, "Vibrate", 5)).unwrap();
        // The persona severs the link after 5 ticks of held output.
        radio.lock().unwrap().tick(6);
        let outcome = provider.stop_device(&id);
        assert!(!outcome.confirmed);
        assert!(
            outcome
                .channels
                .iter()
                .any(|(_, o)| matches!(o, ChannelStopOutcome::UnconfirmedZero { .. })),
            "{outcome:?}"
        );
        assert!(provider.route_latched_off());
        let error = provider
            .execute(&function_plan(&id, "Vibrate", 1))
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::ProviderUnavailable);
        let recheck = provider.supervised_stop_recheck(&id);
        assert!(recheck.confirmed, "{recheck:?}");
        assert!(!provider.route_latched_off());
        assert_eq!(radio.lock().unwrap().persona(slot).level("vibrate"), 0);
        provider.execute(&function_plan(&id, "Vibrate", 1)).unwrap();
        assert!(provider.stop_device(&id).confirmed);
    }

    /// Zero with no unit present is Ok(false) — nothing was
    /// driving — and never latches the route.
    #[test]
    fn zero_with_absent_device_never_latches() {
        let profile = load_fixture("tests/fixtures/ble/t2/uart-ascii-1.json");
        let radio = Arc::new(Mutex::new(Radio::new()));
        let (provider, _binding) = provider_for(profile, "C0:00:00:00:00:01", radio);
        assert!(!provider.zero().unwrap());
        assert!(!provider.route_latched_off());
    }

    /// The production config path: `[ble]` TOML → profiles loaded
    /// from profiles_dir → bindings resolved; a wrong anchor in
    /// config refuses provider construction by name.
    #[test]
    fn from_config_resolves_bindings_and_refuses_bad_anchors() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ble/t2");
        let text = format!(
            "[ble]\nenabled = true\nprofiles_dir = {dir:?}\n\
             [[ble.device]]\nprofile = \"uart-ascii-1\"\nanchor = \"C0:00:00:00:00:01\"\n\
             [[ble.device.channel]]\nname = \"vibrate\"\nceiling = 20\n",
            dir = dir.display().to_string()
        );
        let config = crate::config::Config::from_toml_str(&text).unwrap();
        let radio = Arc::new(Mutex::new(Radio::new()));
        let transport: Arc<dyn BleTransport> =
            Arc::new(crate::ble_sim::LoopbackTransport::new(radio));
        let provider = BleProvider::from_config(&config, transport).unwrap();
        let probe = provider.probe();
        assert!(probe.available, "{probe:?}");
        assert_eq!(probe.state, "ready");

        let bad = text.replace(
            "anchor = \"C0:00:00:00:00:01\"",
            "anchor = \"C0:00:00:00:00:99\"",
        );
        let config = crate::config::Config::from_toml_str(&bad).unwrap();
        let radio = Arc::new(Mutex::new(Radio::new()));
        let transport: Arc<dyn BleTransport> =
            Arc::new(crate::ble_sim::LoopbackTransport::new(radio));
        let error = BleProvider::from_config(&config, transport)
            .err()
            .expect("a bad anchor must refuse provider construction");
        assert_eq!(error.code, "config_invalid");
    }
}

// --- A2 telemetry gates ------------------------------------------------

#[cfg(test)]
mod telemetry_tests {
    use super::*;
    use crate::ble_enrol::{EnrolmentGate, Wizard};
    use crate::ble_sim::{
        AddressKind, BATTERY_LEVEL, DIS_FIRMWARE, LoopbackTransport, NUS_RX, OperatorMode, Persona,
        Radio, ScriptedOperator, TELEMETRY_CHARS,
    };
    use serde_json::json;
    use std::collections::HashMap;
    use std::sync::Mutex;

    fn temp_store(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("ache-a2-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Enrol a telemetry persona through the production wizard
    /// and load the frozen profile it wrote.
    fn enrol_telemetry(
        battery: u8,
        drain_every_ticks: i64,
        firmware: &str,
        address: &str,
        tag: &str,
    ) -> (BleProfile, Arc<Mutex<Radio>>, usize, std::path::PathBuf) {
        let radio = Arc::new(Mutex::new(Radio::new()));
        let slot = radio.lock().unwrap().add(
            Persona::telemetry(battery, drain_every_ticks, firmware),
            AddressKind::Static,
            address,
        );
        let transport: Arc<dyn BleTransport> = Arc::new(LoopbackTransport::new(radio.clone()));
        let mut world = HashMap::new();
        world.insert(address.to_string(), slot);
        let operator = ScriptedOperator::new(radio.clone(), world, OperatorMode::Truthful)
            .with_target(address);
        let store = temp_store(tag);
        let mut wizard = Wizard::new(
            transport,
            EnrolmentGate::new(),
            Box::new(operator),
            &store,
            Vec::new(),
        );
        let record = wizard.run();
        assert_eq!(
            record["outcome"]["ok"],
            json!(true),
            "the telemetry persona must enrol: {record}"
        );
        let files: Vec<_> = std::fs::read_dir(&store)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
            .collect();
        assert_eq!(files.len(), 1, "exactly one frozen profile");
        let text = std::fs::read_to_string(files[0].path()).unwrap();
        let profile = BleProfile::load(&text).unwrap();
        (profile, radio, slot, store)
    }

    fn provider_for(
        profile: BleProfile,
        anchor: &str,
        radio: Arc<Mutex<Radio>>,
    ) -> (BleProvider, BleBinding) {
        let binding = BleBinding::resolve(profile, anchor, Vec::new()).unwrap();
        let transport: Arc<dyn BleTransport> = Arc::new(LoopbackTransport::new(radio));
        (BleProvider::new(transport, vec![binding.clone()]), binding)
    }

    fn function_plan(device_id: &str, strength: i64) -> AllowedOutput {
        AllowedOutput::Function {
            feature: "Vibrate".to_string(),
            strength,
            time_ms: 1000,
            toy: device_id.to_string(),
            clamped: false,
        }
    }

    /// Ground-truth telemetry reads of one characteristic.
    fn telemetry_reads(persona: &Persona, char_uuid: &str) -> usize {
        persona
            .log
            .records()
            .iter()
            .filter(|r| {
                r["kind"] == json!("event")
                    && r["name"] == json!("telemetry-read")
                    && r["detail"]["char"] == json!(char_uuid)
            })
            .count()
    }

    /// PLAN.md A2 gate 4 (no-write proof), asserted over one
    /// persona's whole ground-truth log: zero writes to any
    /// Battery / Device Information characteristic, ever.
    fn assert_no_telemetry_writes(persona: &Persona) {
        let bad: Vec<&Value> = persona
            .log
            .writes()
            .into_iter()
            .filter(|w| TELEMETRY_CHARS.iter().any(|c| w["char"] == json!(c)))
            .collect();
        assert!(
            bad.is_empty(),
            "telemetry characteristics must never be written: {bad:?}"
        );
    }

    fn device_of(provider: &BleProvider, id: &str) -> Device {
        provider
            .enumerate()
            .unwrap()
            .into_iter()
            .find(|d| d.id == id)
            .expect("the bound device enumerates")
    }

    /// PLAN.md A2 gate 1: battery readback matches persona ground
    /// truth at three scripted levels (counted mechanically
    /// against the persona's own battery state).
    #[test]
    fn battery_readback_matches_ground_truth_at_three_scripted_levels() {
        for (tag, level) in [("lvl87", 87u8), ("lvl41", 41), ("lvl100", 100)] {
            let address = "C0:00:00:00:00:51";
            let (profile, radio, slot, _store) = enrol_telemetry(level, 0, "1.4.2", address, tag);
            // The enrolment recorded the telemetry observation in
            // the frozen profile.
            let telemetry = profile.telemetry.clone().expect("telemetry recorded");
            assert_eq!(telemetry.battery_char.as_deref(), Some(BATTERY_LEVEL));
            assert_eq!(telemetry.firmware.as_deref(), Some("1.4.2"));
            let (provider, binding) = provider_for(profile, address, radio.clone());
            let id = binding.device_id();
            let device = device_of(&provider, &id);
            assert_eq!(device.battery, Some(level), "readback at scripted {level}");
            let ground = radio.lock().unwrap().persona(slot).battery_level();
            assert_eq!(ground, Some(level), "persona ground truth at {level}");
            assert_eq!(device.battery, ground, "readback == ground truth");
            let json = device.to_json();
            assert_eq!(json["diagnostics"]["firmware"], json!("1.4.2"));
            assert_eq!(json["diagnostics"]["rssi"], json!(-50));
            assert!(json["diagnostics"].get("state").is_none());
            let persona = radio.lock().unwrap();
            assert_no_telemetry_writes(persona.persona(slot));
        }
    }

    /// PLAN.md A2 gate 1, the draining control: the draining
    /// script's level change is observed in the unified record
    /// within one cadence window — and not before it (the cache
    /// is honestly stale inside the window).
    #[test]
    fn draining_level_change_is_observed_within_one_cadence_window() {
        let address = "C0:00:00:00:00:52";
        let (profile, radio, slot, _store) = enrol_telemetry(87, 5, "1.4.2", address, "drain");
        let (provider, binding) = provider_for(profile, address, radio.clone());
        let id = binding.device_id();
        let before = radio.lock().unwrap().persona(slot).battery_level().unwrap();
        assert_eq!(device_of(&provider, &id).battery, Some(before));
        // Emit for exactly 10 ticks at a 5-tick drain interval:
        // ground truth drops by exactly 2.
        provider.execute(&function_plan(&id, 10)).unwrap();
        radio.lock().unwrap().tick(10);
        let drained = radio.lock().unwrap().persona(slot).battery_level().unwrap();
        assert_eq!(drained, before - 2, "the drain script ran as scripted");
        assert!(provider.stop_device(&id).confirmed);
        // Inside the cadence window the record still shows the
        // pre-drain read (no unsanctioned poll happened).
        assert_eq!(device_of(&provider, &id).battery, Some(before));
        // One cadence window later the change is observed.
        radio.lock().unwrap().tick(TELEMETRY_CADENCE_TICKS);
        assert_eq!(device_of(&provider, &id).battery, Some(drained));
        let persona = radio.lock().unwrap();
        assert_no_telemetry_writes(persona.persona(slot));
    }

    /// PLAN.md A2 gate 1, second half: a persona with no Battery
    /// Service enumerates with `battery: null` and enrols (and
    /// arms) normally.
    #[test]
    fn no_battery_persona_enumerates_null_and_arms_normally() {
        let path =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ble/t2/uart-ascii-1.json");
        let profile = BleProfile::load(&std::fs::read_to_string(path).unwrap()).unwrap();
        assert!(profile.telemetry.is_none(), "pre-A2 profile, no telemetry");
        let radio = Arc::new(Mutex::new(Radio::new()));
        let slot = radio.lock().unwrap().add(
            Persona::uart_ascii(),
            AddressKind::Static,
            "C0:00:00:00:00:01",
        );
        let (provider, binding) = provider_for(profile, "C0:00:00:00:00:01", radio.clone());
        let id = binding.device_id();
        let device = device_of(&provider, &id);
        assert_eq!(device.battery, None, "no Battery Service: battery is null");
        assert_eq!(device.to_json()["battery"], Value::Null);
        assert!(
            device.to_json().get("diagnostics").is_none(),
            "no telemetry read landed, so no diagnostics are claimed"
        );
        let ctx = provider.arm_context(Some(&id));
        assert_eq!(ctx.target, Some(TargetArm::Enrolable(true)));
        assert!(ctx.drifted.is_empty());
        let persona = radio.lock().unwrap();
        assert_no_telemetry_writes(persona.persona(slot));
    }

    /// PLAN.md A2 gate 2: the drift variant, bound to its
    /// pre-drift profile, refuses output with
    /// `profile_drift_firmware` at arm and at execute, while
    /// telemetry (battery) still reads. Control: the undrifted
    /// persona arms and executes.
    #[test]
    fn firmware_drift_refuses_output_by_name_while_battery_still_reads() {
        let address = "C0:00:00:00:00:53";
        let (profile, _radio, _slot, _store) =
            enrol_telemetry(87, 0, "1.4.2", address, "drift-enrol");

        // The drifted unit: same profile, firmware now 9.9.9.
        let drift_radio = Arc::new(Mutex::new(Radio::new()));
        let drift_slot = drift_radio.lock().unwrap().add(
            Persona::telemetry(87, 0, "9.9.9"),
            AddressKind::Static,
            address,
        );
        let (provider, binding) = provider_for(profile.clone(), address, drift_radio.clone());
        let id = binding.device_id();
        let ctx = provider.arm_context(Some(&id));
        assert_eq!(
            ctx.drifted,
            vec![id.clone()],
            "the drift is named in the arm context"
        );
        let mut gate = EnrolmentGate::new();
        let refused = gate.arm(Some(&id), &ctx);
        assert_eq!(refused["ok"], json!(false));
        assert_eq!(
            refused["error"]["code"],
            json!("profile_drift_firmware"),
            "arm refuses by name: {refused}"
        );
        let error = provider.execute(&function_plan(&id, 5)).unwrap_err();
        assert!(
            error.message.contains("profile_drift_firmware"),
            "execute refuses by name: {}",
            error.message
        );
        // Telemetry still reads while output is refused.
        let device = device_of(&provider, &id);
        assert_eq!(
            device.battery,
            Some(87),
            "battery still reads on a drifted unit"
        );
        assert_eq!(
            device.to_json()["diagnostics"]["state"],
            json!("profile_drift_firmware")
        );
        assert_eq!(device.to_json()["diagnostics"]["firmware"], json!("9.9.9"));
        {
            let radio = drift_radio.lock().unwrap();
            let persona = radio.persona(drift_slot);
            assert_eq!(
                persona.level("vibrate"),
                0,
                "no output reached the drifted unit"
            );
            assert_no_telemetry_writes(persona);
        }

        // Control: the undrifted unit arms and executes.
        let ok_radio = Arc::new(Mutex::new(Radio::new()));
        let ok_slot = ok_radio.lock().unwrap().add(
            Persona::telemetry(87, 0, "1.4.2"),
            AddressKind::Static,
            address,
        );
        let (provider, binding) = provider_for(profile, address, ok_radio.clone());
        let id = binding.device_id();
        let ctx = provider.arm_context(Some(&id));
        assert!(ctx.drifted.is_empty(), "matching firmware never drifts");
        let mut gate = EnrolmentGate::new();
        assert_eq!(gate.arm(Some(&id), &ctx)["ok"], json!(true));
        provider.execute(&function_plan(&id, 5)).unwrap();
        {
            let radio = ok_radio.lock().unwrap();
            let persona = radio.persona(ok_slot);
            assert_eq!(persona.level("vibrate"), 5, "the control executes");
            assert_no_telemetry_writes(persona);
        }
        assert!(provider.stop_device(&id).confirmed);
    }

    /// PLAN.md A2 gate 3: the cadence bound. Across a driven
    /// session, battery reads never exceed the design cadence,
    /// while every control write lands (write count matches the
    /// driving script's count exactly).
    #[test]
    fn cadence_bounds_session_reads_while_control_writes_are_unstarved() {
        let address = "C0:00:00:00:00:54";
        let (profile, radio, slot, _store) = enrol_telemetry(90, 0, "1.4.2", address, "cadence");
        let (provider, binding) = provider_for(profile, address, radio.clone());
        let id = binding.device_id();
        // Sanctioned read points: enumeration, then arm (forced).
        let _ = provider.enumerate().unwrap();
        let _ = provider.arm_context(Some(&id));
        let (reads_before, writes_before) = {
            let radio = radio.lock().unwrap();
            let persona = radio.persona(slot);
            (
                telemetry_reads(persona, BATTERY_LEVEL),
                persona
                    .log
                    .writes()
                    .iter()
                    .filter(|w| w["char"] == json!(NUS_RX))
                    .count(),
            )
        };
        // Drive: 10 executions, 10 ticks apart (100 ticks of
        // session). The cadence permits a refresh at ticks 30,
        // 60, 90 — exactly 3 in-session battery reads.
        for i in 0..10 {
            provider
                .execute(&function_plan(&id, if i % 2 == 0 { 5 } else { 6 }))
                .unwrap();
            radio.lock().unwrap().tick(10);
        }
        let radio = radio.lock().unwrap();
        let persona = radio.persona(slot);
        let reads_after = telemetry_reads(persona, BATTERY_LEVEL);
        assert_eq!(
            reads_after - reads_before,
            3,
            "in-session battery reads are cadence-bound (30/60/90 ticks)"
        );
        // Firmware reads ride the same refreshes, never more.
        assert_eq!(
            telemetry_reads(persona, DIS_FIRMWARE),
            telemetry_reads(persona, BATTERY_LEVEL),
            "firmware is read on the same cadence, never more often"
        );
        let writes_after = persona
            .log
            .writes()
            .iter()
            .filter(|w| w["char"] == json!(NUS_RX))
            .count();
        assert_eq!(
            writes_after - writes_before,
            10,
            "every control write landed: telemetry never starves control"
        );
        assert_no_telemetry_writes(persona);
        drop(radio);
        assert!(provider.stop_device(&id).confirmed);
    }
}
