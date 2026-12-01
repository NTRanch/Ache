// origin_lane: ntranch; content_label: nsfw
//! B2 catalogue evidence for ache's Fredorch vocabulary mapping
//! (ache growth programme, Phase 2 batch 3a): the IoST expansion
//! census's two B2 rows — Fredorch F19APP (row 22) and F21S
//! (row 23) — generic-match the `fredorch` protocol, whose pinned
//! defaults expose exactly one output, `hw_position_with_duration`,
//! which ache's `OUTPUTS` table deliberately leaves unmapped
//! (position is not a strength). The mapping that drives them is a
//! named `ACTION_BINDINGS` alias in code — Thrusting on the config
//! identity "Fredorch Device", executed as a bounded stroke
//! program at the device's own native speeds — landed ahead of
//! this programme's batch structure (commit `16735d4`) and given
//! its design act in PHASE-2-BATCH3A-RECORD.md. What that landing
//! never had is catalogue evidence at the configuration layer:
//! proof that the definition the binding keys on actually resolves
//! in the device configuration manager ache's provider builds,
//! with exactly the censused shape. That is this file.
//!
//! The binding is keyed on the config identity, so the identity is
//! the load-bearing fact: the `fredorch` protocol carries no named
//! configurations at all in the pinned file, only defaults named
//! "Fredorch Device" (one feature; `hw_position_with_duration`
//! value steps 0..=15, durations 0..=100000 ms; BLE specifier
//! `YXlinksSPP` on service ffb0 — read firsthand from
//! `fredorch.yml` in buttplug_server_device_config 12.0.1). Both
//! census rows ride those defaults, so both take the binding the
//! moment a provider enumerates them; no supplemental entry is
//! involved, and the layering accounting below proves none is.
//!
//! Resolution here grants nothing, as everywhere in this
//! programme: a device is driven only when a provider enumerates
//! it at runtime and the `decide()` gate plans against its
//! reported capabilities. The unit- and gate-level evidence for
//! the binding itself (publishes Thrusting only, the reported
//! step count travels with the alias, over-ceiling refusal, raw
//! position refused by name, out-of-scope position devices gain
//! nothing) lives in `provider.rs`'s `for_her_tests` and
//! `provider_buttplug.rs`'s `stroke_tests`; this file pins the
//! configuration layer underneath them.

use std::collections::BTreeSet;
use std::sync::Arc;

use buttplug_core::message::OutputType;
use buttplug_server_device_config::{
    BaseDeviceIdentifier, DeviceConfigurationManager, ServerDeviceDefinition,
    ServerDeviceDefinitionBuilder, ServerDeviceFeature, ServerDeviceFeatureOutput,
    UserDeviceIdentifier, load_protocol_configs,
};

const SUPPLEMENTAL: &str = include_str!("../device-config/supplemental.json");

/// An empty supplemental layer, for the accounting control proving
/// the Fredorch definition is embedded, not supplemental.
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

/// The identity the Thrusting binding keys on: the `fredorch`
/// protocol defaults' name in the pinned configuration.
const FREDORCH_NAME: &str = "Fredorch Device";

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

/// The fredorch protocol default definition, if the manager
/// carries one.
fn fredorch_default(dcm: &DeviceConfigurationManager) -> Option<ServerDeviceDefinition> {
    dcm.base_device_definitions()
        .get(&BaseDeviceIdentifier::new_default("fredorch"))
        .map(|definition| (**definition).clone())
}

/// A comparable signature of the Fredorch default definition: the
/// facts the binding and the census rely on.
#[derive(Debug, PartialEq, Eq)]
struct FredorchSignature {
    name: String,
    features: usize,
    outputs: BTreeSet<String>,
    value_steps: (i32, i32),
    duration_steps: (i32, i32),
}

