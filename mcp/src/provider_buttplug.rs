//! The embedded Buttplug provider: a Buttplug server running
//! in-process (the `buttplug` crates' in-process client connector), so
//! the unified server needs no running Intiface instance. BLE and USB
//! serial hardware managers are registered; the websocket-server
//! manager is deliberately NOT — enabling it would open a listening
//! network socket as a side effect of starting a haptics server — and
//! neither are the Lovense dongle/connect managers, because the
//! Lovense provider already covers Lovense hardware.
//!
//! Shape: the provider owns one thread running a tokio runtime and
//! the in-process client. The MCP thread sends commands over a channel
//! and waits with a bounded timeout, so a wedged provider can never
//! wedge the server: a timeout or a dead thread is a typed error.
//!
//! Duration discipline: Buttplug output commands have no built-in
//! duration, while the gate's contract says indefinite output does not
//! exist. The provider therefore schedules an auto-zero for every
//! function output at the plan's `time_ms`, patterns run as stepping
//! tasks that end by zeroing what they drove, and a zero (stop,
//! disarm, watchdog) aborts every pending task before stopping all
//! devices. A new command to a device supersedes its pending tasks.

use std::collections::HashMap;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;

use buttplug_client::ButtplugClient;
use buttplug_client::device::ButtplugClientDevice;
use buttplug_client::device::{ClientDeviceCommandValue, ClientDeviceOutputCommand};
use buttplug_client_in_process::ButtplugInProcessClientConnectorBuilder;
use buttplug_core::message::OutputType;
use buttplug_server::ButtplugServerBuilder;
use buttplug_server::device::ServerDeviceManagerBuilder;
use buttplug_server_device_config::{DeviceConfigurationManager, load_protocol_configs};
use buttplug_server_hwmgr_btleplug::BtlePlugCommunicationManagerBuilder;
use buttplug_server_hwmgr_serial::SerialPortCommunicationManagerBuilder;

use crate::decide::{AllowedOutput, pattern_letter_action};
use crate::error::{AcheError, ErrorCode, Result, err, truncate};
use crate::provider::{
    Capability, Device, DeviceProvider, POSITION_NATIVE, ProviderId, ProviderProbe, action_binding,
    bind_capabilities,
};

/// How long startup may take before the provider reports unavailable.
const START_TIMEOUT: Duration = Duration::from_secs(15);
/// Reply bound for one execute (commands are acknowledged, not run to
/// completion, so this is generous).
const EXECUTE_TIMEOUT: Duration = Duration::from_secs(10);
/// Reply bound for a zero. Stop must be fast; the bound matches the
/// server's stop-latency expectations with headroom.
const ZERO_TIMEOUT: Duration = Duration::from_secs(5);
/// Slack added to the configured scan window for a discovery reply.
const DISCOVER_SLACK: Duration = Duration::from_secs(10);

enum Command {
    Discover(Sender<Result<Vec<Device>>>),
    Execute(AllowedOutput, Sender<Result<()>>),
    Zero(Sender<Result<bool>>),
}

/// The embedded provider's handle. Construction never fails outwardly:
/// a stack that cannot start is a provider whose probe says
/// `unavailable` and whose operations return the typed error — the
/// Lovense provider keeps serving.
pub struct EmbeddedButtplug {
    sender: Option<Sender<Command>>,
    start_error: Option<String>,
    scan_ms: u32,
}

impl EmbeddedButtplug {
    pub fn start(scan_ms: u32) -> EmbeddedButtplug {
        let (command_sender, command_receiver) = channel::<Command>();
        let (ready_sender, ready_receiver) = channel::<std::result::Result<(), String>>();
        let spawned = std::thread::Builder::new()
            .name("ache-buttplug".to_string())
            .spawn(move || provider_thread(command_receiver, ready_sender, scan_ms));
        match spawned {
            Ok(_handle) => match ready_receiver.recv_timeout(START_TIMEOUT) {
                Ok(Ok(())) => EmbeddedButtplug {
                    sender: Some(command_sender),
                    start_error: None,
                    scan_ms,
                },
                Ok(Err(error)) => EmbeddedButtplug {
                    sender: None,
                    start_error: Some(error),
                    scan_ms,
                },
                Err(_) => EmbeddedButtplug {
                    sender: None,
                    start_error: Some(
                        "embedded buttplug provider did not start (timeout or thread exit)"
                            .to_string(),
                    ),
                    scan_ms,
                },
            },
            Err(error) => EmbeddedButtplug {
                sender: None,
                start_error: Some(format!("could not spawn buttplug thread: {error}")),
                scan_ms,
            },
        }
    }

