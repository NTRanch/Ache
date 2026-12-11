//! The custom-BLE `JoyAndAccelerometer` provider (ESP32): the
//! measured contract from the #257 clean-room record
//! (`suspended-sex-simulator-vol02-v1.1.1/RECORD.md` §3/§6, seat
//! build `sss-core`, 22/22 incl. planted controls), landed
//! 2026-12-06 as a new BLE device provider behind the same seam
//! and the same single `decide()` gate as every other provider.
//!
//! The contract, as measured — not redesigned:
//!
//! - BLE central scans for the device name `JoyAndAccelerometer`.
//! - Service `40f2b352-5eb0-11ed-9b6a-0242ac120002`; the
//!   subscribe/read (notify) characteristic
//!   `40f2b6e0-5eb0-11ed-9b6a-0242ac120002` carries device→ache
//!   frames; the write characteristic
//!   `40f2b8f2-5eb0-11ed-9b6a-0242ac120002` carries ache→device
//!   frames, write WITHOUT response (the transport seam's write
//!   is the only write shape this build has; see the held note).
//! - MTU request 185. Connection-state timeouts as data
//!   ([`state_timeout_ms`]): Scan 100 ms → Connect 500 ms →
//!   RequestMTU 2000 ms → Subscribe 100 ms; RSSI poll 2000 ms;
//!   Unsubscribe→Disconnect 4000 ms.
//! - INPUT (device→ache): frames of 3× int16 LE; accelerometer =
//!   (−x, −y, z)/1024 ([`decode_accel`]). The game's drive gains
//!   (×150 / ×80 / ×80, z negated, 2.0 per-axis dead-zone) are
//!   landed as the pure input-side mapping [`accel_drive`]: it
//!   produces *proposals as data only*. Nothing in this module
//!   turns an accelerometer reading into output; any future
//!   router must turn a proposal into an ordinary intent that
//!   passes `decide()` exactly once, under the
//!   pre-registered-source discipline of `ache.rumble/v1` /
//!   `ache.game/v1`. No such router is wired in this landing.
//! - OUTPUT (ache→device): a 2-byte frame [vibration, LED],
//!   written only when a byte changed (send-on-change).
//!   Vibration byte: target = strength × 255/65, peak-hold then
//!   decay ×0.88 per frame, cast to byte ([`FrameCodec`]).
//!
//! Reconciliation with ache's discipline (where the measured
//! contract and ache differ, ache's fail-closed rule governs):
//!
//! - The gate's unified scale is 0..=20. A gate-approved Vibrate
//!   plan's unified strength `s` is converted proportionally to
//!   the measured Strength scale (0..=65) as `s × 65/20`, and
//!   only then through the measured `× 255/65` conversion. The
//!   conversion is transport-layer only, of gate-approved plans
//!   only; over-ceiling requests are refused by the gate with
//!   `over_ceiling` before this provider is ever called, and are
//!   never clamped here.
//! - LED disposition: LED is not a gate-vocabulary feature. It
//!   is carried as device data — an unmapped capability
//!   (`max: null`, refused by name by the gate) — and the LED
//!   byte on the wire is held at [`LED_OFF`] in this landing.
//!   The game's LED formula (`EmotionRatio ×
//!   max(MainProgress − 0.3, 0) × 42 + 10` on burst frames) is
//!   game state ache does not have; it is NOT reproduced, and
//!   the LED channel is never folded into a motor modality.
//!   [`led_byte_for_game_state`] keeps the measured formula as
//!   data for the record, unused by the output path.
//! - The accelerometer channel likewise is carried unmapped
//!   (`max: null`): it is an input, not an output the gate can
//!   drive, and asking the gate for it is refused by name.
//! - Battery: the measured contract exposes no battery service;
//!   `battery` is `null`. RSSI is carried as diagnostics data
//!   when a scan reports it, never as gate input.
//! - Stop: [`DeviceProvider::zero`] writes the zero frame
//!   [0, LED_OFF] immediately and unconditionally when a
//!   connection exists — it is NOT subject to send-on-change
//!   suppression (a stop whose last frame was already zero still
//!   writes; a stop is never suppressed while output is
//!   nonzero). The codec's peak-hold state is reset, so no
//!   decay tail can resurrect output after a stop.
//!
//! Live transport posture: this provider speaks the existing
//! `ble_transport` seam. The real-BLE backend in this build is
//! `ble_transport::UnavailableTransport` (adapter check, honest
//! `provider_unavailable` refusal) — no BLE stack for this
//! contract is compiled in, and no physical
//! `JoyAndAccelerometer` peripheral exists in the estate, so
//! end-to-end hardware validation is HELD-UNTESTED by name.
//! Every test here runs against a fake transport behind the
//! seam (fixtures only).

use std::sync::{Arc, Mutex};

use crate::ble_transport::{
    BleConnection, BleTransport, CharInfo, NotifyInbox, ProviderUnavailable, ServiceInfo, new_inbox,
};
use crate::config::JoyConfig;
use crate::decide::AllowedOutput;
use crate::error::{AcheError, ErrorCode, Result};
use crate::provider::{Capability, Device, DeviceProvider, ProviderId, ProviderProbe};