fn signature(definition: &ServerDeviceDefinition) -> FredorchSignature {
    let mut value_steps = (0, 0);
    let mut duration_steps = (0, 0);
    for feature in definition.features().values() {
        if let Some(ServerDeviceFeatureOutput::HwPositionWithDuration(properties)) =
            feature.get_output(OutputType::HwPositionWithDuration)
        {
            let value = properties.value.step_limit();
            value_steps = (value.start(), value.end());
            let duration = properties.duration.step_limit();
            duration_steps = (duration.start(), duration.end());
        }
    }
    FredorchSignature {
        name: definition.name().clone(),
        features: definition.features().len(),
        outputs: outputs_of(definition),
        value_steps,
        duration_steps,
    }
}

/// Check the fredorch defaults against the manager. Returns one
/// failure string per failing fact (empty = the defaults resolve
/// as censused).
fn check(dcm: &DeviceConfigurationManager) -> Vec<String> {
    let mut failures = Vec::new();
    let expected_outputs: BTreeSet<String> = ["hw_position_with_duration".to_owned()]
        .into_iter()
        .collect();
    match fredorch_default(dcm) {
        Some(definition) => {
            let FredorchSignature {
                name,
                features,
                outputs,
                value_steps,
                duration_steps,
            } = signature(&definition);
            if name != FREDORCH_NAME {
                failures.push(format!(
                    "fredorch default is named {name:?}, expected {FREDORCH_NAME:?} — \
                     the Thrusting binding keys on that config identity"
                ));
            }
            if features != 1 {
                failures.push(format!(
                    "fredorch default has {features} features, expected exactly the one \
                     hw_position_with_duration feature"
                ));
            }
            if outputs != expected_outputs {
                failures.push(format!(
                    "fredorch default has outputs {outputs:?}, expected {expected_outputs:?}"
                ));
            }
            if value_steps != (0, 15) {
                failures.push(format!(
                    "fredorch hw_position_with_duration value steps are {value_steps:?}, \
                     expected (0, 15) as pinned in fredorch.yml"
                ));
            }
            if duration_steps != (0, 100_000) {
                failures.push(format!(
                    "fredorch hw_position_with_duration durations are {duration_steps:?}, \
                     expected (0, 100000) ms as pinned in fredorch.yml"
                ));
            }
        }
        None => failures.push(
            "no fredorch protocol default definition in the manager — both census B2 \
             rows generic-match it, so the binding would have no identity to key on"
                .to_owned(),
        ),
    }
    // The runtime resolution path (what the embedded server calls
    // when a device matches the protocol but no named
    // configuration) must land on the same definition.
    let ident = UserDeviceIdentifier::new("00:00:00:00:00:00", "fredorch", &None);
    match dcm.device_definition(&ident) {
        Some(definition)
            if definition.name() == FREDORCH_NAME
                && outputs_of(&definition) == expected_outputs => {}
        other => failures.push(format!(
            "fredorch default resolution yields {:?}, expected {FREDORCH_NAME:?} with \
             outputs {expected_outputs:?}",
            other.as_ref().map(|d| (d.name().clone(), outputs_of(d)))
        )),
    }
    failures
}

#[test]
fn b2_fredorch_defaults_resolve_with_only_the_position_output() {
    let dcm = build(Some(SUPPLEMENTAL.to_owned()));
    let failures = check(&dcm);
    assert!(
        failures.is_empty(),
        "fredorch defaults failing resolution:\n{}",
        failures.join("\n")
    );
}

#[test]
fn b2_layering_accounting_fredorch_is_embedded_not_supplemental() {
    let embedded = build(None);
    let empty_layered = build(Some(EMPTY_SUPPLEMENTAL.to_owned()));
    let layered = build(Some(SUPPLEMENTAL.to_owned()));

    // The mapping adds no configuration: the Fredorch default is
    // the embedded file's own, byte-identical in signature under
    // no layer, an empty layer, and the full supplemental layer —
    // the binding that drives it is code (ACTION_BINDINGS), not
    // config.
    let expected = signature(&fredorch_default(&embedded).expect("embedded fredorch default"));
    for (label, dcm) in [("empty layer", &empty_layered), ("full layer", &layered)] {
        let definition = fredorch_default(dcm).expect("layered fredorch default");
        assert_eq!(
            signature(&definition),
            expected,
            "fredorch default must be undisturbed under the {label}"
        );
    }

    // The programme's accounting is unchanged by this batch: the
    // supplemental layer still adds exactly batch 1's 30 and the
    // layered total is still 1,122.
    assert_eq!(
        layered.base_device_definitions().len() - embedded.base_device_definitions().len(),
        30,
        "supplemental layer must add exactly the accounted 30 definitions"
    );
    assert_eq!(layered.base_device_definitions().len(), 1122);
}

