//! The Intiface **client** provider (#251 landing, Owner decision
//! 66, 2026-12-06): a websocket client to an EXTERNAL Intiface
//! instance (Intiface Engine or Intiface Central), behind the one
//! `decide()` gate. This is a different provider shape from the
//! embedded Buttplug provider (`provider_buttplug`): that one runs
//! a Buttplug server in-process; this one connects OUT to an
//! Intiface the operator runs, at the measured contract below.
//! The embedded provider is unchanged and remains the default
//! Buttplug route; this provider is opt-in and OFF by default.
//!
//! The measured contract (specification of record:
//! `originals-cleanroom-programme-20261204/succubusreborn-64-20260928a/
//! RECORD.md` §3/§6, validated by the seat build
//! `succubus-reborn-core`; mechanism only — no content crosses):
//!
//! - Connection URL `ws://127.0.0.1:` + port + `/buttplug`; the
//!   host and port are CONFIGURATION, never constants (ache's
//!   standing rule) — 62346 is only the DEFAULT port value, and
//!   the host defaults to `127.0.0.1` as measured.
//! - Dual client kinds: `IntifaceEngine = 0`,
//!   `IntifaceCentral = 1`, config-selected. Both are the same
//!   websocket client contract; the kind names which Intiface
//!   flavour the operator runs, and is carried as device data.
//! - Command throttle: **150 ms** minimum between commands
//!   (`TimeBetweenCommands` as measured). A function command
//!   inside the window is REFUSED at the transport layer with a
//!   typed `request_invalid` naming the throttle; pattern steps
//!   are HELD until the window opens (provider-internal pacing).
//!   Stop is NEVER throttled: `zero()` bypasses the window
//!   entirely (ache's synchronous-stop law governs over the seat
//!   build, whose own model throttled stop — the difference is
//!   recorded in the landing record).
//! - Scalar mapping: percent → scalar by /100, capped at
//!   **0.99**. The gate plans on ache's unified 0..=20 scale, so
//!   the transport conversion is percent = strength × 5, then
//!   /100, then the cap: strength 10 (50 percent) → 0.5, strength
//!   20 (100 percent) → 0.99 (cap), never 1.0. This conversion is
//!   a transport-layer translation applied to gate-approved plans
//!   ONLY: ache's unified ceiling and its over-ceiling REFUSAL
//!   govern first — a request above the ceiling is refused by the
//!   gate with `over_ceiling` and never reaches this module, so
//!   the 0.99 cap can never act as a clamp on a refused request.
//! - Channels: vibrate, rotate, and nipple are SEPARATE send
//!   channels. Vibrate maps to the gate feature `Vibrate`
//!   (Buttplug `ScalarCmd`), Rotate to `Rotate` (`RotateCmd`).
//!   Nipple has NO gate vocabulary: a peer-reported nipple channel
//!   is carried as an unmapped capability (`max: null`) and the
//!   gate refuses it by name (`capability_unsupported`) — it is
//!   never folded into a motor modality (the skill's onboarding
//!   law). The stock Buttplug protocol has no nipple actuator, so
//!   a real Intiface enumeration reports none; the channel exists
//!   in the model for peers that report it (the fixture does).
//!
//! Duration discipline: Buttplug output commands carry no
//! duration, while the gate's contract says indefinite output
//! does not exist. Like the embedded provider, this provider
//! schedules an auto-zero at each plan's `time_ms`; a newer
//! command (or any zero) supersedes the pending auto-zero via a
//! generation counter. Patterns run as a stepping task that ends
//! by zeroing what it drove.
//!
//! Tests run against the fixture peer only. A real Intiface
//! instance and physical hardware are HELD-UNTESTED (named in the
//! landing record), never simulated into a pass.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tungstenite::Message;
use tungstenite::client::IntoClientRequest;
use tungstenite::stream::MaybeTlsStream;

use crate::config::IntifaceConfig;
use crate::decide::{AllowedOutput, pattern_letter_action};
use crate::error::{AcheError, ErrorCode, Result, err};
use crate::provider::{Capability, Device, DeviceProvider, ProviderId, ProviderProbe};

/// The measured command throttle: the minimum time between
/// commands on this transport (`TimeBetweenCommands`).
pub const INTIFACE_THROTTLE_MS: u64 = 150;
/// The measured scalar cap: a percent→scalar conversion never
/// exceeds this value (100 percent maps to 0.99, not 1.0).
pub const INTIFACE_SCALAR_CAP: f64 = 0.99;
/// The nipple channel's name in the unified model. It has no gate
/// feature: it is carried unmapped and refused by name.
pub const NIPPLE_CHANNEL: &str = "Nipple";
/// Reply bound for one command acknowledgement from the peer.
const REPLY_TIMEOUT: Duration = Duration::from_secs(5);

/// The measured connection URL for a configured host/port.
#[must_use]
pub fn connection_url(host: &str, port: u16) -> String {
    format!("ws://{host}:{port}/buttplug")
}