    fn call<T>(
        &self,
        build: impl FnOnce(Sender<Result<T>>) -> Command,
        timeout: Duration,
        what: &str,
    ) -> Result<T> {
        let Some(sender) = &self.sender else {
            return err(
                ErrorCode::ProviderUnavailable,
                format!(
                    "embedded buttplug provider is unavailable: {}",
                    self.start_error.as_deref().unwrap_or("not started")
                ),
            );
        };
        let (reply_sender, reply_receiver) = channel();
        if sender.send(build(reply_sender)).is_err() {
            return err(
                ErrorCode::ProviderUnavailable,
                "embedded buttplug provider thread is gone",
            );
        }
        match reply_receiver.recv_timeout(timeout) {
            Ok(result) => result,
            Err(_) => err(
                ErrorCode::TargetUnreachable,
                format!("embedded buttplug provider did not answer a {what} within {timeout:?}"),
            ),
        }
    }
}

impl DeviceProvider for EmbeddedButtplug {
    fn probe(&self) -> ProviderProbe {
        match (&self.sender, &self.start_error) {
            (Some(_), _) => ProviderProbe {
                provider: ProviderId::Buttplug,
                state: "ready",
                available: true,
                note: "embedded buttplug server in-process (BLE + serial managers); \
                    devices appear after a discovery scan"
                    .to_string(),
            },
            (None, error) => ProviderProbe {
                provider: ProviderId::Buttplug,
                state: "unavailable",
                available: false,
                note: format!(
                    "embedded buttplug failed to start: {}",
                    error.as_deref().unwrap_or("unknown")
                ),
            },
        }
    }

    fn discover(&self) -> Result<Vec<Device>> {
        let timeout = Duration::from_millis(u64::from(self.scan_ms)) + DISCOVER_SLACK;
        self.call(Command::Discover, timeout, "discovery scan")
    }

    fn execute(&self, plan: &AllowedOutput) -> Result<()> {
        self.call(
            |reply| Command::Execute(plan.clone(), reply),
            EXECUTE_TIMEOUT,
            "execute",
        )
    }

    fn zero(&self) -> Result<bool> {
        self.call(Command::Zero, ZERO_TIMEOUT, "zero")
    }
}

// ------------------------------------------------------- provider side

fn provider_thread(
    commands: Receiver<Command>,
    ready: Sender<std::result::Result<(), String>>,
    scan_ms: u32,
) {
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            let _ = ready.send(Err(format!("tokio runtime: {error}")));
            return;
        }
    };
    let client = match runtime.block_on(connect()) {
        Ok(client) => client,
        Err(error) => {
            let _ = ready.send(Err(error));
            return;
        }
    };
    let _ = ready.send(Ok(()));
    let mut tasks = TaskSet::default();
    while let Ok(command) = commands.recv() {
        match command {
            Command::Discover(reply) => {
                let result = runtime.block_on(discover(&client, scan_ms));
                let _ = reply.send(result);
            }
            Command::Execute(plan, reply) => {
                let result = runtime.block_on(execute(&client, &mut tasks, &plan));
                let _ = reply.send(result);
            }
            Command::Zero(reply) => {
                tasks.abort_all();
                let result = runtime.block_on(zero(&client));
                let _ = reply.send(result);
            }
        }
    }
    // The server is gone: stop everything, best effort, then exit.
    tasks.abort_all();
    let _ = runtime.block_on(client.stop_all_devices());
}

/// Ache's supplemental device configuration, in the buttplug
/// user-configuration format: named device entries for models the
/// pinned buttplug device configuration does not name, layered over
/// the embedded configuration by the crate's own loader. Config data
/// only — support still flows through the generic capability mapping
/// and the `decide()` gate, so a supplemental entry widens the
/// catalogue, never the authority. Entries and their provenance:
/// `mcp/device-config/supplemental.json` (IoST census, config-addition
/// class).
const SUPPLEMENTAL_DEVICE_CONFIG: &str = include_str!("../device-config/supplemental.json");