/// The measured device (advertised) name.
pub const DEVICE_NAME: &str = "JoyAndAccelerometer";
/// The measured GATT service UUID.
pub const SERVICE_UUID: &str = "40f2b352-5eb0-11ed-9b6a-0242ac120002";
/// The measured subscribe/read characteristic (device→ache).
pub const NOTIFY_UUID: &str = "40f2b6e0-5eb0-11ed-9b6a-0242ac120002";
/// The measured write characteristic (game→device, write
/// without response).
pub const WRITE_UUID: &str = "40f2b8f2-5eb0-11ed-9b6a-0242ac120002";
/// The measured MTU request.
pub const MTU: u16 = 185;
/// The measured accelerometer divisor (`BleAccelMax`).
pub const ACCEL_MAX: f32 = 1024.0;
/// The measured per-frame decay of the vibration peak-hold.
pub const DECAY: f64 = 0.88;
/// The measured Strength scale maximum: the vibration target is
/// `strength × 255/65`.
pub const STRENGTH_SCALE_MAX: f64 = 65.0;
/// The unified-scale maximum this device's Vibrate capability
/// is mapped at (the gate's Vibrate API maximum).
pub const VIBRATE_UNIFIED_MAX: u8 = 20;
/// The LED byte value for LED off. LED is device data in this
/// landing (see the module docs); the output path holds it off.
pub const LED_OFF: u8 = 0;
/// The unified device id of the (single) Joy device.
pub const DEVICE_ID: &str = "joy:0";

/// The measured connection-state timeouts, as data (ms).
/// `Unsubscribe` is the measured Unsubscribe→Disconnect window's
/// entry point in the seat build's table (0.1 s state step into
/// the 4 s disconnect); unknown states are refused (`None`).
pub fn state_timeout_ms(state: &str) -> Option<u32> {
    Some(match state {
        "Scan" => 100,
        "Connect" => 500,
        "RequestMTU" => 2000,
        "Subscribe" => 100,
        "ReadRSSI" => 2000,
        "Unsubscribe" => 100,
        "Disconnect" => 4000,
        _ => return None,
    })
}

/// Decode one device→ache accelerometer frame: 3× int16 LE,
/// accelerometer = (−x, −y, z)/1024. A short/truncated frame is
/// refused (`None`) — never partially decoded.
pub fn decode_accel(bytes: &[u8]) -> Option<(f32, f32, f32)> {
    if bytes.len() < 6 {
        return None;
    }
    let x = i16::from_le_bytes([bytes[0], bytes[1]]) as f32;
    let y = i16::from_le_bytes([bytes[2], bytes[3]]) as f32;
    let z = i16::from_le_bytes([bytes[4], bytes[5]]) as f32;
    Some((-x / ACCEL_MAX, -y / ACCEL_MAX, z / ACCEL_MAX))
}

/// The game's accelerometer drive mapping, landed on ache's
/// input side as a pure proposal: delta vs the running average,
/// gains ×150 / ×80 / ×80 with z negated, and a 2.0 per-axis
/// dead-zone (no axis past the dead-zone → no proposal).
/// A proposal is data only; it is never a direct-to-device path.
pub fn accel_drive(cur: (f32, f32, f32), avg: (f32, f32, f32)) -> Option<(f32, f32, f32)> {
    let d = (
        (cur.0 - avg.0) * 150.0,
        (cur.1 - avg.1) * 80.0,
        -(cur.2 - avg.2) * 80.0,
    );
    if d.0.abs() > 2.0 || d.1.abs() > 2.0 || d.2.abs() > 2.0 {
        Some(d)
    } else {
        None
    }
}

/// The measured LED formula, kept as data for the record:
/// `EmotionRatio × max(MainProgress − 0.3, 0) × 42 + 10` on
/// burst frames (0 off burst). NOT used by the output path —
/// those are game-state quantities ache does not have, and LED
/// is not a gate-vocabulary feature (see the module docs).
pub fn led_byte_for_game_state(emotion_ratio: f64, main_progress: f32, burst: bool) -> u8 {
    (emotion_ratio * (f64::from(main_progress) - 0.3).max(0.0) * 42.0
        + if burst { 10.0 } else { 0.0 }) as u8
}

/// Convert a gate-approved unified strength (0..=20) onto the
/// measured Strength scale (0..=65), proportionally. This is a
/// transport-layer conversion of gate-approved plans only; the
/// gate has already refused anything over the ceiling.
fn unified_to_measured_strength(unified: i64) -> f64 {
    unified as f64 * STRENGTH_SCALE_MAX / f64::from(VIBRATE_UNIFIED_MAX)
}

/// The measured 2-byte frame codec: peak-hold then decay
/// ×0.88 per frame for the vibration byte, send-on-change for
/// the frame as a whole.
#[derive(Clone, Debug, Default)]
pub struct FrameCodec {
    vib: f64,
    last_sent: Option<[u8; 2]>,
    led: u8,
}

