//! B0 catalogue sweep for ache's embedded Buttplug configuration
//! (ache growth programme, Phase 2 batch 1): every device the IoST
//! expansion census classified B0 — named in the pinned
//! `buttplug_server_device_config` 12.0.1 — must actually resolve in
//! the device configuration manager ache's provider builds, with
//! exactly the outputs the census claims. Coverage by test, not by
//! assumption: the expectation data is the census itself
//! (`tests/fixtures/b0-census.tsv`, 322 rows), and the planted
//! controls below prove the sweep trips when a configuration entry
//! is renamed or the catalogue is empty.
//!
//! The manager here is built exactly as the provider builds it —
//! the crate loader over the embedded configuration with ache's
//! supplemental entries layered on top (`provider_buttplug::
//! device_configuration_manager`, whose own construction is pinned
//! by the step-0 regression test in that module).
//!
//! The census rows are catalogue evidence only: resolution here
//! grants nothing. A device is driven only when a provider
//! enumerates it at runtime and the `decide()` gate plans against
//! its reported capabilities.

use std::collections::BTreeSet;
use std::sync::Arc;

use buttplug_core::message::OutputType;
use buttplug_server_device_config::{
    BaseDeviceIdentifier, DeviceConfigurationManager, DeviceConfigurationManagerBuilder,
    ServerDeviceDefinition, ServerDeviceDefinitionBuilder, UserDeviceIdentifier,
    load_protocol_configs,
};

const SUPPLEMENTAL: &str = include_str!("../device-config/supplemental.json");
const CENSUS: &str = include_str!("fixtures/b0-census.tsv");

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

#[derive(Debug)]
struct Row {
    row: u32,
    brand: String,
    device: String,
    protocol: String,
    mode: String,
    name: String,
    outputs: BTreeSet<String>,
    identifiers: Vec<String>,
    shadow_identifier: String,
    shadow_name: String,
    shadow_outputs: BTreeSet<String>,
}

fn parse_outputs(field: &str) -> BTreeSet<String> {
    field
        .split(',')
        .filter(|part| !part.is_empty())
        .map(str::to_owned)
        .collect()
}

fn parse_census() -> Vec<Row> {
    CENSUS
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| {
            let fields: Vec<&str> = line.split('\t').collect();
            assert_eq!(fields.len(), 11, "census row must have 11 fields: {line}");
            Row {
                row: fields[0].parse().expect("census row number"),
                brand: fields[1].to_owned(),
                device: fields[2].to_owned(),
                protocol: fields[3].to_owned(),
                mode: fields[4].to_owned(),
                name: fields[5].to_owned(),
                outputs: parse_outputs(fields[6]),
                identifiers: fields[7]
                    .split(';')
                    .filter(|part| !part.is_empty())
                    .map(str::to_owned)
                    .collect(),
                shadow_identifier: fields[8].to_owned(),
                shadow_name: fields[9].to_owned(),
                shadow_outputs: parse_outputs(fields[10]),
            }
        })
        .collect()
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

/// Build the manager the provider's way: embedded configuration
/// plus ache's supplemental layer, through the crate loader.
fn build_provider_dcm() -> DeviceConfigurationManager {
    load_protocol_configs(&None, &Some(SUPPLEMENTAL.to_owned()), false)
        .and_then(|mut builder| builder.finish())
        .expect("device configuration must load")
}

fn resolve(
    dcm: &DeviceConfigurationManager,
    protocol: &str,
    identifier: &Option<String>,
) -> Option<ServerDeviceDefinition> {
    let ident = UserDeviceIdentifier::new("00:00:00:00:00:00", protocol, identifier);
    dcm.device_definition(&ident)
}