/// Build the device configuration manager: the embedded buttplug
/// configuration plus ache's supplemental entries.
fn device_configuration_manager() -> std::result::Result<DeviceConfigurationManager, String> {
    load_protocol_configs(&None, &Some(SUPPLEMENTAL_DEVICE_CONFIG.to_owned()), false)
        .and_then(|mut builder| builder.finish())
        .map_err(|error| format!("device configuration: {error}"))
}

/// Build the embedded server (BLE + serial managers only) and connect
/// an in-process client to it.
async fn connect() -> std::result::Result<ButtplugClient, String> {
    let config_manager = device_configuration_manager()?;
    let mut manager_builder = ServerDeviceManagerBuilder::new(config_manager);
    manager_builder.comm_manager(BtlePlugCommunicationManagerBuilder::default());
    manager_builder.comm_manager(SerialPortCommunicationManagerBuilder::default());
    let device_manager = manager_builder
        .finish()
        .map_err(|error| format!("device manager: {error}"))?;
    let server = ButtplugServerBuilder::new(device_manager)
        .finish()
        .map_err(|error| format!("buttplug server: {error}"))?;
    let connector = ButtplugInProcessClientConnectorBuilder::default()
        .server(server)
        .finish();
    let client = ButtplugClient::new("ache");
    client
        .connect(connector)
        .await
        .map_err(|error| format!("buttplug client connect: {error}"))?;
    Ok(client)
}

async fn discover(client: &ButtplugClient, scan_ms: u32) -> Result<Vec<Device>> {
    client
        .start_scanning()
        .await
        .map_err(|error| transport_error("start scanning", &error))?;
    tokio::time::sleep(Duration::from_millis(u64::from(scan_ms))).await;
    let _ = client.stop_scanning().await;
    let mut devices = Vec::new();
    for device in client.devices().values() {
        devices.push(map_device(device).await);
    }
    devices.sort_by_key(|device| device.id.clone());
    Ok(devices)
}

async fn zero(client: &ButtplugClient) -> Result<bool> {
    client
        .stop_all_devices()
        .await
        .map_err(|error| transport_error("stop all devices", &error))?;
    Ok(true)
}

/// Pending per-device tasks (pattern stepping, scheduled auto-zeros).
/// Any new command to a device, and any zero, aborts its tasks first:
/// output never outlives the intent that scheduled it.
#[derive(Default)]
struct TaskSet {
    by_device: HashMap<u32, Vec<tokio::task::AbortHandle>>,
}

impl TaskSet {
    fn add(&mut self, device: u32, handle: tokio::task::AbortHandle) {
        self.by_device.entry(device).or_default().push(handle);
    }

    fn abort_device(&mut self, device: u32) {
        if let Some(handles) = self.by_device.remove(&device) {
            for handle in handles {
                handle.abort();
            }
        }
    }

    fn abort_all(&mut self) {
        for (_, handles) in self.by_device.drain() {
            for handle in handles {
                handle.abort();
            }
        }
    }
}

/// (output type, native name, unified feature it maps to). Outputs
/// with no unified mapping are still reported as capabilities — as
/// data, with `max: None`, so the gate refuses them by name.
const OUTPUTS: &[(OutputType, &str, Option<&str>)] = &[
    (OutputType::Vibrate, "Vibrate", Some("Vibrate")),
    (OutputType::Rotate, "Rotate", Some("Rotate")),
    (OutputType::Oscillate, "Oscillate", Some("Oscillate")),
    // Buttplug's constriction output is the air-pump action (the
    // Lovense Max family): it maps to the unified Pump feature.
    (OutputType::Constrict, "Constrict", Some("Pump")),
    (OutputType::Position, "Position", None),
    (
        OutputType::HwPositionWithDuration,
        "PositionWithDuration",
        None,
    ),
    (OutputType::Temperature, "Temperature", None),
    (OutputType::Led, "Led", None),
    (OutputType::Spray, "Spray", None),
];

/// The unified strength scale's top, for percent conversion.
const UNIFIED_SCALE: f64 = 20.0;