impl FrameCodec {
    pub fn new() -> FrameCodec {
        FrameCodec {
            vib: 0.0,
            last_sent: None,
            led: LED_OFF,
        }
    }

    /// One frame at a measured-scale strength (0..=65): the
    /// target `strength × 255/65` peak-holds, then decays
    /// ×0.88, cast to byte. Returns the frame only when a byte
    /// changed (send-on-change).
    pub fn frame_for_measured_strength(&mut self, strength: f64) -> Option<[u8; 2]> {
        let target = strength * 255.0 / STRENGTH_SCALE_MAX;
        if self.vib < target {
            self.vib = target;
        }
        self.vib *= DECAY;
        let frame = [self.vib as u8, self.led];
        if self.last_sent == Some(frame) {
            None
        } else {
            self.last_sent = Some(frame);
            Some(frame)
        }
    }

    /// One frame for a gate-approved unified strength (0..=20),
    /// converted onto the measured scale first.
    pub fn frame_for_unified_strength(&mut self, unified: i64) -> Option<[u8; 2]> {
        self.frame_for_measured_strength(unified_to_measured_strength(unified))
    }

    /// The stop frame: [0, LED_OFF], with the peak-hold state
    /// reset. Always produced — stop is never subject to
    /// send-on-change suppression.
    pub fn stop_frame(&mut self) -> [u8; 2] {
        self.vib = 0.0;
        self.led = LED_OFF;
        let frame = [0, LED_OFF];
        self.last_sent = Some(frame);
        frame
    }

    /// The last frame actually sent, when any.
    pub fn last_sent(&self) -> Option<[u8; 2]> {
        self.last_sent
    }
}

struct JoyInner {
    conn: Option<Box<dyn BleConnection>>,
    codec: FrameCodec,
    inbox: NotifyInbox,
    rssi: Option<i64>,
    accel_latest: Option<(f32, f32, f32)>,
    accel_average: (f32, f32, f32),
    accel_samples: u64,
}

/// The JoyAndAccelerometer provider. Holds at most one
/// connection (the contract is a single named peripheral).
pub struct JoyProvider {
    config: JoyConfig,
    transport: Arc<dyn BleTransport>,
    inner: Mutex<JoyInner>,
}

impl JoyProvider {
    pub fn new(config: JoyConfig, transport: Arc<dyn BleTransport>) -> JoyProvider {
        JoyProvider {
            config,
            transport,
            inner: Mutex::new(JoyInner {
                conn: None,
                codec: FrameCodec::new(),
                inbox: new_inbox(),
                rssi: None,
                accel_latest: None,
                accel_average: (0.0, 0.0, 0.0),
                accel_samples: 0,
            }),
        }
    }

    fn unavailable(message: impl Into<String>) -> AcheError {
        AcheError::new(ErrorCode::ProviderUnavailable, message.into())
    }

    /// Ensure a connection to the named peripheral exists:
    /// scan (by configured name) → connect → verify the
    /// measured service and both characteristics by discovery →
    /// subscribe to the notify characteristic. Any mismatch is
    /// a typed `provider_unavailable` — an unverified device is
    /// never presented as this device.
    fn ensure_connected(&self, inner: &mut JoyInner) -> Result<()> {
        if inner.conn.as_ref().is_some_and(|c| c.connected()) {
            return Ok(());
        }
        inner.conn = None;
        let ads = self
            .transport
            .scan()
            .map_err(|e: ProviderUnavailable| Self::unavailable(e.message))?;
        let ad = ads
            .iter()
            .find(|ad| ad.name == self.config.device_name)
            .ok_or_else(|| {
                Self::unavailable(format!(
                    "no peripheral advertising the name {:?} was found in scan",
                    self.config.device_name
                ))
            })?;
        inner.rssi = Some(ad.rssi);
        let mut conn = self
            .transport
            .connect(&ad.address)
            .map_err(|e| Self::unavailable(e.message))?;
        let services = conn.discover();
        let has = |uuid: &str, prop: &str| {
            services.iter().any(|svc: &ServiceInfo| {
                svc.uuid == self.config.service_uuid
                    && svc.characteristics.iter().any(|ch: &CharInfo| {
                        ch.uuid == uuid && ch.properties.iter().any(|p| p == prop)
                    })
            })
        };
        // The service itself must be the configured one.
        if !services
            .iter()
            .any(|svc| svc.uuid == self.config.service_uuid)
        {
            return Err(Self::unavailable(format!(
                "peripheral at {} does not offer service {}",
                ad.address, self.config.service_uuid
            )));
        }
        if !has(&self.config.notify_uuid, "notify") && !has(&self.config.notify_uuid, "read") {
            return Err(Self::unavailable(format!(
                "peripheral does not offer the notify/read characteristic {}",
                self.config.notify_uuid
            )));
        }
        if !has(&self.config.write_uuid, "write")
            && !has(&self.config.write_uuid, "write-without-response")
        {
            return Err(Self::unavailable(format!(
                "peripheral does not offer the write characteristic {}",
                self.config.write_uuid
            )));
        }
        conn.subscribe(&self.config.notify_uuid, inner.inbox.clone())
            .map_err(Self::unavailable)?;
        inner.conn = Some(conn);
        Ok(())
    }

