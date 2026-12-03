//! `ache-ble-enrol` — the operator surface for generic-BLE
//! enrolment: run the enrolment wizard (DESIGN.md §2) against
//! the simulator fleet, or report the real-backend posture.
//!
//! ```text
//! ache-ble-enrol --store DIR --simulate PERSONA [--address ADDR]
//! ache-ble-enrol --real
//! ```
//!
//! PERSONA is one of: uart, single-write, no-stop, drop, multi,
//! multi-full, write-only, excluded, combined-both,
//! combined-vibrate. The scripted operator attests truthfully
//! from the simulator's ground truth (combined-* use the A1
//! per-channel combined attestation). The frozen profile lands
//! in --store; the session outcome prints as JSON.
//!
//! `--real` reports this build's real-BLE posture honestly: no
//! BLE backend is compiled in yet (the T6 hardware tranche), so
//! the scan refuses by name and the exit status is 2. Enrolment
//! against real units begins when that backend lands.

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::{Arc, Mutex};

use ache::ble_enrol::{EnrolmentGate, Wizard};
use ache::ble_sim::{
    AddressKind, CombinedScope, LoopbackTransport, OperatorMode, Persona, Radio, ScriptedOperator,
};
use ache::ble_transport::BleTransport;
use serde_json::json;

fn persona(name: &str) -> Option<(Persona, OperatorMode)> {
    match name {
        "uart" => Some((Persona::uart_ascii(), OperatorMode::Truthful)),
        "single-write" => Some((Persona::single_write(), OperatorMode::Truthful)),
        "no-stop" => Some((Persona::no_stop(), OperatorMode::Truthful)),
        "drop" => Some((Persona::drop(5), OperatorMode::Truthful)),
        "multi" => Some((Persona::multi(false), OperatorMode::Truthful)),
        "multi-full" => Some((Persona::multi(true), OperatorMode::Truthful)),
        "write-only" => Some((Persona::write_only(), OperatorMode::Truthful)),
        "excluded" => Some((Persona::excluded_only(), OperatorMode::Truthful)),
        "combined-both" => Some((
            Persona::combined_stop(CombinedScope::Both),
            OperatorMode::TruthfulCombined,
        )),
        "combined-vibrate" => Some((
            Persona::combined_stop(CombinedScope::Vibrate),
            OperatorMode::TruthfulCombined,
        )),
        _ => None,
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut store: Option<PathBuf> = None;
    let mut simulate: Option<String> = None;
    let mut address = "C0:00:00:00:00:11".to_string();
    let mut real = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--store" => {
                i += 1;
                store = args.get(i).map(PathBuf::from);
            }
            "--simulate" => {
                i += 1;
                simulate = args.get(i).cloned();
            }
            "--address" => {
                i += 1;
                if let Some(value) = args.get(i) {
                    address = value.clone();
                }
            }
            "--real" => real = true,
            other => {
                eprintln!("ache-ble-enrol: unknown argument {other:?}");
                return ExitCode::from(2);
            }
        }
        i += 1;
    }

    if real {
        let transport = ache::ble_transport::UnavailableTransport;
        return match transport.scan() {
            Ok(_) => {
                eprintln!("ache-ble-enrol: unexpected scan success");
                ExitCode::from(2)
            }
            Err(error) => {
                eprintln!("ache-ble-enrol: {}", error.message);
                ExitCode::from(2)
            }
        };
    }

    let (Some(store), Some(name)) = (store, simulate) else {
        eprintln!("usage: ache-ble-enrol --store DIR --simulate PERSONA [--address ADDR] | --real");
        return ExitCode::from(2);
    };
    let Some((persona, mode)) = persona(&name) else {
        eprintln!("ache-ble-enrol: unknown persona {name:?}");
        return ExitCode::from(2);
    };
    let radio = Arc::new(Mutex::new(Radio::new()));
    let slot = radio
        .lock()
        .unwrap()
        .add(persona, AddressKind::Static, &address);
    let mut world = std::collections::HashMap::new();
    world.insert(address.clone(), slot);
    let operator = ScriptedOperator::new(radio.clone(), world, mode).with_target(&address);
    let transport: Arc<dyn BleTransport> = Arc::new(LoopbackTransport::new(radio));
    let mut wizard = Wizard::new(
        transport,
        EnrolmentGate::new(),
        Box::new(operator),
        &store,
        Vec::new(),
    );
    let record = wizard.run();
    println!(
        "{}",
        serde_json::to_string_pretty(&json!({
            "outcome": record["outcome"],
            "transcript_writes": wizard.transcript.len(),
        }))
        .unwrap()
    );
    if record["outcome"]["ok"] == json!(true) {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}