async fn map_device(device: &ButtplugClientDevice) -> Device {
    let mut capabilities: Vec<Capability> = Vec::new();
    for feature in device.device_features().values() {
        let feature = feature.feature();
        for (output_type, native, unified) in OUTPUTS {
            if let Some(limits) = feature.get_output_limits(*output_type) {
                capabilities.push(Capability {
                    feature: unified.unwrap_or(native).to_string(),
                    max: unified.map(|name| if name == "Pump" { 3 } else { 20 }),
                    native: (*native).to_string(),
                    steps: Some(limits.step_count()),
                });
            }
        }
    }
    bind_capabilities(device.name(), &mut capabilities);
    // `All` drives the scalar outputs only; a stroke binding is not one.
    if capabilities
        .iter()
        .any(|cap| cap.max.is_some() && cap.native != POSITION_NATIVE)
    {
        capabilities.push(Capability {
            feature: "All".to_string(),
            max: Some(20),
            native: "All".to_string(),
            steps: None,
        });
    }
    let battery = device
        .battery()
        .await
        .ok()
        .and_then(|value| u8::try_from(value).ok())
        .filter(|value| *value <= 100);
    Device {
        id: format!("buttplug:{}", device.index()),
        provider: ProviderId::Buttplug,
        name: device
            .display_name()
            .clone()
            .unwrap_or_else(|| device.name().clone()),
        kind: Some(device.name().clone()),
        battery,
        capabilities,
        capability_source: "reported",
        class_marks: Vec::new(),
        diagnostics: None,
    }
}

fn find_device(client: &ButtplugClient, unified_id: &str) -> Result<ButtplugClientDevice> {
    let index: Option<u32> = unified_id
        .strip_prefix("buttplug:")
        .and_then(|rest| rest.parse().ok());
    match index.and_then(|index| client.devices().get(&index).cloned()) {
        Some(device) => Ok(device),
        None => err(
            ErrorCode::DeviceNotFound,
            format!("no buttplug device {unified_id:?} is present"),
        ),
    }
}

/// Drive one unified feature on one device at one unified strength.
/// The gate has already validated and clamped; this only translates.
// origin_lane: ntranch; content_label: nsfw
// Evidence: COVERAGE-MATRIX.md [B][G]. Function Pump is 0–3;
// Pattern strengths use the existing 0–20 intensity contract.
fn native_value<'a>(model: &str, feature: &'a str, strength: i64, pattern: bool) -> (&'a str, f64) {
    let binding = action_binding(model, feature);
    let maximum = if pattern {
        UNIFIED_SCALE
    } else {
        binding.map_or(
            if feature == "Pump" {
                3.0
            } else {
                UNIFIED_SCALE
            },
            |binding| f64::from(binding.max),
        )
    };
    (
        binding.map_or(feature, |binding| binding.native),
        strength as f64 / maximum,
    )
}

// origin_lane: ntranch; content_label: nsfw
// Evidence: buttplug_server 12.0.2 src/device/protocol_impl/fredorch.rs,
// SPEED_MATRIX row 15 (full 15-step travel) and calculate_speed
// (BSD-3-Clause, Nonpolynomial Labs). The handler picks the first native
// speed whose table time is below the requested duration, so asking for
// `row[s - 1] + 1` ms selects native speed `s` exactly: unified Thrusting
// 1..=20 is Fredorch speed 1..=20, with no ache-invented timing.
const FREDORCH_FULL_TRAVEL_MS: [u32; 20] = [
    8048, 7068, 4442, 3708, 2668, 1930, 1800, 1520, 878, 618, 428, 365, 260, 255, 250, 240, 230,
    220, 210, 200,
];

/// One end-to-end traverse of a position axis: the target as a fraction
/// of the device-reported step range (0.0 or 1.0, so the device's own
/// step count is the ceiling) and how long the traverse is given.
#[derive(Clone, Copy, Debug, PartialEq)]
struct HalfStroke {
    percent: f64,
    duration_ms: u32,
}