/// The measured percent→scalar conversion: /100, capped at 0.99.
/// Non-finite or out-of-range percents are refused, never mapped.
pub fn percent_to_scalar(percent: f64) -> Result<f64> {
    if !percent.is_finite() || !(0.0..=100.0).contains(&percent) {
        return err(
            ErrorCode::RequestInvalid,
            format!("percent {percent} is outside 0..=100; no scalar was produced"),
        );
    }
    Ok((percent / 100.0).min(INTIFACE_SCALAR_CAP))
}

/// Convert a gate-approved unified strength (0..=20) to the
/// transport scalar: the unified scale is a percent scale in
/// steps of 5, so strength 10 is 50 percent → 0.5 and strength 20
/// is 100 percent → 0.99 (the cap). Strengths outside 0..=20
/// cannot arrive here (the gate refuses them first); the
/// conversion refuses them too, in depth.
pub fn strength_to_scalar(strength: i64) -> Result<f64> {
    if !(0..=20).contains(&strength) {
        return err(
            ErrorCode::RequestInvalid,
            format!("strength {strength} is outside the unified 0..=20 scale"),
        );
    }
    percent_to_scalar(f64::from(strength as i32) * 5.0)
}

/// Build the ScalarCmd message for one vibrate strength on one
/// device. The ONLY vibrate wire shape this provider emits.
fn scalar_message(id: u32, device_index: u32, strength: i64) -> Result<Value> {
    let scalar = strength_to_scalar(strength)?;
    Ok(json!({
        "ScalarCmd": {
            "Id": id,
            "DeviceIndex": device_index,
            "Scalars": [{ "Index": 0, "Scalar": scalar, "ActuatorType": "Vibrate" }],
        }
    }))
}

/// Build the RotateCmd message for one rotate strength. Rotation
/// is clockwise at the converted scalar speed (the measured
/// contract carries speed only).
fn rotate_message(id: u32, device_index: u32, strength: i64) -> Result<Value> {
    let scalar = strength_to_scalar(strength)?;
    Ok(json!({
        "RotateCmd": {
            "Id": id,
            "DeviceIndex": device_index,
            "Rotations": [{ "Index": 0, "Speed": scalar, "Clockwise": true }],
        }
    }))
}

fn stop_device_message(id: u32, device_index: u32) -> Value {
    json!({ "StopDeviceCmd": { "Id": id, "DeviceIndex": device_index } })
}

fn stop_all_message(id: u32) -> Value {
    json!({ "StopAllDevices": { "Id": id } })
}

// ------------------------------------------------------------ peer seam

/// One device the peer reports, in peer-native terms.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PeerDevice {
    pub index: u32,
    pub name: String,
    /// Discrete steps of the vibrate scalar output, when reported.
    pub vibrate_steps: Option<u32>,
    /// Discrete steps of the rotate output, when reported.
    pub rotate_steps: Option<u32>,
    /// Whether the peer reports a separate nipple channel. The
    /// stock Buttplug protocol has no such actuator, so a real
    /// Intiface enumeration never sets this; the fixture does, to
    /// exercise the unmapped-channel law.
    pub nipple: bool,
}

/// The websocket peer seam: the provider builds Buttplug client
/// protocol messages (JSON values) and the peer carries them.
/// The fixture peer records them; the real peer speaks them to
/// the configured Intiface instance. No other shape can reach
/// the wire, and the provider builds messages ONLY from
/// gate-approved plans.
pub trait IntifacePeer: Send + Sync {
    /// The devices the peer can see right now. An unreachable
    /// Intiface is a typed error, never an empty list.
    fn devices(&self) -> Result<Vec<PeerDevice>>;
    /// Send one provider-built message and await its `Ok`.
    fn send(&self, message: &Value) -> Result<()>;
}

/// The fixture peer: canned devices, every sent message recorded
/// in order. Labelled `fixture` everywhere its data appears.
#[derive(Clone, Default)]
pub struct FakeIntifacePeer {
    sent: Arc<Mutex<Vec<Value>>>,
    fail_send: Arc<Mutex<bool>>,
}

impl FakeIntifacePeer {
    pub fn new() -> FakeIntifacePeer {
        FakeIntifacePeer::default()
    }

    /// Every message the provider sent, in order.
    #[cfg(test)]
    pub fn sent_log(&self) -> Arc<Mutex<Vec<Value>>> {
        Arc::clone(&self.sent)
    }

    /// Make subsequent sends fail (the unreachable-peer control).
    #[cfg(test)]
    pub fn set_fail_send(&self, fail: bool) {
        *self.fail_send.lock().unwrap() = fail;
    }

    /// The fixture devices: a vibrate+rotate+nipple unit and a
    /// vibrate-only unit, mirroring the measured channel split.
    pub fn fixture_devices() -> Vec<PeerDevice> {
        vec![
            PeerDevice {
                index: 0,
                name: "Fixture Intiface Duo".to_string(),
                vibrate_steps: Some(20),
                rotate_steps: Some(20),
                nipple: true,
            },
            PeerDevice {
                index: 1,
                name: "Fixture Intiface Vibrator".to_string(),
                vibrate_steps: Some(20),
                rotate_steps: None,
                nipple: false,
            },
        ]
    }
}

