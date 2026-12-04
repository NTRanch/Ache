//! The generic-BLE transport seam: the provider and the enrolment
//! wizard speak only to this interface — scan, connect, discover,
//! write, read, subscribe, disconnect — which is the shape BLE
//! itself presents. Rust landing of the lane's T2 transport model
//! (`provider/transport.py`), with the same two backend postures:
//!
//! - `LoopbackTransport` (ble_sim) wraps the T1 simulator's radio.
//!   It is the backend every gate in this crate runs against.
//! - [`UnavailableTransport`] is the real-BLE backend's posture in
//!   this build: no BLE stack is compiled in, so it runs the
//!   adapter check first and refuses with `provider_unavailable`,
//!   saying why — it never fakes a scan. Over-the-air operation is
//!   HELD-UNTESTED (tranche T6, real hardware); this type is the
//!   seam that tranche exercises, not a claim that it has run.

use std::fmt;
use std::sync::{Arc, Mutex};

/// The notification inbox a connection delivers to: the subscribing
/// side drains it. Notifications are inputs, never output authority.
pub type NotifyInbox = Arc<Mutex<Vec<(String, Vec<u8>)>>>;

/// A fresh, empty notification inbox.
pub fn new_inbox() -> NotifyInbox {
    Arc::new(Mutex::new(Vec::new()))
}

/// The typed transport refusal. `code` is always
/// `provider_unavailable`; the message says why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderUnavailable {
    pub message: String,
}

impl ProviderUnavailable {
    pub fn new(message: impl Into<String>) -> ProviderUnavailable {
        ProviderUnavailable {
            message: message.into(),
        }
    }

    pub fn code(&self) -> &'static str {
        "provider_unavailable"
    }
}

impl fmt::Display for ProviderUnavailable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "provider_unavailable: {}", self.message)
    }
}

impl std::error::Error for ProviderUnavailable {}

/// One scanned advertisement.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScanAd {
    pub address: String,
    pub name: String,
    pub rssi: i64,
    /// The session-identity fingerprint: advertised name plus the
    /// sorted service UUID set (the name is carried on the ad
    /// itself; this is the services half).
    pub fingerprint_services: Vec<String>,
}

/// One characteristic in a discovery result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CharInfo {
    pub uuid: String,
    pub properties: Vec<String>,
}

/// One service in a discovery result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServiceInfo {
    pub uuid: String,
    pub characteristics: Vec<CharInfo>,
}

/// One live connection to a peripheral. Method failures are link
/// failures, reported as messages; the enrolment wizard treats any
/// of them as a disconnect abort, the provider as
/// `provider_unavailable`.
pub trait BleConnection: Send {
    fn connected(&self) -> bool;
    fn discover(&self) -> Vec<ServiceInfo>;
    fn write(&mut self, char_uuid: &str, data: &[u8]) -> Result<(), String>;
    fn read(&mut self, char_uuid: &str) -> Result<Vec<u8>, String>;
    fn subscribe(&mut self, char_uuid: &str, inbox: NotifyInbox) -> Result<(), String>;
    fn disconnect(&mut self);
}

/// The transport seam itself.
pub trait BleTransport: Send + Sync {
    fn scan(&self) -> Result<Vec<ScanAd>, ProviderUnavailable>;
    fn connect(&self, address: &str) -> Result<Box<dyn BleConnection>, ProviderUnavailable>;
    /// End the current advertising session (rotating-address units
    /// present a new address afterwards). Only the loopback radio
    /// models sessions; a real stack has nothing to rotate, so the
    /// default is a no-op.
    fn rotate_advertising_sessions(&self) {}
    /// Advance the transport's logical clock, where it has one
    /// (the loopback radio). Real stacks run on wall time; the
    /// default is a no-op.
    fn tick(&self, _ticks: i64) {}
    /// The transport's logical clock, in ticks, for cadence-bound
    /// work (A2 telemetry: DESIGN.md §2's 30 s poll cadence is 30
    /// ticks on the loopback clock). The default has no clock: 0
    /// forever, so cadence-gated reads happen at the sanctioned
    /// points only (enumeration, arm) and never expire mid-session.
    fn now_ticks(&self) -> i64 {
        0
    }
}

/// The real-BLE backend's posture in this build: the adapter check
/// runs first, and every operation refuses honestly. Mirrors the
/// Python model's `BleakTransport`, with the second refusal
/// restated for this build: no BLE stack is compiled in at all, so
/// even with an adapter present the path is unimplemented here —
/// over-the-air transport is tranche T6.
pub struct UnavailableTransport;

impl UnavailableTransport {
    /// The first adapter under `/sys/class/bluetooth`, if any.
    pub fn find_adapter() -> Option<String> {
        let bt = std::path::Path::new("/sys/class/bluetooth");
        let entries = std::fs::read_dir(bt).ok()?;
        let mut names: Vec<String> = entries
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names.into_iter().next()
    }

    fn require_adapter(&self) -> Result<String, ProviderUnavailable> {
        Self::find_adapter().ok_or_else(|| {
            ProviderUnavailable::new(
                "no BLE adapter present (/sys/class/bluetooth absent or empty); \
                 the real-BLE backend is HELD-UNTESTED until the primo re-run \
                 (T1-RECORD.md)",
            )
        })
    }
}

impl BleTransport for UnavailableTransport {
    fn scan(&self) -> Result<Vec<ScanAd>, ProviderUnavailable> {
        self.require_adapter()?;
        Err(ProviderUnavailable::new(
            "no BLE backend is compiled into this build; the over-the-air \
             transport is tranche T6, not exercised here (HELD-UNTESTED)",
        ))
    }

    fn connect(&self, _address: &str) -> Result<Box<dyn BleConnection>, ProviderUnavailable> {
        self.require_adapter()?;
        Err(ProviderUnavailable::new(
            "no BLE backend is compiled into this build; the over-the-air \
             transport is tranche T6, not exercised here (HELD-UNTESTED)",
        ))
    }
}