    fn write_frame(&self, inner: &mut JoyInner, frame: [u8; 2]) -> Result<()> {
        self.ensure_connected(inner)?;
        let conn = inner.conn.as_mut().expect("connected above");
        conn.write(&self.config.write_uuid, &frame)
            .map_err(Self::unavailable)
    }

    /// Execute one codec frame for a unified strength, honouring
    /// send-on-change: an unchanged frame writes nothing.
    fn send_strength(&self, unified: i64) -> Result<()> {
        let mut inner = self.inner.lock().unwrap();
        if let Some(frame) = inner.codec.frame_for_unified_strength(unified) {
            self.write_frame(&mut inner, frame)?;
        }
        Ok(())
    }

    /// Drain pending accelerometer notifications: decode the
    /// latest frame, update the running average, and return the
    /// input-side drive proposal (data only — see [`accel_drive`]).
    /// A truncated frame is refused and changes no state.
    pub fn poll_accel(&self) -> Result<Option<(f32, f32, f32)>> {
        let mut inner = self.inner.lock().unwrap();
        self.ensure_connected(&mut inner)?;
        let frames: Vec<Vec<u8>> = {
            let mut inbox = inner.inbox.lock().unwrap();
            inbox.drain(..).map(|(_, bytes)| bytes).collect()
        };
        let mut proposal = None;
        for bytes in &frames {
            let cur = decode_accel(bytes).ok_or_else(|| {
                AcheError::new(
                    ErrorCode::RequestInvalid,
                    format!(
                        "accelerometer frame of {} bytes refused: 6 required (3x int16 LE)",
                        bytes.len()
                    ),
                )
            })?;
            // Running average over the samples before this one.
            let avg = inner.accel_average;
            proposal = accel_drive(cur, avg);
            let n = inner.accel_samples as f32;
            inner.accel_average = (
                (avg.0 * n + cur.0) / (n + 1.0),
                (avg.1 * n + cur.1) / (n + 1.0),
                (avg.2 * n + cur.2) / (n + 1.0),
            );
            inner.accel_samples += 1;
            inner.accel_latest = Some(cur);
        }
        Ok(proposal)
    }

    /// The latest decoded accelerometer reading, as data.
    pub fn latest_accel(&self) -> Option<(f32, f32, f32)> {
        self.inner.lock().unwrap().accel_latest
    }

    fn device_record(&self, rssi: Option<i64>) -> Device {
        Device {
            id: DEVICE_ID.to_string(),
            provider: ProviderId::Joy,
            name: self.config.device_name.clone(),
            kind: Some("custom-ble-esp32".to_string()),
            // The measured contract exposes no battery service.
            battery: None,
            capabilities: vec![
                Capability {
                    feature: "Vibrate".to_string(),
                    max: Some(VIBRATE_UNIFIED_MAX),
                    native: "joyble:vibration-byte".to_string(),
                    // The wire byte is 0..=255 behind the measured
                    // conversion; the unified scale is what the
                    // gate plans on.
                    steps: Some(256),
                },
                Capability {
                    // LED is not a gate-vocabulary feature: carried
                    // as device data, unmapped, refused by name.
                    feature: "Led".to_string(),
                    max: None,
                    native: "joyble:led-byte".to_string(),
                    steps: Some(256),
                },
                Capability {
                    // An input channel, not a gate-drivable output:
                    // carried unmapped, refused by name as an output.
                    feature: "Accelerometer".to_string(),
                    max: None,
                    native: "joyble:accel-notify".to_string(),
                    steps: None,
                },
            ],
            capability_source: "declared",
            class_marks: Vec::new(),
            diagnostics: rssi.map(|rssi| {
                serde_json::json!({
                    "rssi": rssi,
                    "service_uuid": self.config.service_uuid,
                    "notify_uuid": self.config.notify_uuid,
                    "write_uuid": self.config.write_uuid,
                    "mtu": self.config.mtu,
                    "rssi_poll_ms": self.config.rssi_poll_ms,
                    "led": "unmapped: carried as device data, held at LED_OFF; \
                            the measured LED formula is game state ache does not have",
                    "transport": "HELD-UNTESTED: no physical JoyAndAccelerometer \
                                  peripheral exists in the estate",
                })
            }),
        }
    }
}

impl DeviceProvider for JoyProvider {
    fn probe(&self) -> ProviderProbe {
        if !self.config.enabled {
            ProviderProbe {
                provider: ProviderId::Joy,
                state: "disabled",
                available: false,
                note: "joy provider is disabled by configuration \
                       ([joy] enabled = false); local routes remain the default"
                    .to_string(),
            }
        } else {
            ProviderProbe {
                provider: ProviderId::Joy,
                state: "ready",
                available: true,
                note: format!(
                    "custom-BLE contract for {:?}: service {}, MTU {}; \
                     devices enumerate when live; over-the-air transport is \
                     HELD-UNTESTED (no physical peripheral in the estate)",
                    self.config.device_name, self.config.service_uuid, self.config.mtu
                ),
            }
        }
    }