/// The stroke program for a position-bound Thrusting plan. Pure and
/// bounded: whole traverses only, never past `time_ms`. A model with no
/// evidenced timing table is refused, never given another model's.
fn stroke_program(model: &str, strength: i64, time_ms: i64) -> Result<Vec<HalfStroke>> {
    if model != "Fredorch Device" {
        return err(
            ErrorCode::CapabilityUnsupported,
            format!("no evidenced stroke timing exists for {model:?}"),
        );
    }
    if strength == 0 {
        return Ok(Vec::new());
    }
    let Some(index) = usize::try_from(strength)
        .ok()
        .filter(|speed| (1..=FREDORCH_FULL_TRAVEL_MS.len()).contains(speed))
        .map(|speed| speed - 1)
    else {
        return err(
            ErrorCode::RequestInvalid,
            format!("thrusting strength {strength} is outside the device's 1..=20 speeds"),
        );
    };
    let duration_ms = FREDORCH_FULL_TRAVEL_MS[index] + 1;
    let total_ms = u64::try_from(time_ms).unwrap_or(0);
    let count = total_ms / u64::from(duration_ms);
    if count == 0 {
        return err(
            ErrorCode::RequestInvalid,
            format!(
                "time_ms {time_ms} ms is shorter than one stroke ({duration_ms} ms) at speed {strength}"
            ),
        );
    }
    // Bounded by the gate's time_ms maximum: at most 3_600_000 / 201.
    let program: Vec<HalfStroke> = (0..count)
        .map(|half| HalfStroke {
            percent: if half % 2 == 0 { 1.0 } else { 0.0 },
            duration_ms,
        })
        .collect();
    debug_assert!(program.len() as u64 * u64::from(duration_ms) <= total_ms);
    Ok(program)
}

/// Whether a unified feature on this model is a stroke-generating binding.
fn is_stroke_binding(model: &str, feature: &str) -> bool {
    action_binding(model, feature).is_some_and(|binding| binding.native == POSITION_NATIVE)
}

async fn run_feature(
    device: &ButtplugClientDevice,
    feature: &str,
    strength: i64,
    pattern: bool,
) -> Result<()> {
    // Use the same stated binding for discovery and dispatch.
    let (feature, percent) = native_value(device.name(), feature, strength, pattern);
    let value = ClientDeviceCommandValue::Percent(percent);
    let commands: Vec<ClientDeviceOutputCommand> = match feature {
        "Vibrate" => vec![ClientDeviceOutputCommand::Vibrate(value)],
        "Rotate" => vec![ClientDeviceOutputCommand::Rotate(value)],
        "Oscillate" => vec![ClientDeviceOutputCommand::Oscillate(value)],
        "Pump" | "Constrict" => vec![ClientDeviceOutputCommand::Constrict(value)],
        "All" => [
            OutputType::Vibrate,
            OutputType::Rotate,
            OutputType::Oscillate,
            OutputType::Constrict,
        ]
        .into_iter()
        .filter(|output| device.output_available(*output))
        .filter_map(|output| ClientDeviceOutputCommand::from_command_value(output, &value).ok())
        .collect(),
        _ => {
            return err(
                ErrorCode::CapabilityUnsupported,
                format!("feature {feature} has no buttplug output mapping"),
            );
        }
    };
    for command in &commands {
        device
            .run_output(command)
            .await
            .map_err(|error| transport_error("run output", &error))?;
    }
    Ok(())
}

/// Run a stroke program: the first traverse is sent here so a transport
/// failure is a typed error; the rest step in a task that any zero or
/// superseding command aborts. Buttplug's stop sends nothing to a
/// position axis, so a stop ends the program and the traverse already in
/// flight completes (at most one table time, 8048 ms at speed 1).
async fn run_stroke(
    device: &ButtplugClientDevice,
    tasks: &mut TaskSet,
    strength: i64,
    time_ms: i64,
) -> Result<()> {
    let program = stroke_program(device.name(), strength, time_ms)?;
    let traverse = |half: &HalfStroke| {
        ClientDeviceOutputCommand::HwPositionWithDuration(
            ClientDeviceCommandValue::Percent(half.percent),
            half.duration_ms,
        )
    };
    let Some(first) = program.first() else {
        return Ok(());
    };
    device
        .run_output(&traverse(first))
        .await
        .map_err(|error| transport_error("run output", &error))?;
    let stroking = device.clone();
    let handle = tokio::spawn(async move {
        for (step, half) in program.iter().enumerate() {
            if step > 0 && stroking.run_output(&traverse(half)).await.is_err() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(u64::from(half.duration_ms))).await;
        }
    });
    tasks.add(device.index(), handle.abort_handle());
    Ok(())
}