impl IntifacePeer for FakeIntifacePeer {
    fn devices(&self) -> Result<Vec<PeerDevice>> {
        Ok(FakeIntifacePeer::fixture_devices())
    }

    fn send(&self, message: &Value) -> Result<()> {
        if *self.fail_send.lock().unwrap() {
            return err(
                ErrorCode::TargetUnreachable,
                "fixture intiface peer is set to fail sends",
            );
        }
        self.sent.lock().unwrap().push(message.clone());
        Ok(())
    }
}

/// The real peer: one lazy websocket connection to the configured
/// external Intiface instance, speaking the Buttplug client
/// protocol (message spec v3). Connection happens on first use,
/// never at startup; a connect or handshake failure is a typed
/// `target_unreachable`, never a dead server.
pub struct WsIntifacePeer {
    url: String,
    socket: Mutex<Option<tungstenite::WebSocket<MaybeTlsStream<std::net::TcpStream>>>>,
    next_id: AtomicU32,
}

impl WsIntifacePeer {
    pub fn new(config: &IntifaceConfig) -> WsIntifacePeer {
        WsIntifacePeer {
            url: connection_url(&config.host, config.port),
            socket: Mutex::new(None),
            next_id: AtomicU32::new(1),
        }
    }

    fn alloc_id(&self) -> u32 {
        self.next_id.fetch_add(1, Ordering::SeqCst)
    }

    /// Connect and complete the Buttplug handshake on first use.
    /// The socket guard is held by the caller of the round trip,
    /// so this takes the already-locked slot.
    fn connect_into(
        slot: &mut Option<tungstenite::WebSocket<MaybeTlsStream<std::net::TcpStream>>>,
        url: &str,
        id: u32,
    ) -> Result<()> {
        let request = url.into_client_request().map_err(|cause| {
            AcheError::new(
                ErrorCode::TargetUnreachable,
                format!("intiface connection URL is invalid: {cause}"),
            )
        })?;
        let (mut socket, _response) = tungstenite::connect(request).map_err(|cause| {
            AcheError::new(
                ErrorCode::TargetUnreachable,
                format!("intiface instance at {url} did not answer: {cause}"),
            )
        })?;
        match socket.get_mut() {
            MaybeTlsStream::Plain(tcp) => {
                let _ = tcp.set_read_timeout(Some(REPLY_TIMEOUT));
            }
            MaybeTlsStream::Rustls(stream) => {
                let _ = stream.sock.set_read_timeout(Some(REPLY_TIMEOUT));
            }
            _ => {}
        }
        let handshake = json!([{
            "RequestServerInfo": { "Id": id, "ClientName": "ache", "MessageVersion": 3 }
        }]);
        socket
            .send(Message::Text(handshake.to_string().into()))
            .map_err(|cause| {
                AcheError::new(
                    ErrorCode::TargetUnreachable,
                    format!("intiface handshake send failed: {cause}"),
                )
            })?;
        loop {
            let frame = socket.read().map_err(|cause| {
                AcheError::new(
                    ErrorCode::TargetUnreachable,
                    format!("intiface handshake read failed: {cause}"),
                )
            })?;
            let Message::Text(text) = frame else { continue };
            let parsed: Value = serde_json::from_str(&text).map_err(|cause| {
                AcheError::new(
                    ErrorCode::ResponseInvalid,
                    format!("intiface handshake reply is not JSON: {cause}"),
                )
            })?;
            let Some(messages) = parsed.as_array() else {
                continue;
            };
            for message in messages {
                if message.get("ServerInfo").is_some() {
                    *slot = Some(socket);
                    return Ok(());
                }
                if let Some(error) = message.get("Error") {
                    return err(
                        ErrorCode::TargetUnreachable,
                        format!("intiface refused the handshake: {error}"),
                    );
                }
            }
        }
    }

    /// Send one message (wrapped in the protocol's array) and read
    /// until the reply answering its id: an `Ok` (returned), a
    /// `DeviceList` (returned whole), or an `Error` (a typed
    /// failure). Silence past the reply bound is a typed failure.
    fn round_trip(&self, message: &Value) -> Result<Value> {
        let mut guard = self.socket.lock().unwrap();
        if guard.is_none() {
            let id = self.alloc_id();
            Self::connect_into(&mut guard, &self.url, id)?;
        }
        let socket = guard.as_mut().expect("connected above");
        let id = message
            .as_object()
            .and_then(|object| object.values().next())
            .and_then(|body| body.get("Id"))
            .and_then(Value::as_u64);
        let wire = Value::Array(vec![message.clone()]);
        socket
            .send(Message::Text(wire.to_string().into()))
            .map_err(|cause| {
                AcheError::new(
                    ErrorCode::TargetUnreachable,
                    format!("intiface send failed: {cause}"),
                )
            })?;
        loop {
            let frame = socket.read().map_err(|cause| {
                AcheError::new(
                    ErrorCode::TargetUnreachable,
                    format!("intiface read failed: {cause}"),
                )
            })?;
            let Message::Text(text) = frame else { continue };
            let Ok(parsed) = serde_json::from_str::<Value>(&text) else {
                continue;
            };
            let Some(messages) = parsed.as_array() else {
                continue;
            };
            for reply in messages {
                if let Some(error) = reply.get("Error")
                    && error.get("Id").and_then(Value::as_u64) == id
                {
                    return err(
                        ErrorCode::AppError,
                        format!("intiface answered an error: {error}"),
                    );
                }
                if reply.get("DeviceList").is_some() {
                    return Ok(reply.clone());
                }
                if let Some(ok) = reply.get("Ok")
                    && ok.get("Id").and_then(Value::as_u64) == id
                {
                    return Ok(reply.clone());
                }
            }
        }
    }
}