    fn discover(&self) -> Result<Vec<Device>> {
        if !self.config.enabled {
            return Err(Self::unavailable(
                "joy provider is disabled by configuration ([joy] enabled = false)",
            ));
        }
        let mut inner = self.inner.lock().unwrap();
        // Discovery by scan + verified connection (the onboarding
        // law: verify by discovery). Absence of the named
        // peripheral is honest: an empty enumeration, not an
        // invented device. A transport that cannot scan at all
        // refuses typed, via ensure_connected's scan error path —
        // distinguished here by re-running the scan check.
        match self.transport.scan() {
            Ok(ads) => {
                if !ads.iter().any(|ad| ad.name == self.config.device_name) {
                    return Ok(Vec::new());
                }
            }
            Err(e) => return Err(Self::unavailable(e.message)),
        }
        self.ensure_connected(&mut inner)?;
        Ok(vec![self.device_record(inner.rssi)])
    }

    fn execute(&self, plan: &AllowedOutput) -> Result<()> {
        match plan {
            AllowedOutput::Stop => self.zero().map(|_| ()),
            AllowedOutput::Function {
                feature, strength, ..
            } => {
                if feature != "Vibrate" {
                    return Err(AcheError::new(
                        ErrorCode::CapabilityUnsupported,
                        format!(
                            "joy device offers no gate-drivable {feature:?} output \
                             (Vibrate only; Led and Accelerometer are carried \
                             unmapped and refused by name)"
                        ),
                    ));
                }
                self.send_strength(*strength)
            }
            AllowedOutput::Pattern {
                features,
                strengths,
                ..
            } => {
                // Each pattern step is one frame: only the `v`
                // (Vibrate) lane exists on this device.
                for (letter, strength) in features.bytes().zip(strengths.iter()) {
                    if letter != b'v' {
                        return Err(AcheError::new(
                            ErrorCode::CapabilityUnsupported,
                            format!(
                                "pattern letter {:?} names no joy-drivable feature \
                                 (Vibrate only)",
                                letter as char
                            ),
                        ));
                    }
                    self.send_strength(*strength)?;
                }
                if features.is_empty() {
                    for strength in strengths {
                        self.send_strength(*strength)?;
                    }
                }
                Ok(())
            }
            AllowedOutput::Preset { name, .. } => Err(AcheError::new(
                ErrorCode::CapabilityUnsupported,
                format!("joy devices offer no named presets (preset {name:?} refused)"),
            )),
        }
    }