async fn execute(client: &ButtplugClient, tasks: &mut TaskSet, plan: &AllowedOutput) -> Result<()> {
    match plan {
        AllowedOutput::Stop => {
            tasks.abort_all();
            zero(client).await?;
            Ok(())
        }
        AllowedOutput::Function {
            feature,
            strength,
            time_ms,
            toy,
            ..
        } => {
            let device = find_device(client, toy)?;
            tasks.abort_device(device.index());
            if is_stroke_binding(device.name(), feature) {
                return run_stroke(&device, tasks, *strength, *time_ms).await;
            }
            run_feature(&device, feature, *strength, false).await?;
            // Honour the plan's bounded duration: Buttplug commands
            // carry none, so the zero is scheduled here and aborted
            // by any superseding command or stop.
            let sleeper = device.clone();
            let duration = Duration::from_millis(u64::try_from(*time_ms).unwrap_or(0));
            let handle = tokio::spawn(async move {
                tokio::time::sleep(duration).await;
                let _ = sleeper.stop().await;
            });
            tasks.add(device.index(), handle.abort_handle());
            Ok(())
        }
        AllowedOutput::Pattern {
            features,
            interval_ms,
            strengths,
            time_ms,
            toy,
            ..
        } => {
            let device = find_device(client, toy)?;
            tasks.abort_device(device.index());
            // The features this pattern drives: the named letters, or
            // every mapped feature the device offers when unnamed.
            let mapped = map_device(&device).await;
            let driven: Vec<String> = if features.is_empty() {
                mapped
                    .capabilities
                    .iter()
                    .filter(|cap| {
                        cap.max.is_some()
                            && cap.feature != "All"
                            && action_binding(device.name(), &cap.feature)
                                .is_none_or(|binding| binding.action == "Pump")
                    })
                    .map(|cap| cap.feature.clone())
                    .collect()
            } else {
                features
                    .bytes()
                    .filter_map(pattern_letter_action)
                    .map(str::to_string)
                    .collect()
            };
            if driven.is_empty() {
                return err(
                    ErrorCode::CapabilityUnsupported,
                    "the device offers no function a pattern can drive",
                );
            }
            if let Some(feature) = driven
                .iter()
                .find(|feature| is_stroke_binding(device.name(), feature))
            {
                return err(
                    ErrorCode::CapabilityUnsupported,
                    format!(
                        "{feature} on this device is a stroke program; patterns cannot drive it"
                    ),
                );
            }
            let strengths = strengths.clone();
            let interval = Duration::from_millis(u64::try_from(*interval_ms).unwrap_or(0));
            let deadline = Duration::from_millis(u64::try_from(*time_ms).unwrap_or(0));
            let stepping = device.clone();
            let handle = tokio::spawn(async move {
                let started = tokio::time::Instant::now();
                let mut step = 0usize;
                loop {
                    let strength = strengths[step % strengths.len()];
                    for feature in &driven {
                        let _ = run_feature(&stepping, feature, strength, true).await;
                    }
                    step += 1;
                    if started.elapsed() + interval >= deadline {
                        break;
                    }
                    tokio::time::sleep(interval).await;
                    if started.elapsed() >= deadline {
                        break;
                    }
                }
                // A pattern ends by zeroing what it drove.
                for feature in &driven {
                    let _ = run_feature(&stepping, feature, 0, true).await;
                }
            });
            tasks.add(device.index(), handle.abort_handle());
            Ok(())
        }
        AllowedOutput::Preset { .. } => err(
            ErrorCode::CapabilityUnsupported,
            "presets are built into the Lovense Remote app; buttplug has no presets",
        ),
    }
}