/// Check every census row against the manager. Returns one failure
/// string per failing row (empty = the population resolves as
/// censused). Each row contributes at most one failure, so counts
/// reconcile against the census exactly.
fn check(dcm: &DeviceConfigurationManager, rows: &[Row]) -> Vec<String> {
    let mut failures = Vec::new();
    for row in rows {
        let label = format!(
            "row {} ({} {}, protocol {})",
            row.row, row.brand, row.device, row.protocol
        );
        match row.mode.as_str() {
            "named" => {
                let entries: Vec<&ServerDeviceDefinition> = dcm
                    .base_device_definitions()
                    .iter()
                    .filter(|(ident, definition)| {
                        *ident.protocol() == row.protocol && definition.name() == &row.name
                    })
                    .map(|(_, definition)| definition.as_ref())
                    .collect();
                if entries.is_empty() {
                    failures.push(format!("{label}: no base definition named {:?}", row.name));
                    continue;
                }
                if let Some(definition) = entries
                    .iter()
                    .find(|definition| outputs_of(definition) != row.outputs)
                {
                    failures.push(format!(
                        "{label}: definition {:?} has outputs {:?}, census claims {:?}",
                        row.name,
                        outputs_of(definition),
                        row.outputs
                    ));
                    continue;
                }
                // The runtime resolution path (what the embedded
                // server calls when a device connects) must land on
                // the same definition for every censused identifier.
                for identifier in &row.identifiers {
                    match resolve(dcm, &row.protocol, &Some(identifier.clone())) {
                        Some(definition)
                            if definition.name() == &row.name
                                && outputs_of(&definition) == row.outputs => {}
                        other => {
                            failures.push(format!(
                                "{label}: identifier {identifier} resolves to {:?}, expected {:?} with outputs {:?}",
                                other.as_ref().map(|d| (d.name().clone(), outputs_of(d))),
                                row.name,
                                row.outputs
                            ));
                            break;
                        }
                    }
                }
            }
            "defaults" => {
                let key = BaseDeviceIdentifier::new_default(&row.protocol);
                match dcm.base_device_definitions().get(&key) {
                    Some(definition)
                        if definition.name() == &row.name
                            && outputs_of(definition) == row.outputs => {}
                    other => {
                        failures.push(format!(
                            "{label}: protocol default is {:?}, expected {:?} with outputs {:?}",
                            other.map(|d| (d.name().clone(), outputs_of(d))),
                            row.name,
                            row.outputs
                        ));
                        continue;
                    }
                }
                match resolve(dcm, &row.protocol, &None) {
                    Some(definition)
                        if definition.name() == &row.name
                            && outputs_of(&definition) == row.outputs => {}
                    other => {
                        failures.push(format!(
                            "{label}: default resolution yields {:?}, expected {:?}",
                            other.as_ref().map(|d| d.name().clone()),
                            row.name
                        ));
                    }
                }
            }
            "shadowed" => {
                // The census names this entry in the pinned config
                // file, but an identifier collision shadows it in
                // the manager: the claimed name must NOT resolve,
                // and the colliding identifier must land on the
                // shadowing definition. (IoST census row 152; see
                // the batch record for the reclassification.)
                let resolves = dcm
                    .base_device_definitions()
                    .values()
                    .any(|definition| definition.name() == &row.name);
                if resolves {
                    failures.push(format!(
                        "{label}: {:?} unexpectedly resolves; it is censused as shadowed by {:?}",
                        row.name, row.shadow_name
                    ));
                    continue;
                }
                match resolve(dcm, &row.protocol, &Some(row.shadow_identifier.clone())) {
                    Some(definition)
                        if definition.name() == &row.shadow_name
                            && outputs_of(&definition) == row.shadow_outputs => {}
                    other => {
                        failures.push(format!(
                            "{label}: colliding identifier {:?} resolves to {:?}, expected the shadowing {:?}",
                            row.shadow_identifier,
                            other.as_ref().map(|d| (d.name().clone(), outputs_of(d))),
                            row.shadow_name
                        ));
                    }
                }
            }
            other => failures.push(format!("{label}: unknown census mode {other:?}")),
        }
    }
    failures
}

