// origin_lane: ntranch; content_label: nsfw
//! Class P catalogue evidence for the Folove family (ache growth
//! programme, Phase 2 batch 3 follow-on): the IoST expansion
//! census's six Class P rows — Folove Lipstick Bullet (row 16),
//! Magic Wearable Vibrator (17), Smart Mini Massager (18), Super
//! Bullet (19), Telescopic Wearable Massager (20) and Wearable
//! Butterfly (21) — were classified P on the note that no Folove
//! protocol exists in the pinned configuration. The Class P
//! assessment (CLASS-P-ASSESSMENT.md in the growth programme tree)
//! found the mechanism the census did not credit: Folove devices
//! speak an unauthorized clone of the Lovense protocol
//! (Buttplug.io's own device note, carried on every IoST-derived
//! Folove listing), upstream identifies them by BLE manufacturer
//! data (company 0x026c, data prefix [0xff, 0x21]), and the pinned
//! `buttplug_server_device_config` 12.0.1 already carries that
//! exact specifier under the lovense protocol
//! (`lovense.yml:606-610`: company 620, data [255, 33]). This file
//! is the assessment's section-6 step-1 fixture: the
//! protocol-level proof, in the provider-built device configuration
//! manager, that the specifier resolves a Folove-family
//! advertisement to the lovense protocol and its generic
//! defaults.
//!
//! The match exercised here is the embedded server's own: the
//! btleplug hardware connector turns a discovered peripheral into
//! a specifier with `BluetoothLESpecifier::new_from_device`, and
//! the server's specializer search keeps a protocol when its
//! configured specifier vector contains that device specifier
//! (equality on `ProtocolCommunicationSpecifier`). The fixture
//! builds the advertisement exactly that way and applies exactly
//! that rule over the manager's base and user specifier maps.
//! The synthetic advertisement carries a name no configured
//! lovense name pattern matches and no advertised services, so
//! the manufacturer-data specifier is the only path by which it
//! can resolve to lovense; the evidenced facts are the company
//! and the two-byte prefix (the config's match is prefix /
//! subsequence based), and the payload tail beyond the prefix is
//! arbitrary filler, as upstream describes the real array as "a
//! pretty long array" without publishing its tail.
//!
//! What a matched device receives is the lovense protocol
//! defaults — the generic "Lovense Device": vibrate 0..=20 plus a
//! battery input. That is the whole support claim: family-level
//! generic (B3-grade), the same ride six actual Lovense rows
//! already use. Per-model named support is NOT claimed —
//! supplemental lovense configurations key on the post-query
//! type identifier, which for each Folove model is known only
//! from hardware (the Owner-gated rung). The generic definition
//! also does not expose the oscillate output the hardware of
//! rows 20/21 evidences; that reduction is asserted here at the
//! configuration layer (no oscillate in the defaults) and
//! recorded as data on the Folove device records in the census,
//! deliberately not keyed to the shared Lovense generic identity
//! in `reductions_json`, where it would misreport genuine
//! Lovense generics.
//!
//! Resolution here grants nothing, as everywhere in this
//! programme: a device is driven only when a provider enumerates
//! it at runtime and the `decide()` gate plans against its
//! reported capabilities. Live enumeration of a physical Folove
//! device is the Owner-gated hardware rung and is not run here.

use std::collections::{BTreeSet, HashMap};

use buttplug_core::message::{InputType, OutputType};
use buttplug_server_device_config::{
    BluetoothLEManufacturerData, BluetoothLESpecifier, DeviceConfigurationManager,
    ProtocolCommunicationSpecifier, UserDeviceIdentifier, load_protocol_configs,
};

const SUPPLEMENTAL: &str = include_str!("../device-config/supplemental.json");

/// The Folove family BLE signature in the pinned lovense
/// specifier: Bluetooth company identifier 620 (0x026c) and the
/// two-byte manufacturer-data prefix [255, 33] ([0xff, 0x21]).
const FOLOVE_COMPANY: u16 = 620;
const FOLOVE_PREFIX: [u8; 2] = [255, 33];

