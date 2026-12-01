//! B1 catalogue additions for ache's supplemental device
//! configuration (ache growth programme, Phase 2 batch 2): every
//! device the IoST expansion census classified B1 whose advertised
//! identifier is evidenced is added to
//! `mcp/device-config/supplemental.json`, and must resolve by name
//! with exactly its evidenced outputs through the device
//! configuration manager ache's provider builds. Batch 2's
//! population is the census's 36 B1 rows plus LiBo Lina
//! (reclassified B0 -> B1 in batch 1); the per-brand outcomes —
//! one addition, the rest held for identifier evidence — are in
//! the batch record (PHASE-2-BATCH2-RECORD.md).
//!
//! The one addition: **Love Distance Orbit** (census row 162).
//! The pinned `lovedistance.yml` carries the advertised identifier
//! `ORBIT` in its communication names and binds it to a
//! configuration misnamed "Love Distance Range" — the file binds
//! two identifiers (RANGE, ORBIT) to that one name, while the
//! manufacturer's line has ten products for the file's ten
//! advertised names, mapping 1:1 by exact name for the other nine.
//! Orbit is a distinct current product (a prostate vibrator; the
//! Range is a love egg, census row 163). The supplemental entry
//! rebinds (lovedistance, ORBIT) to its own name with the features
//! the embedded configuration's defaults carry — one vibrate
//! output, 0..=121 — spelled out in full, as user configurations
//! do not inherit protocol defaults. The RANGE binding is
//! untouched.
//!
//! Resolution here grants nothing, as everywhere in this
//! programme: a device is driven only when a provider enumerates
//! it at runtime and the `decide()` gate plans against its
//! reported capabilities. The exact-output-set assertions are the
//! catalogue form of the gate's by-name refusal: a function the
//! definition does not expose is unreported for this device and
//! refused by name, never silently approximated.

use std::collections::BTreeSet;
use std::sync::Arc;

use buttplug_core::message::OutputType;
use buttplug_server_device_config::{
    BaseDeviceIdentifier, DeviceConfigurationManager, ServerDeviceDefinition,
    ServerDeviceDefinitionBuilder, UserDeviceIdentifier, load_protocol_configs,
};

const SUPPLEMENTAL: &str = include_str!("../device-config/supplemental.json");

/// An empty supplemental layer, for the control proving the Orbit
/// rebind comes from ache's supplemental entries and nothing else.
const EMPTY_SUPPLEMENTAL: &str =
    "{\"version\":{\"major\":5,\"minor\":57},\"user_configs\":{\"protocols\":{}}}";

/// The pinned configuration's complete output-type census (IoST
/// expansion census §4): these nine, no others.
const OUTPUT_TYPES: [(OutputType, &str); 9] = [
    (OutputType::Vibrate, "vibrate"),
    (OutputType::Rotate, "rotate"),
    (OutputType::Oscillate, "oscillate"),
    (OutputType::Constrict, "constrict"),
    (OutputType::Position, "position"),
    (
        OutputType::HwPositionWithDuration,
        "hw_position_with_duration",
    ),
    (OutputType::Temperature, "temperature"),
    (OutputType::Led, "led"),
    (OutputType::Spray, "spray"),
];

/// The lovedistance family's ten advertised identifiers and the
/// name each must resolve to in the layered manager: the nine
/// embedded bindings undisturbed, ORBIT rebound to the Orbit.
const LOVEDISTANCE_EXPECTATIONS: [(&str, &str); 10] = [
    ("REACH G", "Love Distance Reach G"),
    ("REACH", "Love Distance Reach"),
    ("MAG", "Love Distance Mag"),
    ("SPAN", "Love Distance Span"),
    ("RANGE", "Love Distance Range"),
    ("ORBIT", "Love Distance Orbit"),
    ("JOIN G", "Love Distance Join G"),
    ("LINK", "Love Distance Link"),
    ("GRASP", "Love Distance Grasp"),
    ("RECEIVE", "Love Distance Receive"),
];

fn build(user_config: Option<String>) -> DeviceConfigurationManager {
    load_protocol_configs(&None, &user_config, false)
        .and_then(|mut builder| builder.finish())
        .expect("device configuration must load")
}

fn outputs_of(definition: &ServerDeviceDefinition) -> BTreeSet<String> {
    let mut outputs = BTreeSet::new();
    for feature in definition.features().values() {
        for (output_type, name) in OUTPUT_TYPES {
            if feature.contains_output(output_type) {
                outputs.insert(name.to_owned());
            }
        }
    }
    outputs
}