#[test]
fn b0_census_population_resolves_in_the_provider_configuration() {
    let rows = parse_census();
    assert_eq!(rows.len(), 322, "the census B0 population is 322 rows");
    let dcm = build_provider_dcm();
    // The step-0 evidence standard: the provider's construction
    // carries the whole embedded catalogue (1,092 definitions) plus
    // exactly the supplemental layer (+30).
    assert_eq!(
        dcm.base_device_definitions().len(),
        1122,
        "provider configuration must carry the embedded catalogue plus the supplemental layer"
    );
    let failures = check(&dcm, &rows);
    assert!(
        failures.is_empty(),
        "B0 census rows failing resolution:\n{}",
        failures.join("\n")
    );
}

#[test]
fn lovense_delta_definitions_resolve_named_with_their_modelled_outputs() {
    // Phase 2 batch 1, Lovense delta (DESIGN §6 step 1): the two
    // Lovense models the census found missing from ache's catalogue
    // are named in the pinned lovense.yml — Hush (identifier Z) and
    // Tenera (identifier Q) — each inheriting the protocol defaults
    // (vibrate). Solace Pro's BLE definition, the one unverified
    // cell in the existing catalogue's route matrix, is verified
    // here too: named (identifier BA), oscillate plus the unmapped
    // hw_position_with_duration output.
    let dcm = build_provider_dcm();
    for (identifier, name, outputs) in [
        ("Z", "Lovense Hush", vec!["vibrate"]),
        ("Q", "Lovense Tenera", vec!["vibrate"]),
        (
            "BA",
            "Lovense Solace Pro",
            vec!["hw_position_with_duration", "oscillate"],
        ),
    ] {
        let definition = resolve(&dcm, "lovense", &Some(identifier.to_owned()))
            .unwrap_or_else(|| panic!("lovense/{identifier} must resolve"));
        assert_eq!(definition.name(), name);
        assert_eq!(
            outputs_of(&definition),
            outputs
                .into_iter()
                .map(str::to_owned)
                .collect::<BTreeSet<_>>()
        );
    }
}

// --- planted controls -------------------------------------------------
//
// The sweep above is only evidence if it trips. Both controls run
// the same `check` against a sabotaged manager, in-session.

#[test]
fn b0_sweep_catches_a_renamed_config_entry() {
    let rows = parse_census();
    let dcm = build_provider_dcm();
    // Rename one entry in a scratch copy of the definition map:
    // JoyHub RoseBUD (census row 95) under a tampered name.
    let mut definitions = dcm.base_device_definitions().clone();
    let key = BaseDeviceIdentifier::new_with_identifier("joyhub", "J-ROSEBUD");
    let original = definitions
        .get(&key)
        .expect("JoyHub RoseBUD must exist before tampering")
        .clone();
    let renamed = ServerDeviceDefinitionBuilder::from_user(&original)
        .name("JoyHub RoseBUD TAMPERED")
        .finish();
    definitions.insert(key, Arc::new(renamed));
    let tampered =
        DeviceConfigurationManager::new(dcm.base_communication_specifiers().clone(), definitions);
    let failures = check(&tampered, &rows);
    assert_eq!(
        failures.len(),
        1,
        "exactly the tampered row must fail, got: {failures:?}"
    );
    assert!(
        failures[0].contains("row 95") && failures[0].contains("RoseBUD"),
        "the failure must name the tampered row: {}",
        failures[0]
    );
}

#[test]
fn b0_sweep_catches_the_empty_catalogue() {
    // The pre-cure construction (builder default) yields an empty
    // manager; every census row must fail against it — the sweep
    // cannot pass vacuously.
    let rows = parse_census();
    let empty = DeviceConfigurationManagerBuilder::default()
        .finish()
        .expect("empty manager must build");
    assert_eq!(empty.base_device_definitions().len(), 0);
    let failures = check(&empty, &rows);
    assert_eq!(
        failures.len(),
        rows.len(),
        "every census row must fail against the empty catalogue"
    );
}