// --- planted controls -------------------------------------------------
//
// The checks above are only evidence if they trip. Both controls
// run the same `check` against a scratch copy of the definition
// map, in the b1 catalogue's shape.

/// Rebuild a manager from `dcm` with the fredorch default
/// definition replaced by `tampered`.
fn with_tampered_default(
    dcm: &DeviceConfigurationManager,
    tampered: ServerDeviceDefinition,
) -> DeviceConfigurationManager {
    let mut definitions = dcm.base_device_definitions().clone();
    definitions.insert(
        BaseDeviceIdentifier::new_default("fredorch"),
        Arc::new(tampered),
    );
    DeviceConfigurationManager::new(dcm.base_communication_specifiers().clone(), definitions)
}

#[test]
fn b2_check_catches_a_renamed_fredorch_default() {
    // The mis-mapping control: the binding keys on the config
    // identity "Fredorch Device", so if a future configuration
    // release renamed the defaults, the binding would silently
    // stop publishing Thrusting. This control proves the check
    // trips on exactly that.
    let dcm = build(Some(SUPPLEMENTAL.to_owned()));
    let original = fredorch_default(&dcm).expect("Fredorch Device must exist before tampering");
    let renamed = ServerDeviceDefinitionBuilder::from_user(&original)
        .name("Fredorch Device TAMPERED")
        .finish();
    let tampered = with_tampered_default(&dcm, renamed);
    let failures = check(&tampered);
    assert_eq!(
        failures.len(),
        2,
        "the rename must fail both the definition check and the resolution check, \
         got: {failures:?}"
    );
    assert!(
        failures.iter().all(|failure| failure.contains("fredorch")),
        "every failure must name the fredorch default: {failures:?}"
    );
}

#[test]
fn b2_check_catches_a_widened_fredorch_default() {
    // A configuration change that widened the device — here, a
    // second feature carrying a vibrate output, borrowed from the
    // Lovense defaults — would change what enumeration reports
    // for both census rows. The check must trip on the shape, not
    // just the name.
    let dcm = build(Some(SUPPLEMENTAL.to_owned()));
    let original = fredorch_default(&dcm).expect("Fredorch Device must exist before tampering");
    let lovense_default = dcm
        .base_device_definitions()
        .get(&BaseDeviceIdentifier::new_default("lovense"))
        .expect("lovense defaults")
        .clone();
    let borrowed = lovense_default
        .features()
        .values()
        .find(|feature| feature.contains_output(OutputType::Vibrate))
        .expect("lovense defaults carry a vibrate feature");
    // Definition features are keyed by index and both source
    // features sit at index 0, so the borrowed feature is
    // re-indexed to 1 — otherwise it would replace the Fredorch
    // feature instead of widening the definition.
    let vibrate_feature = ServerDeviceFeature::new(
        1,
        borrowed.description.clone(),
        borrowed.id(),
        borrowed.base_id,
        borrowed.alt_protocol_index,
        borrowed.output.clone(),
        borrowed.input.clone(),
    );
    let widened = ServerDeviceDefinitionBuilder::from_user(&original)
        .add_feature(&vibrate_feature)
        .finish();
    assert_eq!(
        outputs_of(&widened),
        ["hw_position_with_duration".to_owned(), "vibrate".to_owned()]
            .into_iter()
            .collect::<BTreeSet<String>>(),
        "the tampered definition must actually be widened before the control means anything"
    );
    let tampered = with_tampered_default(&dcm, widened);
    let failures = check(&tampered);
    assert!(
        !failures.is_empty(),
        "the widened fredorch default must fail the check"
    );
    assert!(
        failures.iter().all(|failure| failure.contains("fredorch")),
        "every failure must name the fredorch default: {failures:?}"
    );
}
