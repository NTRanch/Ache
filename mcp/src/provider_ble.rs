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
//! Scope of this landing: the loader, the freeze check, and
//! the pure channel encodings, with known-answer tests over
//! profiles frozen by the reference enrolment wizard. Not
//! landed here (named remainder in the programme's T4
//! record): the `[[ble.device]]` config section, provider-set
//! wiring in the server, enrolment tooling on the operator
//! surface, and a live BLE backend.
//!
//! Since T5 this module is the crate's one public surface:
//! the `ache-boudoir-bind` consumer verifies an enrolled
//! boudoir device-profile by completing the frozen document
//! with the operator's concrete anchor and running it
//! through this loader — verify-then-bind, on this core.

use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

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

    /// The wire bytes that stop this channel.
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
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BleProfile {
    pub profile_id: String,
    pub device_name: String,
    pub anchor_kind: String,
    pub anchor: String,
    pub channels: Vec<BleChannel>,
    pub freeze_sha256: String,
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
        Ok(BleProfile {
            profile_id,
            device_name: req_str(obj, "device_name")?,
            anchor_kind: req_str(identity, "anchor_kind")?,
            anchor: req_str(identity, "anchor")?,
            channels,
            freeze_sha256: actual,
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