fn transport_error(context: &str, error: &impl std::fmt::Display) -> AcheError {
    AcheError::new(
        ErrorCode::TargetUnreachable,
        truncate(format!("buttplug: {context}: {error}")),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    // --- adversarial --------------------------------------------------

    #[test]
    fn embedded_provider_never_fakes_devices_without_hardware() {
        // The sandbox has no Bluetooth stack and no serial devices.
        // Whatever the embedded stack does here — refuse to start,
        // start and find nothing, or fail the scan — it must be
        // honest: a typed outcome, never fixture data, never a panic,
        // and always inside the call bounds.
        let provider = EmbeddedButtplug::start(100);
        let probe = provider.probe();
        assert_eq!(probe.provider, ProviderId::Buttplug);
        match provider.discover() {
            Ok(devices) => {
                assert!(
                    devices
                        .iter()
                        .all(|device| device.capability_source != "fixture"),
                    "real discovery must never serve fixture devices"
                );
            }
            Err(error) => {
                assert!(
                    matches!(
                        error.code,
                        ErrorCode::ProviderUnavailable | ErrorCode::TargetUnreachable
                    ),
                    "typed refusal expected, got {}",
                    error.code.as_str()
                );
            }
        }
        // Zero is always safe to call, whatever state the stack is in.
        let _ = provider.zero();
    }

    #[test]
    fn device_configuration_manager_carries_the_embedded_catalogue() {
        // Regression pin for the empty-catalogue defect (ache growth
        // programme, Phase 2 step 0): building the manager from the
        // builder default yields an EMPTY manager — no embedded
        // entries at all — and the BLE route silently supports
        // nothing. The provider must build through the crate loader
        // so the embedded catalogue is effective, with ache's
        // supplemental entries layered over it. (The pre-cure
        // construction fails this test with 0 base definitions.)
        let dcm = device_configuration_manager().expect("configuration must build");
        let base = dcm.base_device_definitions().len();
        assert!(
            base >= 100,
            "embedded catalogue must be effective (measured {base} base definitions)"
        );
        // A named EMBEDDED non-Lovense definition resolves with a
        // mapped output: the Vibratissimo Rabbit is an embedded entry
        // (it predates the supplemental file, which layers 30 more).
        let rabbit = buttplug_server_device_config::UserDeviceIdentifier::new(
            "00:00:00:00:00:00",
            "vibratissimo",
            &Some("Rabbit".to_owned()),
        );
        let definition = dcm
            .device_definition(&rabbit)
            .expect("embedded Vibratissimo Rabbit must resolve");
        assert_eq!(definition.name(), "Vibratissimo Rabbit");
        assert!(
            definition
                .features()
                .values()
                .any(|feature| feature.contains_output(OutputType::Vibrate)),
            "the resolved definition must expose a mapped (vibrate) output"
        );
        // A supplemental entry resolves through the same manager: the
        // layering is part of the provider's construction, not a
        // test-only path.
        let echo_neo = buttplug_server_device_config::UserDeviceIdentifier::new(
            "00:00:00:00:00:00",
            "svakom-v6",
            &Some("Echo Neo".to_owned()),
        );
        assert_eq!(
            dcm.device_definition(&echo_neo)
                .expect("supplemental Svakom Echo Neo must resolve")
                .name(),
            "Svakom Echo Neo"
        );
    }
}

// origin_lane: ntranch; content_label: nsfw
// Evidence: named provider bindings and existing Pattern intensity contract.
#[cfg(test)]
mod step2_tests {
    use super::*;
    use crate::provider::ACTION_BINDINGS;
    // Validation.
    #[test]
    fn actual_dispatch_translation_uses_named_native_outputs_and_full_scale() {
        for binding in ACTION_BINDINGS {
            let (native, value) =
                native_value(binding.model, binding.action, i64::from(binding.max), false);
            assert_eq!(native, binding.native);
            assert_eq!(value, 1.0);
            assert_eq!(native_value(binding.model, binding.action, 0, false).1, 0.0);
        }
    }
    // Adversarial: do not interpret a Pattern Pump intensity as a Function level.
    #[test]
    fn pattern_pump_never_uses_the_three_step_function_divisor() {
        assert_eq!(
            native_value("Lovense Max", "Pump", 20, true),
            ("Constrict", 1.0)
        );
        assert_eq!(
            native_value("Lovense Max", "Pump", 3, false),
            ("Constrict", 1.0)
        );
        assert_eq!(
            native_value("Lovense Max", "Pump", 3, true),
            ("Constrict", 0.15)
        );
        assert_eq!(
            native_value("unknown", "Fingering", 20, false).0,
            "Fingering"
        );
    }
}

// origin_lane: ntranch; content_label: nsfw
// Evidence: buttplug_server 12.0.2 fredorch.rs SPEED_MATRIX / calculate_speed.
#[cfg(test)]
mod stroke_tests {
    use super::*;

    /// fredorch.rs calculate_speed for full travel, transcribed: the first
    /// speed whose table time is below the duration, else 20.
    fn buttplug_speed_for(duration_ms: u32) -> usize {
        (1..20)
            .find(|speed| FREDORCH_FULL_TRAVEL_MS[speed - 1] < duration_ms)
            .unwrap_or(20)
    }

    // Validation (5).
    #[test]
    fn every_thrusting_strength_selects_the_same_native_speed() {
        for strength in 1..=20_i64 {
            let program = stroke_program("Fredorch Device", strength, 3_600_000).unwrap();
            let speed = buttplug_speed_for(program[0].duration_ms);
            assert_eq!(speed as i64, strength);
        }
    }
    #[test]
    fn the_transcribed_table_is_strictly_decreasing() {
        assert!(
            FREDORCH_FULL_TRAVEL_MS
                .windows(2)
                .all(|pair| pair[0] > pair[1])
        );
    }
    #[test]
    fn programs_alternate_full_range_and_fit_the_duration() {
        for (strength, time_ms) in [(1, 9_000), (7, 30_000), (20, 1_000), (20, 3_600_000)] {
            let program = stroke_program("Fredorch Device", strength, time_ms).unwrap();
            let total: u64 = program.iter().map(|half| u64::from(half.duration_ms)).sum();
            assert!(total <= u64::try_from(time_ms).unwrap());
            for (step, half) in program.iter().enumerate() {
                assert_eq!(half.percent, if step % 2 == 0 { 1.0 } else { 0.0 });
            }
        }
        // 3600 s at the fastest speed is the largest program: bounded.
        assert_eq!(
            stroke_program("Fredorch Device", 20, 3_600_000)
                .unwrap()
                .len(),
            17_910
        );
    }
    #[test]
    fn strength_zero_is_an_empty_program() {
        assert!(
            stroke_program("Fredorch Device", 0, 30_000)
                .unwrap()
                .is_empty()
        );
    }
    #[test]
    fn dispatch_translation_names_the_position_output() {
        let (native, value) = native_value("Fredorch Device", "Thrusting", 20, false);
        assert_eq!(native, POSITION_NATIVE);
        assert_eq!(value, 1.0);
        assert!(is_stroke_binding("Fredorch Device", "Thrusting"));
        assert!(!is_stroke_binding(
            "Eropair Thrusting Vibrating Dildo",
            "Thrusting"
        ));
    }

    // Adversarial (5).
    #[test]
    fn no_other_model_borrows_the_fredorch_timing() {
        for model in [
            "The Handy",
            "Kinky Makers OSSM",
            "Fredorch Rotary Device",
            "",
        ] {
            let error = stroke_program(model, 10, 30_000).unwrap_err();
            assert_eq!(error.code, ErrorCode::CapabilityUnsupported);
        }
    }
    #[test]
    fn unclamped_strengths_are_refused_never_extrapolated() {
        for strength in [-1, 21, 99, i64::MAX, i64::MIN] {
            let error = stroke_program("Fredorch Device", strength, 30_000).unwrap_err();
            assert_eq!(error.code, ErrorCode::RequestInvalid);
        }
    }
    #[test]
    fn a_duration_shorter_than_one_stroke_is_refused() {
        // Speed 1 needs 8049 ms per traverse.
        let error = stroke_program("Fredorch Device", 1, 8_000).unwrap_err();
        assert_eq!(error.code, ErrorCode::RequestInvalid);
        assert!(stroke_program("Fredorch Device", 1, 9_000).is_ok());
        for time_ms in [0, -5] {
            assert!(stroke_program("Fredorch Device", 20, time_ms).is_err());
        }
    }
    #[test]
    fn the_raw_position_output_has_no_scalar_route() {
        // run_feature would refuse it by name; the scalar match never has it.
        let (native, _) = native_value("unknown", POSITION_NATIVE, 1, false);
        assert_eq!(native, POSITION_NATIVE);
        assert!(!matches!(
            native,
            "Vibrate" | "Rotate" | "Oscillate" | "Pump" | "Constrict" | "All"
        ));
    }
    #[test]
    fn stroke_streams_replay_byte_identically_three_times() {
        let stream = || {
            let mut bytes = Vec::new();
            for (strength, time_ms) in [(7, 30_000), (18, 30_000), (1, 60_000), (0, 5_000)] {
                for half in stroke_program("Fredorch Device", strength, time_ms).unwrap() {
                    bytes.extend_from_slice(&half.percent.to_le_bytes());
                    bytes.extend_from_slice(&half.duration_ms.to_le_bytes());
                }
            }
            bytes.iter().fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
                (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3)
            })
        };
        let hashes = [stream(), stream(), stream()];
        println!("stroke replay fnv1a64: {:016x} x3", hashes[0]);
        assert!(hashes.iter().all(|hash| *hash == hashes[0]));
    }
}