impl IntifacePeer for WsIntifacePeer {
    fn devices(&self) -> Result<Vec<PeerDevice>> {
        // A short scan, then the device list. Scan failures are
        // surfaced, not papered over with an empty enumeration.
        let scan = json!({ "StartScanning": { "Id": self.alloc_id() } });
        self.round_trip(&scan)?;
        std::thread::sleep(Duration::from_millis(250));
        let stop = json!({ "StopScanning": { "Id": self.alloc_id() } });
        let _ = self.round_trip(&stop);
        let list = json!({ "RequestDeviceList": { "Id": self.alloc_id() } });
        let reply = self.round_trip(&list)?;
        parse_device_list(&reply)
    }

    fn send(&self, message: &Value) -> Result<()> {
        self.round_trip(message).map(|_| ())
    }
}

/// Parse one `DeviceList` reply into peer devices. Scalar outputs
/// give vibrate (an actuator typed `Vibrate`); a `RotateCmd`
/// message gives rotate. Anything malformed is `response_invalid`
/// — an enumeration is never half-invented.
fn parse_device_list(reply: &Value) -> Result<Vec<PeerDevice>> {
    let invalid = |why: &str| {
        err(
            ErrorCode::ResponseInvalid,
            format!("intiface device list {why}"),
        )
    };
    let Some(list) = reply.get("DeviceList") else {
        return invalid("carries no DeviceList");
    };
    let Some(devices) = list.get("Devices").and_then(Value::as_array) else {
        return invalid("carries no Devices array");
    };
    let mut out = Vec::new();
    for device in devices {
        let Some(index) = device
            .get("DeviceIndex")
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())
        else {
            return invalid("carries a device without a DeviceIndex");
        };
        let name = device
            .get("DeviceName")
            .and_then(Value::as_str)
            .unwrap_or("Intiface Device")
            .to_string();
        let messages = device.get("DeviceMessages");
        let mut vibrate_steps = None;
        if let Some(scalars) = messages
            .and_then(|m| m.get("ScalarCmd"))
            .and_then(Value::as_array)
        {
            for scalar in scalars {
                if scalar.get("ActuatorType").and_then(Value::as_str) == Some("Vibrate") {
                    vibrate_steps = Some(
                        scalar
                            .get("StepCount")
                            .and_then(Value::as_u64)
                            .and_then(|v| u32::try_from(v).ok())
                            .unwrap_or(20),
                    );
                }
            }
        }
        let rotate_steps = messages
            .and_then(|m| m.get("RotateCmd"))
            .and_then(Value::as_array)
            .and_then(|rotations| rotations.first())
            .map(|rotation| {
                rotation
                    .get("StepCount")
                    .and_then(Value::as_u64)
                    .and_then(|v| u32::try_from(v).ok())
                    .unwrap_or(20)
            });
        out.push(PeerDevice {
            index,
            name,
            vibrate_steps,
            rotate_steps,
            nipple: false,
        });
    }
    Ok(out)
}

// ------------------------------------------------------------ provider

/// The Intiface client provider. Executes gate-approved plans
/// and nothing else: there is no method that takes a raw percent,
/// a raw scalar, or a caller-built message.
pub struct IntifaceProvider {
    config: IntifaceConfig,
    peer: Arc<dyn IntifacePeer>,
    fixture: bool,
    /// When the last non-stop command was sent (the throttle
    /// clock). Stop never consults it and clears it.
    last_command: Arc<Mutex<Option<Instant>>>,
    /// Generation counter: every execute and every zero bumps it;
    /// a pending auto-zero or pattern task acts only while its
    /// captured generation is still current.
    generation: Arc<Mutex<u64>>,
    next_id: Arc<AtomicU32>,
}

impl IntifaceProvider {
    pub fn new(
        config: IntifaceConfig,
        peer: Arc<dyn IntifacePeer>,
        fixture: bool,
    ) -> IntifaceProvider {
        IntifaceProvider {
            config,
            peer,
            fixture,
            last_command: Arc::new(Mutex::new(None)),
            generation: Arc::new(Mutex::new(0)),
            next_id: Arc::new(AtomicU32::new(100)),
        }
    }