/// Build the manager the provider's way: embedded configuration
/// plus ache's supplemental layer, through the crate loader
/// (`provider_buttplug::device_configuration_manager`).
fn build_provider_dcm() -> DeviceConfigurationManager {
    load_protocol_configs(&None, &Some(SUPPLEMENTAL.to_owned()), false)
        .and_then(|mut builder| builder.finish())
        .expect("device configuration must load")
}

/// A synthetic BLE advertisement as the btleplug hardware
/// manager presents it — name, manufacturer data, advertised
/// services — turned into a specifier by the crate's own
/// constructor, the same object the embedded server matches.
fn advertisement(
    name: &str,
    manufacturer_data: &[(u16, Vec<u8>)],
) -> ProtocolCommunicationSpecifier {
    let data: HashMap<u16, Vec<u8>> = manufacturer_data.iter().cloned().collect();
    ProtocolCommunicationSpecifier::BluetoothLE(BluetoothLESpecifier::new_from_device(
        name,
        &data,
        &[],
    ))
}

/// The Folove-family advertisement: the evidenced company and
/// prefix, an arbitrary tail (upstream: "a pretty long array"),
/// and a name no lovense name pattern claims, so manufacturer
/// data is the only route to a lovense match.
fn folove_advertisement() -> ProtocolCommunicationSpecifier {
    let mut payload = FOLOVE_PREFIX.to_vec();
    payload.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, 0]);
    advertisement("FOLOVE", &[(FOLOVE_COMPANY, payload)])
}

/// The protocols whose configured specifiers match this
/// advertisement, under the server's own match rule (a protocol
/// is kept when its specifier vector contains the device
/// specifier), over the manager's base and user specifier maps.
fn matching_protocols(
    dcm: &DeviceConfigurationManager,
    device: &ProtocolCommunicationSpecifier,
) -> BTreeSet<String> {
    let mut matched = BTreeSet::new();
    for (protocol, specifiers) in dcm.base_communication_specifiers() {
        if specifiers.contains(device) {
            matched.insert(protocol.clone());
        }
    }
    for entry in dcm.user_communication_specifiers().iter() {
        if entry.value().contains(device) {
            matched.insert(entry.key().clone());
        }
    }
    matched
}

/// The configured lovense BLE specifier carrying the Folove
/// manufacturer-data signature, if the manager carries one.
fn lovense_folove_specifier(dcm: &DeviceConfigurationManager) -> Option<BluetoothLESpecifier> {
    let specifiers = dcm.base_communication_specifiers().get("lovense")?;
    specifiers.iter().find_map(|specifier| match specifier {
        ProtocolCommunicationSpecifier::BluetoothLE(btle) => btle
            .manufacturer_data()
            .iter()
            .any(|data| {
                *data.company() == FOLOVE_COMPANY
                    && data.data().as_deref() == Some(FOLOVE_PREFIX.as_slice())
            })
            .then(|| btle.clone()),
        _ => None,
    })
}

#[test]
fn folove_advertisement_resolves_to_lovense_generic_defaults() {
    let dcm = build_provider_dcm();
    let device = folove_advertisement();

    // The pinned configuration carries the Folove signature
    // under lovense, and that specifier is the one the
    // advertisement matches (attribution, not just membership).
    let carrier = lovense_folove_specifier(&dcm)
        .expect("the pinned lovense specifier must carry the Folove signature");
    assert_eq!(
        ProtocolCommunicationSpecifier::BluetoothLE(carrier),
        device,
        "the Folove advertisement must match the lovense specifier carrying its signature"
    );
    assert!(
        matching_protocols(&dcm, &device).contains("lovense"),
        "a Folove-family advertisement must resolve to the lovense protocol"
    );

    // What resolution yields, with no post-query identifier (the
    // generic case): the protocol defaults — "Lovense Device",
    // vibrate 0..=20 on one feature, a battery input, and no
    // oscillate (the rows 20/21 reduction, at this layer).
    let definition = dcm
        .device_definition(&UserDeviceIdentifier::new(
            "00:00:00:00:00:00",
            "lovense",
            &None,
        ))
        .expect("lovense protocol defaults must resolve");
    assert_eq!(definition.name(), "Lovense Device");
    let vibrate_steps: Vec<u32> = definition
        .features()
        .values()
        .filter_map(|feature| feature.get_output(OutputType::Vibrate))
        .filter_map(|output| output.as_value_properties())
        .map(|properties| properties.value.step_count())
        .collect();
    assert_eq!(vibrate_steps, vec![20]);
    assert!(
        definition
            .features()
            .values()
            .any(|feature| feature.contains_input(InputType::Battery)),
        "the generic definition must carry the battery input"
    );
    assert!(
        definition
            .features()
            .values()
            .all(|feature| !feature.contains_output(OutputType::Oscillate)),
        "the generic definition must not expose oscillate"
    );
}