    fn zero(&self) -> Result<bool> {
        let mut inner = self.inner.lock().unwrap();
        // Reset the codec first: even with no connection, no
        // peak-hold state survives a stop.
        let frame = inner.codec.stop_frame();
        if inner.conn.as_ref().is_some_and(|c| c.connected()) {
            let conn = inner.conn.as_mut().expect("checked above");
            conn.write(&self.config.write_uuid, &frame)
                .map_err(Self::unavailable)?;
            return Ok(true);
        }
        // No live connection: try to establish one only if a scan
        // finds the peripheral — a stop with no target is a local
        // zero (Ok(false)), never a refusal and never a fake send.
        drop(inner);
        match self.transport.scan() {
            Ok(ads) if ads.iter().any(|ad| ad.name == self.config.device_name) => {
                let mut inner = self.inner.lock().unwrap();
                let frame = inner.codec.stop_frame();
                self.write_frame(&mut inner, frame)?;
                Ok(true)
            }
            _ => Ok(false),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ble_transport::{BleConnection, BleTransport, ProviderUnavailable, ScanAd};
    // ---- fake transport behind the provider seam (fixtures only)

    type WriteLog = Arc<Mutex<Vec<(String, Vec<u8>)>>>;

    #[derive(Clone, Default)]
    struct FakeState {
        writes: WriteLog,
        notifies: Arc<Mutex<Vec<Vec<u8>>>>,
    }

    struct FakeConnection {
        state: FakeState,
    }

    impl BleConnection for FakeConnection {
        fn connected(&self) -> bool {
            true
        }
        fn discover(&self) -> Vec<ServiceInfo> {
            vec![ServiceInfo {
                uuid: SERVICE_UUID.to_string(),
                characteristics: vec![
                    CharInfo {
                        uuid: NOTIFY_UUID.to_string(),
                        properties: vec!["notify".into(), "read".into()],
                    },
                    CharInfo {
                        uuid: WRITE_UUID.to_string(),
                        properties: vec!["write-without-response".into(), "write".into()],
                    },
                ],
            }]
        }
        fn write(&mut self, char_uuid: &str, data: &[u8]) -> std::result::Result<(), String> {
            self.state
                .writes
                .lock()
                .unwrap()
                .push((char_uuid.to_string(), data.to_vec()));
            Ok(())
        }
        fn read(&mut self, _char_uuid: &str) -> std::result::Result<Vec<u8>, String> {
            Ok(vec![0; 6])
        }
        fn subscribe(
            &mut self,
            _char_uuid: &str,
            inbox: NotifyInbox,
        ) -> std::result::Result<(), String> {
            let pending: Vec<Vec<u8>> = self.state.notifies.lock().unwrap().drain(..).collect();
            let mut inbox = inbox.lock().unwrap();
            for frame in pending {
                inbox.push((NOTIFY_UUID.to_string(), frame));
            }
            Ok(())
        }
        fn disconnect(&mut self) {}
    }

    struct FakeTransport {
        state: FakeState,
        ads: Vec<ScanAd>,
    }

    impl BleTransport for FakeTransport {
        fn scan(&self) -> std::result::Result<Vec<ScanAd>, ProviderUnavailable> {
            Ok(self.ads.clone())
        }
        fn connect(
            &self,
            _address: &str,
        ) -> std::result::Result<Box<dyn BleConnection>, ProviderUnavailable> {
            Ok(Box::new(FakeConnection {
                state: self.state.clone(),
            }))
        }
    }

    fn joy_ad() -> ScanAd {
        ScanAd {
            address: "AA:BB:CC:DD:EE:FF".to_string(),
            name: DEVICE_NAME.to_string(),
            rssi: -57,
            fingerprint_services: vec![SERVICE_UUID.to_string()],
        }
    }

    fn provider_with_ad() -> (JoyProvider, FakeState) {
        let state = FakeState::default();
        let transport = FakeTransport {
            state: state.clone(),
            ads: vec![joy_ad()],
        };
        (
            JoyProvider::new(JoyConfig::default_enabled(), Arc::new(transport)),
            state,
        )
    }

    fn writes(state: &FakeState) -> Vec<Vec<u8>> {
        state
            .writes
            .lock()
            .unwrap()
            .iter()
            .map(|(_, b)| b.clone())
            .collect()
    }

    fn function_plan(strength: i64) -> AllowedOutput {
        AllowedOutput::Function {
            feature: "Vibrate".to_string(),
            strength,
            time_ms: 1000,
            toy: DEVICE_ID.to_string(),
            clamped: false,
        }
    }

    // ---- validation ------------------------------------------------

    #[test]
    fn validation_accel_decode_matches_seat_build() {
        // Seat build case: bytes for (1024, 512, 256) decode to
        // (-1.0, -0.5, 0.25) under (-x, -y, z)/1024.
        assert_eq!(
            decode_accel(&[0x00, 0x04, 0x00, 0x02, 0x00, 0x01]),
            Some((-1.0, -0.5, 0.25))
        );
    }

    #[test]
    fn validation_peak_hold_first_frame_matches_seat_build() {
        // Seat build: strength 65 -> target 255, decayed x0.88 ->
        // 224 (cast). Through the provider: unified 20 converts
        // to measured 65, so the first frame must also be 224.
        let mut codec = FrameCodec::new();
        assert_eq!(
            codec.frame_for_measured_strength(65.0),
            Some([224, LED_OFF])
        );
        let (provider, state) = provider_with_ad();
        provider.execute(&function_plan(20)).unwrap();
        assert_eq!(writes(&state), vec![vec![224, LED_OFF]]);
    }

    #[test]
    fn validation_decay_is_measured_per_frame() {
        let mut codec = FrameCodec::new();
        let first = codec.frame_for_measured_strength(65.0).unwrap()[0];
        let second = codec.frame_for_measured_strength(0.0).unwrap()[0];
        assert_eq!(first, 224);
        assert_eq!(second, (224.4f64 * DECAY) as u8);
        assert!(second < first);
    }

    #[test]
    fn validation_send_on_change_suppresses_unchanged_frame() {
        let mut codec = FrameCodec::new();
        assert_eq!(codec.frame_for_measured_strength(0.0), Some([0, LED_OFF]));
        assert_eq!(codec.frame_for_measured_strength(0.0), None);
    }

    #[test]
    fn validation_state_timeouts_are_the_measured_table() {
        assert_eq!(state_timeout_ms("Scan"), Some(100));
        assert_eq!(state_timeout_ms("Connect"), Some(500));
        assert_eq!(state_timeout_ms("RequestMTU"), Some(2000));
        assert_eq!(state_timeout_ms("Subscribe"), Some(100));
        assert_eq!(state_timeout_ms("ReadRSSI"), Some(2000));
        assert_eq!(state_timeout_ms("Disconnect"), Some(4000));
    }

    #[test]
    fn validation_discovery_verifies_and_reports_unmapped_channels() {
        let (provider, _state) = provider_with_ad();
        let devices = provider.discover().unwrap();
        assert_eq!(devices.len(), 1);
        let device = &devices[0];
        assert_eq!(device.id, DEVICE_ID);
        assert_eq!(device.provider, ProviderId::Joy);
        assert_eq!(device.battery, None);
        let vib = device
            .capabilities
            .iter()
            .find(|c| c.feature == "Vibrate")
            .unwrap();
        assert_eq!(vib.max, Some(20));
        for unmapped in ["Led", "Accelerometer"] {
            let cap = device
                .capabilities
                .iter()
                .find(|c| c.feature == unmapped)
                .unwrap();
            assert_eq!(cap.max, None, "{unmapped} stays unmapped");
        }
        let caps = device.caps();
        assert_eq!(caps.max_for("Vibrate"), Some(20));
        assert_eq!(caps.max_for("Led"), None);
        assert_eq!(caps.max_for("Accelerometer"), None);
        let diag = device.diagnostics.as_ref().unwrap();
        assert_eq!(diag["rssi"], -57);
        assert_eq!(diag["mtu"], MTU);
    }

    #[test]
    fn validation_led_formula_kept_as_data_matches_seat_build() {
        // Seat build LED burst case: ratio 1.0, progress 1.3,
        // burst -> 51. Kept as data only; the wire LED byte in
        // this landing is LED_OFF (see module docs).
        assert_eq!(led_byte_for_game_state(1.0, 1.3, true), 51);
        assert_eq!(led_byte_for_game_state(1.0, 1.3, false), 41); // f32 arithmetic of record: 1.3f32 - 0.3 < 1.0
    }

    #[test]
    fn validation_accel_drive_gains_and_average_proposal() {
        let (provider, state) = provider_with_ad();
        state
            .notifies
            .lock()
            .unwrap()
            .push(vec![0x00, 0x04, 0x00, 0x02, 0x00, 0x01]);
        // First sample: average is (0,0,0), cur (-1,-0.5,0.25) ->
        // drive (-150, -40, -20), every axis past the dead-zone.
        let proposal = provider.poll_accel().unwrap().unwrap();
        assert_eq!(proposal, (-150.0, -40.0, -20.0));
        assert_eq!(provider.latest_accel(), Some((-1.0, -0.5, 0.25)));
    }

    // ---- adversarial ----------------------------------------------

    #[test]
    fn adversarial_short_accel_frame_is_refused() {
        assert_eq!(decode_accel(&[1, 2, 3]), None);
        assert_eq!(decode_accel(&[]), None);
        let (provider, state) = provider_with_ad();
        state.notifies.lock().unwrap().push(vec![1, 2, 3]);
        let err = provider.poll_accel().unwrap_err();
        assert_eq!(err.code, ErrorCode::RequestInvalid);
        assert_eq!(provider.latest_accel(), None);
    }

    #[test]
    fn adversarial_planted_wrong_decay_does_not_match() {
        // PLANTED CONTROL: a x0.5-decay model must NOT match the
        // measured x0.88 frame (seat build planted control).
        let mut codec = FrameCodec::new();
        let frame = codec.frame_for_measured_strength(65.0).unwrap();
        assert_ne!(frame[0], (255.0f64 * 0.5) as u8);
        assert_eq!(frame[0], 224);
    }

    #[test]
    fn adversarial_dead_zone_drive_is_no_proposal() {
        assert_eq!(accel_drive((0.001, 0.0, 0.0), (0.0, 0.0, 0.0)), None);
        assert_eq!(accel_drive((0.0, 0.0, 0.0), (0.0, 0.0, 0.0)), None);
    }

    #[test]
    fn adversarial_unknown_state_is_refused() {
        assert_eq!(state_timeout_ms("Explode"), None);
    }

    #[test]
    fn adversarial_send_on_change_at_provider_level() {
        // (c) an unchanged frame is NOT re-sent; a changed frame is.
        let (provider, state) = provider_with_ad();
        provider.execute(&function_plan(0)).unwrap();
        provider.execute(&function_plan(0)).unwrap();
        assert_eq!(writes(&state).len(), 1, "unchanged frame not re-sent");
        provider.execute(&function_plan(20)).unwrap();
        let w = writes(&state);
        assert_eq!(w.len(), 2, "changed frame is sent");
        assert_eq!(w[1], vec![224, LED_OFF]);
    }

    #[test]
    fn adversarial_stop_writes_zero_even_when_send_on_change_would_suppress() {
        // (f) drive the codec to a sent zero frame (so a repeat
        // zero is exactly what send-on-change suppresses), then
        // stop: the zero frame must still be written.
        let (provider, state) = provider_with_ad();
        provider.execute(&function_plan(0)).unwrap();
        assert_eq!(writes(&state), vec![vec![0, LED_OFF]]);
        let sent = provider.zero().unwrap();
        assert!(sent);
        assert_eq!(
            writes(&state),
            vec![vec![0, LED_OFF], vec![0, LED_OFF]],
            "stop writes the zero frame unconditionally"
        );
        // And after nonzero output, stop zeroes it immediately.
        provider.execute(&function_plan(20)).unwrap();
        provider.zero().unwrap();
        let w = writes(&state);
        assert_eq!(w[w.len() - 1], vec![0, LED_OFF]);
        // No decay tail resurrects output after the stop.
        provider.execute(&function_plan(0)).unwrap();
        assert_eq!(
            writes(&state).len(),
            w.len(),
            "post-stop zero is the sent zero"
        );
    }

    #[test]
    fn adversarial_unmapped_features_refused_by_provider() {
        let (provider, state) = provider_with_ad();
        for feature in ["Led", "Accelerometer", "Rotate"] {
            let plan = AllowedOutput::Function {
                feature: feature.to_string(),
                strength: 5,
                time_ms: 1000,
                toy: DEVICE_ID.to_string(),
                clamped: false,
            };
            let err = provider.execute(&plan).unwrap_err();
            assert_eq!(err.code, ErrorCode::CapabilityUnsupported, "{feature}");
        }
        assert!(writes(&state).is_empty(), "a refused plan writes nothing");
    }

    #[test]
    fn adversarial_absent_peripheral_discovers_nothing_and_zero_is_local() {
        let state = FakeState::default();
        let transport = FakeTransport {
            state: state.clone(),
            ads: vec![],
        };
        let provider = JoyProvider::new(JoyConfig::default_enabled(), Arc::new(transport));
        assert_eq!(provider.discover().unwrap().len(), 0);
        assert!(!provider.zero().unwrap(), "no target: local zero only");
        assert!(writes(&state).is_empty());
    }

    #[test]
    fn adversarial_wrong_name_peripheral_is_not_this_device() {
        let state = FakeState::default();
        let mut ad = joy_ad();
        ad.name = "JoyAndAccelerometer-Clone".to_string();
        let transport = FakeTransport {
            state,
            ads: vec![ad],
        };
        let provider = JoyProvider::new(JoyConfig::default_enabled(), Arc::new(transport));
        assert_eq!(provider.discover().unwrap().len(), 0);
    }

    // ---- server-level gates (through the one decide() gate) -------

    mod server_gates {
        use super::*;
        use crate::config::Config;
        use crate::server::Server;
        use serde_json::{Value, json};

        fn call(server: &Server, name: &str, arguments: Value) -> Value {
            match server.dispatch_call(name, Some(arguments)) {
                Ok(result) => json!({"result": result}),
                Err((code, message)) => json!({"error": {"code": code, "message": message}}),
            }
        }

        fn payload(response: &Value) -> (Value, bool) {
            let result = &response["result"];
            let text = result["content"][0]["text"].as_str().expect("text content");
            (
                serde_json::from_str(text).unwrap(),
                result["isError"].as_bool().unwrap(),
            )
        }

        fn joy_server() -> (Server, FakeState) {
            let config = Config::from_toml_str("[joy]\nenabled = true\n").unwrap();
            let state = FakeState::default();
            let transport = FakeTransport {
                state: state.clone(),
                ads: vec![joy_ad()],
            };
            let provider = JoyProvider::new(config.joy.clone(), Arc::new(transport));
            let server = Server::new(config, None).with_joy(Box::new(provider));
            (server, state)
        }

        #[test]
        fn gate_over_ceiling_vibrate_is_refused_and_writes_nothing() {
            // (d) over-ceiling for this device: REFUSED with
            // over_ceiling, no frame written. Default ceiling 20.
            let (server, state) = joy_server();
            let (_, is_error) = payload(&call(&server, "lovense_arm", json!({})));
            assert!(!is_error, "arm must succeed with a joy target");
            let (body, is_error) = payload(&call(
                &server,
                "lovense_function",
                json!({"feature": "Vibrate", "strength": 21, "time_sec": 5, "device": DEVICE_ID}),
            ));
            assert!(is_error);
            assert_eq!(body["error"]["code"], "over_ceiling");
            assert!(
                writes(&state).is_empty(),
                "a refused request writes no frame"
            );
        }

        #[test]
        fn gate_disarmed_command_writes_nothing() {
            // (e) a command while disarmed writes nothing.
            let (server, state) = joy_server();
            let (body, is_error) = payload(&call(
                &server,
                "lovense_function",
                json!({"feature": "Vibrate", "strength": 10, "time_sec": 5, "device": DEVICE_ID}),
            ));
            assert!(is_error);
            assert_eq!(body["error"]["code"], "not_armed");
            assert!(writes(&state).is_empty());
        }

        #[test]
        fn gate_stop_writes_zero_frame_through_the_server() {
            // (f) at the server surface: output, then lovense_stop
            // writes the zero frame synchronously.
            let (server, state) = joy_server();
            let (_, is_error) = payload(&call(&server, "lovense_arm", json!({})));
            assert!(!is_error);
            let (_, is_error) = payload(&call(
                &server,
                "lovense_function",
                json!({"feature": "Vibrate", "strength": 20, "time_sec": 5, "device": DEVICE_ID}),
            ));
            assert!(!is_error);
            assert_eq!(writes(&state), vec![vec![224, LED_OFF]]);
            let (_, is_error) = payload(&call(&server, "lovense_stop", json!({})));
            assert!(!is_error);
            let w = writes(&state);
            assert_eq!(w[w.len() - 1], vec![0, LED_OFF], "stop zeroed the device");
        }

        #[test]
        fn gate_led_is_refused_by_name_through_the_server() {
            let (server, state) = joy_server();
            let (_, is_error) = payload(&call(&server, "lovense_arm", json!({})));
            assert!(!is_error);
            let (body, is_error) = payload(&call(
                &server,
                "lovense_function",
                json!({"feature": "Led", "strength": 5, "time_sec": 5, "device": DEVICE_ID}),
            ));
            assert!(is_error, "Led is not a gate feature / is unmapped: {body}");
            assert!(writes(&state).is_empty());
        }
    }
}