    /// The fixture provider (mock mode): the fixture peer, no
    /// Intiface instance contacted.
    pub fn fixture(config: &IntifaceConfig) -> (IntifaceProvider, FakeIntifacePeer) {
        let fake = FakeIntifacePeer::new();
        (
            IntifaceProvider::new(config.clone(), Arc::new(fake.clone()), true),
            fake,
        )
    }

    fn alloc_id(&self) -> u32 {
        self.next_id.fetch_add(1, Ordering::SeqCst)
    }

    fn bump_generation(&self) -> u64 {
        let mut generation = self.generation.lock().unwrap();
        *generation += 1;
        *generation
    }

    /// The throttle gate for non-stop commands: inside the
    /// measured 150 ms window since the last command, refuse.
    fn check_throttle(&self, now: Instant) -> Result<()> {
        if let Some(last) = *self.last_command.lock().unwrap() {
            let elapsed = now.saturating_duration_since(last);
            if elapsed < Duration::from_millis(INTIFACE_THROTTLE_MS) {
                return err(
                    ErrorCode::RequestInvalid,
                    format!(
                        "throttled: {} ms since the last intiface command, inside the \
                         measured {INTIFACE_THROTTLE_MS} ms TimeBetweenCommands window; \
                         nothing was sent",
                        elapsed.as_millis()
                    ),
                );
            }
        }
        Ok(())
    }

    fn mark_command(&self, now: Instant) {
        *self.last_command.lock().unwrap() = Some(now);
    }

    /// Send one function plan's message for (feature, strength).
    fn send_function(&self, device_index: u32, feature: &str, strength: i64) -> Result<()> {
        let message = match feature {
            "Vibrate" => scalar_message(self.alloc_id(), device_index, strength)?,
            "Rotate" => rotate_message(self.alloc_id(), device_index, strength)?,
            other => {
                return err(
                    ErrorCode::CapabilityUnsupported,
                    format!(
                        "the intiface client route does not drive {other}; its mapped \
                         channels are Vibrate and Rotate, and the nipple channel is \
                         carried unmapped and refused by name"
                    ),
                );
            }
        };
        self.peer.send(&message)
    }

    /// The auto-zero thread: sleep the plan's bounded duration,
    /// then stop the device — but only if nothing superseded the
    /// plan meanwhile (the generation is unchanged).
    fn spawn_auto_zero(&self, device_index: u32, time_ms: i64, generation: u64) {
        let peer = Arc::clone(&self.peer);
        let generation_counter = Arc::clone(&self.generation);
        let stop = stop_device_message(self.alloc_id(), device_index);
        std::thread::Builder::new()
            .name("ache-intiface-zero".into())
            .spawn(move || {
                std::thread::sleep(Duration::from_millis(time_ms.max(1) as u64));
                if *generation_counter.lock().unwrap() == generation {
                    let _ = peer.send(&stop);
                }
            })
            .ok();
    }

    /// The pattern stepping task: steps at the plan's interval,
    /// each step HELD until the throttle window opens (pattern
    /// steps are provider-internal pacing, so they wait rather
    /// than refuse), ending with a zero of the driven device.
    /// Aborts when superseded (the generation moved on).
    fn spawn_pattern(
        &self,
        device_index: u32,
        features: &str,
        interval_ms: i64,
        strengths: &[i64],
        time_ms: i64,
        generation: u64,
    ) {
        let actions: Vec<&'static str> = if features.is_empty() {
            vec!["Vibrate"]
        } else {
            features
                .bytes()
                .filter_map(pattern_letter_action)
                .filter(|action| matches!(*action, "Vibrate" | "Rotate"))
                .collect()
        };
        if actions.is_empty() || strengths.is_empty() {
            return;
        }
        let peer = Arc::clone(&self.peer);
        let last_command = Arc::clone(&self.last_command);
        let generation_counter = Arc::clone(&self.generation);
        let next_id = Arc::clone(&self.next_id);
        let strengths = strengths.to_vec();
        let deadline = Instant::now() + Duration::from_millis(time_ms.max(1) as u64);
        std::thread::Builder::new()
            .name("ache-intiface-pattern".into())
            .spawn(move || {
                for strength in &strengths {
                    if *generation_counter.lock().unwrap() != generation
                        || Instant::now() >= deadline
                    {
                        return;
                    }
                    // Hold until the throttle window opens.
                    loop {
                        let elapsed = last_command
                            .lock()
                            .unwrap()
                            .map(|t| t.elapsed())
                            .unwrap_or(Duration::from_millis(INTIFACE_THROTTLE_MS));
                        if elapsed >= Duration::from_millis(INTIFACE_THROTTLE_MS) {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(INTIFACE_THROTTLE_MS) - elapsed);
                    }
                    for action in &actions {
                        let id = next_id.fetch_add(1, Ordering::SeqCst);
                        let message = match *action {
                            "Vibrate" => scalar_message(id, device_index, *strength),
                            _ => rotate_message(id, device_index, *strength),
                        };
                        let Ok(message) = message else { return };
                        if peer.send(&message).is_err() {
                            return;
                        }
                    }
                    *last_command.lock().unwrap() = Some(Instant::now());
                    std::thread::sleep(Duration::from_millis(interval_ms.max(1) as u64));
                }
                if *generation_counter.lock().unwrap() == generation {
                    let stop =
                        stop_device_message(next_id.fetch_add(1, Ordering::SeqCst), device_index);
                    let _ = peer.send(&stop);
                }
            })
            .ok();
    }
}