#[test]
fn mutated_and_unrelated_advertisements_do_not_resolve_to_lovense() {
    let dcm = build_provider_dcm();

    // Planted control: one prefix byte mutated — the signature
    // no longer matches, and nothing else about the
    // advertisement can carry it to lovense.
    let mut mutated_payload = FOLOVE_PREFIX.to_vec();
    mutated_payload[1] = 34;
    mutated_payload.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, 0]);
    let mutated = advertisement("FOLOVE", &[(FOLOVE_COMPANY, mutated_payload)]);
    assert!(
        !matching_protocols(&dcm, &mutated).contains("lovense"),
        "a mutated-prefix advertisement must not resolve to lovense"
    );

    // Planted control: the right prefix under the wrong company.
    let mut payload = FOLOVE_PREFIX.to_vec();
    payload.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, 0]);
    let wrong_company = advertisement("FOLOVE", &[(FOLOVE_COMPANY + 1, payload)]);
    assert!(
        !matching_protocols(&dcm, &wrong_company).contains("lovense"),
        "the Folove prefix under another company must not resolve to lovense"
    );

    // Planted control: a wholly unrelated advertisement.
    let unrelated = advertisement("Some Other Toy", &[(0x004c, vec![1, 2, 3])]);
    assert!(
        !matching_protocols(&dcm, &unrelated).contains("lovense"),
        "an unrelated advertisement must not resolve to lovense"
    );
}

#[test]
fn genuine_lovense_advertisement_still_resolves_as_before() {
    let dcm = build_provider_dcm();
    // The classic path: a Lovense name-pattern advertisement with
    // no manufacturer data at all resolves to lovense by name, as
    // it did before this family was credited.
    let genuine = advertisement("LVS-Edge", &[]);
    assert!(
        matching_protocols(&dcm, &genuine).contains("lovense"),
        "a genuine Lovense advertisement must still resolve to lovense"
    );
}

#[test]
fn check_catches_a_mutated_config_signature() {
    // Planted control on the check itself, in the batch 1/2
    // shape: the same match run against a manager whose lovense
    // specifier carries a mutated signature byte finds nothing —
    // the fixture's positive result rides on the pinned bytes,
    // not on a matcher that accepts everything.
    let dcm = build_provider_dcm();
    let carrier = lovense_folove_specifier(&dcm)
        .expect("the pinned lovense specifier must carry the Folove signature");
    let mutated_specifier = BluetoothLESpecifier::new(
        carrier.names().clone(),
        vec![BluetoothLEManufacturerData::new(
            FOLOVE_COMPANY,
            &Some(vec![255, 34]),
        )],
        carrier.advertised_services().clone(),
        carrier.services().clone(),
    );
    let mut base_specifiers = HashMap::new();
    base_specifiers.insert(
        "lovense".to_owned(),
        vec![ProtocolCommunicationSpecifier::BluetoothLE(
            mutated_specifier,
        )],
    );
    let mutated_dcm = DeviceConfigurationManager::new(base_specifiers, HashMap::new());
    assert!(
        !matching_protocols(&mutated_dcm, &folove_advertisement()).contains("lovense"),
        "a manager with a mutated signature must not resolve the Folove advertisement"
    );
}