fn resolve(
    dcm: &DeviceConfigurationManager,
    protocol: &str,
    identifier: &str,
) -> Option<ServerDeviceDefinition> {
    let ident =
        UserDeviceIdentifier::new("00:00:00:00:00:00", protocol, &Some(identifier.to_owned()));
    dcm.device_definition(&ident)
}

/// Check the lovedistance family against the manager. Returns one
/// failure string per failing identifier (empty = the family
/// resolves as expected). Every family member carries exactly one
/// vibrate output — the embedded defaults' feature set, which the
/// supplemental Orbit entry spells out rather than inherits.
fn check(dcm: &DeviceConfigurationManager) -> Vec<String> {
    let expected_outputs: BTreeSet<String> = ["vibrate".to_owned()].into_iter().collect();
    let mut failures = Vec::new();
    for (identifier, name) in LOVEDISTANCE_EXPECTATIONS {
        match resolve(dcm, "lovedistance", identifier) {
            Some(definition)
                if definition.name() == name && outputs_of(&definition) == expected_outputs =>
            {
                if definition.features().len() != 1 {
                    failures.push(format!(
                        "lovedistance/{identifier}: definition {name:?} has {} features, expected exactly the one vibrate feature",
                        definition.features().len()
                    ));
                }
            }
            other => failures.push(format!(
                "lovedistance/{identifier}: resolves to {:?}, expected {name:?} with outputs {expected_outputs:?}",
                other
                    .as_ref()
                    .map(|d| (d.name().clone(), outputs_of(d)))
            )),
        }
    }
    failures
}

#[test]
fn b1_orbit_resolves_by_its_own_name_and_family_is_undisturbed() {
    let dcm = build(Some(SUPPLEMENTAL.to_owned()));
    let failures = check(&dcm);
    assert!(
        failures.is_empty(),
        "lovedistance family failing resolution:\n{}",
        failures.join("\n")
    );
}

#[test]
fn b1_layering_accounting_orbit_replaces_rather_than_adds() {
    let embedded = build(None);
    let empty_layered = build(Some(EMPTY_SUPPLEMENTAL.to_owned()));
    let layered = build(Some(SUPPLEMENTAL.to_owned()));

    // An empty supplemental set changes nothing: same definition
    // count, and ORBIT keeps the embedded (mis)name — the rebind
    // is the supplemental layer's doing alone.
    assert_eq!(
        empty_layered.base_device_definitions().len(),
        embedded.base_device_definitions().len(),
        "an empty supplemental layer must not change the catalogue"
    );
    let embedded_orbit = resolve(&embedded, "lovedistance", "ORBIT")
        .expect("the embedded configuration binds ORBIT");
    assert_eq!(embedded_orbit.name(), "Love Distance Range");

    // The full supplemental layer adds exactly the 30 keys batch 1
    // accounted (29 Vibratissimo + Svakom Echo Neo). The Orbit
    // entry contributes +0: it replaces the existing
    // (lovedistance, ORBIT) key rather than adding a new one.
    assert_eq!(
        layered.base_device_definitions().len() - embedded.base_device_definitions().len(),
        30,
        "supplemental layer must add exactly the accounted 30 definitions"
    );
    assert_eq!(layered.base_device_definitions().len(), 1122);
}

// --- planted control --------------------------------------------------
//
// The checks above are only evidence if they trip. This control
// runs the same `check` against a manager whose ORBIT definition
// was renamed in a scratch copy of the definition map.

#[test]
fn b1_check_catches_a_renamed_orbit_entry() {
    let dcm = build(Some(SUPPLEMENTAL.to_owned()));
    let mut definitions = dcm.base_device_definitions().clone();
    let key = BaseDeviceIdentifier::new_with_identifier("lovedistance", "ORBIT");
    let original = definitions
        .get(&key)
        .expect("Love Distance Orbit must exist before tampering")
        .clone();
    let renamed = ServerDeviceDefinitionBuilder::from_user(&original)
        .name("Love Distance Orbit TAMPERED")
        .finish();
    definitions.insert(key, Arc::new(renamed));
    let tampered =
        DeviceConfigurationManager::new(dcm.base_communication_specifiers().clone(), definitions);
    let failures = check(&tampered);
    assert_eq!(
        failures.len(),
        1,
        "exactly the tampered identifier must fail, got: {failures:?}"
    );
    assert!(
        failures[0].contains("ORBIT"),
        "the failure must name the tampered identifier: {}",
        failures[0]
    );
}