impl DeviceProvider for IntifaceProvider {
    fn probe(&self) -> ProviderProbe {
        let kind = self.config.kind;
        if self.fixture {
            return ProviderProbe {
                provider: ProviderId::Intiface,
                state: "ready",
                available: true,
                note: format!(
                    "fixture intiface client ({} = {}): fixture peer only; no Intiface \
                     instance is contacted",
                    kind.as_str(),
                    kind.discriminant()
                ),
            };
        }
        ProviderProbe {
            provider: ProviderId::Intiface,
            state: "ready",
            available: true,
            note: format!(
                "intiface client ({} = {}) to external Intiface at {}; target configured \
                 but not verified; discovery contacts it",
                kind.as_str(),
                kind.discriminant(),
                connection_url(&self.config.host, self.config.port)
            ),
        }
    }

    fn discover(&self) -> Result<Vec<Device>> {
        let kind = self.config.kind;
        Ok(self
            .peer
            .devices()?
            .iter()
            .map(|peer_device| {
                let mut capabilities = Vec::new();
                if let Some(steps) = peer_device.vibrate_steps {
                    capabilities.push(Capability {
                        feature: "Vibrate".to_string(),
                        max: Some(20),
                        native: "ScalarCmd:Vibrate".to_string(),
                        steps: Some(steps),
                    });
                }
                if let Some(steps) = peer_device.rotate_steps {
                    capabilities.push(Capability {
                        feature: "Rotate".to_string(),
                        max: Some(20),
                        native: "RotateCmd".to_string(),
                        steps: Some(steps),
                    });
                }
                if peer_device.nipple {
                    // Carried unmapped, refused by name: no gate
                    // vocabulary exists for this channel, and it
                    // is never folded into a motor modality.
                    capabilities.push(Capability {
                        feature: NIPPLE_CHANNEL.to_string(),
                        max: None,
                        native: "nipple".to_string(),
                        steps: None,
                    });
                }
                Device {
                    id: format!("intiface:{}", peer_device.index),
                    provider: ProviderId::Intiface,
                    name: peer_device.name.clone(),
                    kind: Some(kind.as_str().to_string()),
                    battery: None,
                    capabilities,
                    capability_source: if self.fixture { "fixture" } else { "reported" },
                    class_marks: Vec::new(),
                    diagnostics: Some(json!({
                        "client_kind": kind.as_str(),
                        "client_kind_value": kind.discriminant(),
                        "url": connection_url(&self.config.host, self.config.port),
                        "throttle_ms": INTIFACE_THROTTLE_MS,
                    })),
                }
            })
            .collect())
    }

    fn execute(&self, plan: &AllowedOutput) -> Result<()> {
        match plan {
            AllowedOutput::Stop => {
                self.zero()?;
                Ok(())
            }
            AllowedOutput::Function {
                feature,
                strength,
                time_ms,
                toy,
                ..
            } => {
                let device_index = parse_device_index(toy)?;
                let now = Instant::now();
                self.check_throttle(now)?;
                self.send_function(device_index, feature, *strength)?;
                self.mark_command(now);
                let generation = self.bump_generation();
                self.spawn_auto_zero(device_index, *time_ms, generation);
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
                let device_index = parse_device_index(toy)?;
                let now = Instant::now();
                self.check_throttle(now)?;
                self.mark_command(now);
                let generation = self.bump_generation();
                self.spawn_pattern(
                    device_index,
                    features,
                    *interval_ms,
                    strengths,
                    *time_ms,
                    generation,
                );
                Ok(())
            }
            AllowedOutput::Preset { .. } => err(
                ErrorCode::CapabilityUnsupported,
                "presets are a Lovense-route capability; the intiface client route has none",
            ),
        }
    }

    fn zero(&self) -> Result<bool> {
        // Stop is never throttled: the throttle clock is not
        // consulted, and the window is cleared so a later fresh
        // arm is not held by pre-stop commands. Pending
        // auto-zeros and pattern steps are superseded first.
        self.bump_generation();
        *self.last_command.lock().unwrap() = None;
        self.peer.send(&stop_all_message(self.alloc_id()))?;
        Ok(true)
    }
}

/// Parse the device index out of a unified `intiface:<index>` id
/// (the plan's target selector, built by the server's retarget).
fn parse_device_index(toy: &str) -> Result<u32> {
    let raw = toy.strip_prefix("intiface:").unwrap_or(toy);
    raw.parse::<u32>().map_err(|_| {
        AcheError::new(
            ErrorCode::RequestInvalid,
            format!("intiface target {toy:?} does not name a device index"),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::config::IntifaceClientKind;

    fn config() -> IntifaceConfig {
        IntifaceConfig::default()
    }

    fn provider() -> (IntifaceProvider, FakeIntifacePeer) {
        IntifaceProvider::fixture(&config())
    }

    fn function(feature: &str, strength: i64, device: &str) -> AllowedOutput {
        AllowedOutput::Function {
            feature: feature.to_string(),
            strength,
            time_ms: 60_000,
            toy: device.to_string(),
            clamped: false,
        }
    }

    fn sent(fake: &FakeIntifacePeer) -> Vec<Value> {
        fake.sent_log().lock().unwrap().clone()
    }

    fn rewind_throttle(provider: &IntifaceProvider, ms: u64) {
        *provider.last_command.lock().unwrap() = Some(Instant::now() - Duration::from_millis(ms));
    }

    // ------------------------------------------------ validation

    #[test]
    fn connection_url_and_default_port_are_the_measured_shape() {
        assert_eq!(
            connection_url("127.0.0.1", 62346),
            "ws://127.0.0.1:62346/buttplug"
        );
        assert_eq!(config().port, 62346);
        assert_eq!(config().host, "127.0.0.1");
        assert!(!config().enabled, "the client provider is off by default");
    }

    #[test]
    fn client_kind_discriminants_are_the_measured_enum_values() {
        assert_eq!(IntifaceClientKind::Engine.discriminant(), 0);
        assert_eq!(IntifaceClientKind::Central.discriminant(), 1);
        assert_eq!(
            IntifaceClientKind::parse("engine"),
            Some(IntifaceClientKind::Engine)
        );
        assert_eq!(
            IntifaceClientKind::parse("central"),
            Some(IntifaceClientKind::Central)
        );
        assert_eq!(IntifaceClientKind::parse("other"), None);
    }

    #[test]
    fn scalar_conversion_matches_the_measured_mapping() {
        // percent 50 -> 0.5 exactly (the seat build's validation).
        assert_eq!(percent_to_scalar(50.0).unwrap(), 0.5);
        assert_eq!(strength_to_scalar(10).unwrap(), 0.5);
        assert_eq!(strength_to_scalar(0).unwrap(), 0.0);
        // percent 100 -> the 0.99 cap, on both scales.
        assert_eq!(percent_to_scalar(100.0).unwrap(), 0.99);
        assert_eq!(strength_to_scalar(20).unwrap(), 0.99);
    }

    #[test]
    fn discovery_maps_channels_and_carries_nipple_unmapped() {
        let (provider, _fake) = provider();
        let devices = provider.discover().unwrap();
        assert_eq!(devices.len(), 2);
        let duo = &devices[0];
        assert_eq!(duo.id, "intiface:0");
        assert_eq!(duo.provider, ProviderId::Intiface);
        let caps = duo.caps();
        assert_eq!(caps.max_for("Vibrate"), Some(20));
        assert_eq!(caps.max_for("Rotate"), Some(20));
        // The nipple channel is present as data, unmapped: the
        // gate's view of the device does not offer it.
        let nipple = duo
            .capabilities
            .iter()
            .find(|cap| cap.feature == NIPPLE_CHANNEL)
            .expect("the nipple channel is carried as data");
        assert_eq!(nipple.max, None);
        assert_eq!(caps.max_for(NIPPLE_CHANNEL), None);
        assert_eq!(duo.diagnostics.as_ref().unwrap()["client_kind_value"], 0);
        assert_eq!(
            duo.diagnostics.as_ref().unwrap()["url"],
            "ws://127.0.0.1:62346/buttplug"
        );
    }

    #[test]
    fn vibrate_and_rotate_execute_as_separate_channels() {
        let (provider, fake) = provider();
        provider
            .execute(&function("Vibrate", 10, "intiface:0"))
            .unwrap();
        let messages = sent(&fake);
        assert_eq!(messages.len(), 1);
        let scalar = &messages[0]["ScalarCmd"]["Scalars"][0];
        assert_eq!(scalar["ActuatorType"], "Vibrate");
        assert_eq!(scalar["Scalar"].as_f64().unwrap(), 0.5);
        // Past the throttle window, rotate is its own message.
        rewind_throttle(&provider, 200);
        provider
            .execute(&function("Rotate", 20, "intiface:0"))
            .unwrap();
        let messages = sent(&fake);
        assert_eq!(messages.len(), 2);
        let rotation = &messages[1]["RotateCmd"]["Rotations"][0];
        assert_eq!(rotation["Speed"].as_f64().unwrap(), 0.99);
        assert_eq!(rotation["Clockwise"], true);
    }

    // ------------------------------------------------ adversarial

    #[test]
    fn planted_raw_percent_misreading_does_not_hold() {
        // PLANTED CONTROL: the raw-percent misreading would map
        // 100 percent to a scalar of 1.0. The measured conversion
        // caps at 0.99 — the control proves the test would catch
        // the misreading if the conversion regressed to it.
        let scalar = percent_to_scalar(100.0).unwrap();
        assert_ne!(scalar, 1.0, "the planted misreading must NOT hold");
        assert_eq!(scalar, INTIFACE_SCALAR_CAP);
        let scalar = strength_to_scalar(20).unwrap();
        assert_ne!(scalar, 1.0);
        assert_eq!(scalar, 0.99);
    }

    #[test]
    fn throttle_refuses_at_100ms_and_149ms_and_accepts_at_the_window_edge() {
        let (provider, fake) = provider();
        provider
            .execute(&function("Vibrate", 10, "intiface:0"))
            .unwrap();
        assert_eq!(sent(&fake).len(), 1);
        // +100 ms: refused, nothing sent.
        rewind_throttle(&provider, 100);
        let error = provider
            .execute(&function("Vibrate", 10, "intiface:0"))
            .expect_err("a command at +100 ms is throttled");
        assert_eq!(error.code, ErrorCode::RequestInvalid);
        assert!(error.message.contains("throttled"), "{}", error.message);
        assert_eq!(sent(&fake).len(), 1, "a throttled command sends nothing");
        // +149 ms: still refused.
        rewind_throttle(&provider, 149);
        assert!(
            provider
                .execute(&function("Vibrate", 10, "intiface:0"))
                .is_err()
        );
        assert_eq!(sent(&fake).len(), 1);
        // At the window edge (+150 ms): accepted.
        rewind_throttle(&provider, INTIFACE_THROTTLE_MS);
        provider
            .execute(&function("Vibrate", 10, "intiface:0"))
            .unwrap();
        assert_eq!(sent(&fake).len(), 2);
    }

    #[test]
    fn stop_is_never_throttled() {
        let (provider, fake) = provider();
        provider
            .execute(&function("Vibrate", 10, "intiface:0"))
            .unwrap();
        // Immediately — deep inside the throttle window — a stop
        // passes at once and reaches the peer.
        provider.execute(&AllowedOutput::Stop).unwrap();
        let messages = sent(&fake);
        assert_eq!(messages.len(), 2);
        assert!(messages[1].get("StopAllDevices").is_some());
        // zero() is the same unthrottled path, and it clears the
        // window: the next command is not held by pre-stop ones.
        provider
            .execute(&function("Vibrate", 10, "intiface:0"))
            .unwrap();
        assert!(provider.zero().unwrap());
        let messages = sent(&fake);
        assert_eq!(messages.len(), 4);
        assert!(messages[3].get("StopAllDevices").is_some());
    }

    #[test]
    fn invalid_percents_and_strengths_are_refused() {
        assert!(percent_to_scalar(-1.0).is_err());
        assert!(percent_to_scalar(100.1).is_err());
        assert!(percent_to_scalar(f64::NAN).is_err());
        assert!(percent_to_scalar(f64::INFINITY).is_err());
        assert!(strength_to_scalar(-1).is_err());
        assert!(strength_to_scalar(21).is_err());
    }

    #[test]
    fn unmapped_nipple_channel_is_refused_by_the_provider_too() {
        // The gate refuses Nipple first (its caps carry no max);
        // the provider is the second refusal, never a fold into
        // a motor modality.
        let (provider, fake) = provider();
        let error = provider
            .execute(&function(NIPPLE_CHANNEL, 10, "intiface:0"))
            .expect_err("the nipple channel has no motor mapping");
        assert_eq!(error.code, ErrorCode::CapabilityUnsupported);
        assert!(sent(&fake).is_empty());
    }

    #[test]
    fn unreachable_peer_surfaces_a_typed_error_and_sends_nothing() {
        let (provider, fake) = provider();
        fake.set_fail_send(true);
        let error = provider
            .execute(&function("Vibrate", 10, "intiface:0"))
            .expect_err("a failing peer is a typed error, never a fake success");
        assert_eq!(error.code, ErrorCode::TargetUnreachable);
        assert!(sent(&fake).is_empty());
    }

    #[test]
    fn device_list_parsing_is_strict() {
        let reply = json!({
            "DeviceList": {
                "Id": 1,
                "Devices": [{
                    "DeviceIndex": 3,
                    "DeviceName": "Peer Toy",
                    "DeviceMessages": {
                        "ScalarCmd": [{ "ActuatorType": "Vibrate", "StepCount": 20 }],
                        "RotateCmd": [{ "StepCount": 20 }],
                    },
                }],
            }
        });
        let devices = parse_device_list(&reply).unwrap();
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0].index, 3);
        assert_eq!(devices[0].vibrate_steps, Some(20));
        assert_eq!(devices[0].rotate_steps, Some(20));
        assert!(!devices[0].nipple);
        assert!(parse_device_list(&json!({ "Ok": { "Id": 1 } })).is_err());
        assert!(
            parse_device_list(&json!({
                "DeviceList": { "Devices": [{ "DeviceName": "no index" }] }
            }))
            .is_err()
        );
    }
}
