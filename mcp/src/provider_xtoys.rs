//! The XToys webhook provider (ache growth programme DESIGN §5.2;
//! custody ruled by the Owner 2026-11-30, Q2): the fourth provider
//! behind the one `decide()` gate, and the second whose transport
//! leaves the machine — commands relay through XToys' cloud to a
//! script the user runs in their XToys session, and the script drives
//! the toys paired there. The gate's authority is unchanged: this
//! provider executes [`AllowedOutput`] plans and nothing else,
//! exactly like the local providers; only the transport differs.
//!
//! Posture (DESIGN §5.2, binding):
//! - Opt-in and OFF by default. The provider exists in the surface
//!   only when `[xtoys] enabled = true`; a disabled provider is inert
//!   and says so.
//! - The webhook id (a bearer capability — XToys' own guidance is to
//!   treat it like a password) and the optional shared-webhook auth
//!   token are referenced by password-store path only. Values are
//!   loaded at runtime through [`SecretSource`], held only in memory,
//!   and never appear in logs, errors, or tool results: no error
//!   string in this module contains the relay URL, because the URL
//!   carries the id. An unloadable secret degrades to a structured
//!   `secret_unavailable`, never a panic or a fake success.
//! - Discovery is declared + probed, never enumerated. The webhook
//!   cannot enumerate XToys, so a device exists here only when it is
//!   declared in configuration (capabilities sourced from the
//!   device's Buttplug protocol definition / IoST record /
//!   manufacturer specification) AND the reference script's probe
//!   answer confirms a connected toy block with that slug. A declared
//!   device whose probe fails is absent — surfaced, never faked.
//! - Synchronous stop is WEAKENED by this transport, and this module
//!   says so wherever the claim could be read: on the local routes a
//!   stop is a synchronous zero (the zero is on the wire before the
//!   call answers). Here ache can synchronously *dispatch* the stop,
//!   but delivery crosses a third-party cloud relay and a browser
//!   tab. What this provider honestly offers is **synchronous
//!   dispatch with acknowledged zero**: `zero()` returns only after
//!   the script's ack or a bounded timeout; a timeout reports the
//!   failure and latches the route off (session-drop semantics)
//!   until a fresh probe succeeds. The probe note states the weaker
//!   form in words.
//! - Bounded durations are defended in depth: every function message
//!   carries `seconds` and the reference script auto-zeroes at
//!   expiry, and ache additionally schedules its own stop dispatch at
//!   the same bound. While output is active ache emits heartbeats
//!   inside the watchdog window; the script zeroes its toys if
//!   heartbeats cease, so a dead ache, a dead relay, or a dead tab
//!   each terminate output inside ~one watchdog window plus relay
//!   latency.
//! - No resume: a dropped socket, a failed probe, or a stop-ack
//!   timeout is a session drop for this route. Reconnect resumes
//!   nothing.
//! - Presets have no XToys equivalent; the gate refuses them against
//!   this provider's caps (presets flag false), exactly as on the
//!   Buttplug route.
//!
//! The reference script that implements the script side of this
//! contract ships in this repository (`xtoys/ache-bridge.js`, with
//! the wiring guide in `xtoys/README.md`) per the Owner's Q6 ruling
//! (2026-11-30): it is published in the ache repo, imported by the
//! Owner into their own XToys account as a private script.
//!
//! Wire shape (XToys Guide, `docs/tools/webhook.md`): one outbound
//! WebSocket to `wss://webhook.xtoys.app/<webhook-id>`; messages are
//! JSON objects with an `action` key and arbitrary key/value pairs;
//! the action vocabulary is the script author's, so ache's is fixed
//! by the table in DESIGN §5.2. Shared webhooks add an
//! `Authorization: Bearer <token>` handshake header. Outbound
//! (script → ache) messages exist only over the WebSocket and only
//! when the script's webhook block has "Script can send outbound
//! messages" enabled — the reference script requires it.

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::ErrorKind;
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tungstenite::Message;
use tungstenite::client::IntoClientRequest;
use tungstenite::stream::MaybeTlsStream;

use crate::config::{XtoysCapabilityDecl, XtoysConfig, XtoysDeviceDecl};
use crate::decide::{AllowedOutput, Feature};
use crate::error::{AcheError, ErrorCode, Result, err};
use crate::provider::{Capability, Device, DeviceProvider, ProviderId, ProviderProbe};
use crate::provider_server_api::SecretSource;
use crate::transport::RESPONSE_BYTES_MAX;

/// The XToys webhook relay base; the webhook id is the final path
/// segment, appended at connect time and never logged.
pub const XTOYS_WEBHOOK_BASE: &str = "wss://webhook.xtoys.app";
/// How long a probe waits for the script's answer before discovery
/// reports the route unreachable (the script is a browser tab behind
/// a cloud relay; the Server API provider's 10 s cloud figure is the
/// scale, halved because a live tab answers fast or not at all).
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(5);
/// How long `zero()` waits for the script's stop ack. The BLE
/// provider's 5 s zero bound is the model (DESIGN §5.2).
pub const ZERO_ACK_TIMEOUT: Duration = Duration::from_secs(5);
/// Read poll slice on the relay socket: short enough that waits
/// stay responsive to their deadlines.
const READ_POLL: Duration = Duration::from_millis(200);
/// The unified strength scale most features live on (decide.rs).
const UNIFIED_SCALE: i64 = 20;

// ------------------------------------------------------- message shape

/// One toy block the reference script reports for a probe: the slug
/// ache and the script agree on, the XToys block type, and whether
/// the block's toy is connected in the session right now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProbeBlock {
    pub slug: String,
    pub block: Option<String>,
    pub connected: bool,
}

fn probe_message(probe_id: &str) -> Value {
    json!({ "action": "ache_probe", "probe": probe_id })
}

fn function_message(slug: &str, feature: &str, percent: u8, duration_ms: i64) -> Value {
    json!({
        "action": "ache_function",
        "device": slug,
        "feature": feature,
        "strength": percent,
        "duration_ms": duration_ms,
    })
}

fn pattern_step_message(slug: &str, feature: &str, percent: u8) -> Value {
    json!({
        "action": "ache_pattern_step",
        "device": slug,
        "feature": feature,
        "strength": percent,
    })
}

fn stop_message(stop_id: &str, slug: Option<&str>) -> Value {
    match slug {
        Some(slug) => json!({ "action": "ache_stop", "stop": stop_id, "device": slug }),
        None => json!({ "action": "ache_stop", "stop": stop_id }),
    }
}

fn heartbeat_message() -> Value {
    json!({ "action": "ache_heartbeat" })
}

/// The script's probe answer, strictly parsed: the reply must answer
/// THIS probe (ids match), and every toy entry must carry a slug and
/// a connected flag. Anything else is `response_invalid` — a probe
/// answer is never invented or half-read.
fn parse_probe_reply(message: &Value, probe_id: &str) -> Result<Vec<ProbeBlock>> {
    let invalid = |why: &str| {
        err(
            ErrorCode::ResponseInvalid,
            format!("xtoys probe reply {why}"),
        )
    };
    if message.get("action").and_then(Value::as_str) != Some("ache_probe_reply") {
        return invalid("does not carry action ache_probe_reply");
    }
    if message.get("probe").and_then(Value::as_str) != Some(probe_id) {
        return invalid("answers a different probe id");
    }
    let Some(toys) = message.get("toys").and_then(Value::as_array) else {
        return invalid("carries no toys array");
    };
    let mut blocks = Vec::new();
    for toy in toys {
        let Some(slug) = toy.get("slug").and_then(Value::as_str) else {
            return invalid("carries a toy without a slug");
        };
        let Some(connected) = toy.get("connected").and_then(Value::as_bool) else {
            return invalid("carries a toy without a connected flag");
        };
        blocks.push(ProbeBlock {
            slug: slug.to_string(),
            block: toy.get("block").and_then(Value::as_str).map(str::to_string),
            connected,
        });
    }
    Ok(blocks)
}

fn is_stop_ack(message: &Value, stop_id: &str) -> bool {
    message.get("action").and_then(Value::as_str) == Some("ache_stop_ack")
        && message.get("stop").and_then(Value::as_str) == Some(stop_id)
}

/// A gate strength on a feature's unified scale, as the 0..=100
/// percent the script contract carries. Rounded to nearest; the
/// gate has already clamped the strength to the target's range.
fn function_percent(feature: &str, strength: i64) -> u8 {
    let api_max = Feature::from_action(feature).map_or(UNIFIED_SCALE, |f| i64::from(f.api_max));
    if api_max <= 0 {
        return 0;
    }
    ((strength.max(0) * 100 + api_max / 2) / api_max).clamp(0, 100) as u8
}

/// A pattern step strength (the pattern contract is the 0..=20
/// intensity scale), as a 0..=100 percent.
fn pattern_percent(strength: i64) -> u8 {
    (strength.max(0) * 100 / UNIFIED_SCALE).clamp(0, 100) as u8
}

// ------------------------------------------------------------ transport

/// The relay boundary, mockable like the Server API transport:
/// messages arrive fully formed (the provider builds them; no
/// implementation reshapes one) and implementations move them
/// exactly. Inbound messages are polled one at a time; matching
/// (probe ids, stop ids) is the provider's job.
pub trait XtoysTransport: Send + Sync {
    /// Send one ache → script message, connecting first if needed.
    fn send_message(&self, message: &Value) -> Result<()>;
    /// Take the next script → ache message, waiting at most `wait`.
    /// `Ok(None)` is a quiet timeout; a dead relay is a typed error.
    fn poll_message(&self, wait: Duration) -> Result<Option<Value>>;
    /// Drop the connection. The next send reconnects; nothing is
    /// resumed by reconnecting.
    fn disconnect(&self);
}

/// The loaded webhook credential pair. In memory only; deliberately
/// no `Debug`, so a stray format of the transport can never print
/// one. The id is a bearer capability and the token a password.
#[derive(Clone)]
struct WebhookCredentials {
    id: String,
    token: Option<String>,
}

type RelaySocket = tungstenite::WebSocket<MaybeTlsStream<TcpStream>>;

/// The production transport: one outbound WebSocket to the XToys
/// relay. It opens no listening socket — it is a client, like the
/// Server API provider, so the websocket-*server* exclusion
/// precedent is not disturbed.
pub struct WsTransport {
    base: String,
    secrets: Box<dyn SecretSource>,
    webhook_id_entry: String,
    auth_token_entry: Option<String>,
    credentials: Mutex<Option<WebhookCredentials>>,
    socket: Mutex<Option<RelaySocket>>,
}

impl WsTransport {
    pub fn new(config: &XtoysConfig, secrets: Box<dyn SecretSource>) -> WsTransport {
        WsTransport::with_base(XTOYS_WEBHOOK_BASE.to_string(), config, secrets)
    }

    fn with_base(
        base: String,
        config: &XtoysConfig,
        secrets: Box<dyn SecretSource>,
    ) -> WsTransport {
        WsTransport {
            base,
            secrets,
            webhook_id_entry: config.webhook_id_pass_entry.clone(),
            auth_token_entry: config.auth_token_pass_entry.clone(),
            credentials: Mutex::new(None),
            socket: Mutex::new(None),
        }
    }

    /// Load the webhook credentials, once, and hold them in memory.
    /// A failed load is NOT cached: the store may be unlocked later;
    /// each connect attempts at most one load, so there is no retry
    /// loop.
    fn credentials(&self) -> Result<WebhookCredentials> {
        let mut cached = self
            .credentials
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if let Some(credentials) = cached.as_ref() {
            return Ok(credentials.clone());
        }
        let credentials = WebhookCredentials {
            id: self.secrets.load(&self.webhook_id_entry)?,
            token: match &self.auth_token_entry {
                Some(entry) => Some(self.secrets.load(entry)?),
                None => None,
            },
        };
        *cached = Some(credentials.clone());
        Ok(credentials)
    }

    /// Connect the relay socket. Error strings name the stage, never
    /// the URL: the URL carries the webhook id.
    fn connect(&self) -> Result<RelaySocket> {
        let credentials = self.credentials()?;
        let url = format!("{}/{}", self.base, credentials.id);
        let secure = self.base.starts_with("wss://");
        let host_port = self
            .base
            .split("://")
            .nth(1)
            .filter(|rest| !rest.is_empty() && !rest.contains('/'))
            .ok_or_else(|| {
                AcheError::new(
                    ErrorCode::TargetUnreachable,
                    "xtoys relay base is malformed; nothing was sent",
                )
            })?;
        let address = host_port
            .to_socket_addrs()
            .map_err(|_| {
                AcheError::new(
                    ErrorCode::TargetUnreachable,
                    "xtoys relay host does not resolve; nothing was sent",
                )
            })?
            .next()
            .ok_or_else(|| {
                AcheError::new(
                    ErrorCode::TargetUnreachable,
                    "xtoys relay host does not resolve; nothing was sent",
                )
            })?;
        let stream =
            TcpStream::connect_timeout(&address, Duration::from_secs(10)).map_err(|_| {
                AcheError::new(
                    ErrorCode::TargetUnreachable,
                    "xtoys relay is unreachable; nothing was sent",
                )
            })?;
        let _ = stream.set_read_timeout(Some(READ_POLL));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));
        let _ = stream.set_nodelay(true);
        let mut request = url.into_client_request().map_err(|_| {
            AcheError::new(
                ErrorCode::TargetUnreachable,
                "xtoys relay request is malformed; nothing was sent",
            )
        })?;
        if let Some(token) = &credentials.token {
            let header = http::HeaderValue::from_str(&format!("Bearer {token}")).map_err(|_| {
                AcheError::new(
                    ErrorCode::SecretUnavailable,
                    "the stored xtoys auth token is not a usable header value",
                )
            })?;
            request
                .headers_mut()
                .insert(http::header::AUTHORIZATION, header);
        }
        let handshake = if secure {
            tungstenite::client_tls_with_config(request, stream, None, None)
                .map(|(socket, _response)| socket)
        } else {
            tungstenite::client(request, MaybeTlsStream::Plain(stream))
                .map(|(socket, _response)| socket)
        };
        handshake.map_err(|_| {
            AcheError::new(
                ErrorCode::TargetUnreachable,
                "xtoys relay handshake failed; nothing was sent",
            )
        })
    }

    fn with_socket<T>(&self, run: impl FnOnce(&mut RelaySocket) -> Result<T>) -> Result<T> {
        let mut slot = self
            .socket
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if slot.is_none() {
            *slot = Some(self.connect()?);
        }
        let socket = slot.as_mut().expect("socket connected above");
        match run(socket) {
            Ok(value) => Ok(value),
            Err(error) => {
                // A failed socket is dropped, never retried in place:
                // the next operation reconnects fresh and resumes
                // nothing.
                *slot = None;
                Err(error)
            }
        }
    }
}

impl XtoysTransport for WsTransport {
    fn send_message(&self, message: &Value) -> Result<()> {
        let text = message.to_string();
        self.with_socket(|socket| {
            socket.send(Message::Text(text.into())).map_err(|_| {
                AcheError::new(
                    ErrorCode::TargetUnreachable,
                    "xtoys relay send failed; the command was not delivered",
                )
            })
        })
    }

    fn poll_message(&self, wait: Duration) -> Result<Option<Value>> {
        let deadline = Instant::now() + wait;
        loop {
            let message = self.with_socket(|socket| match socket.read() {
                Ok(message) => Ok(Some(message)),
                Err(tungstenite::Error::Io(cause))
                    if matches!(cause.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) =>
                {
                    Ok(None)
                }
                Err(_) => err(
                    ErrorCode::TargetUnreachable,
                    "xtoys relay connection failed while waiting for the script",
                ),
            })?;
            match message {
                Some(Message::Text(text)) => {
                    if text.len() as u64 > RESPONSE_BYTES_MAX {
                        return err(
                            ErrorCode::ResponseInvalid,
                            "xtoys script message exceeds the size bound",
                        );
                    }
                    let value: Value = serde_json::from_str(&text).map_err(|cause| {
                        AcheError::new(
                            ErrorCode::ResponseInvalid,
                            format!("xtoys script message is not JSON: {cause}"),
                        )
                    })?;
                    return Ok(Some(value));
                }
                Some(Message::Close(_)) => {
                    self.disconnect();
                    return err(
                        ErrorCode::TargetUnreachable,
                        "xtoys relay closed the connection",
                    );
                }
                // Pings are answered inside tungstenite's read path;
                // binary and pong frames carry no script data.
                Some(_) => {}
                None => {
                    if Instant::now() >= deadline {
                        return Ok(None);
                    }
                }
            }
        }
    }

    fn disconnect(&self) {
        let mut slot = self
            .socket
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if let Some(mut socket) = slot.take() {
            let _ = socket.close(None);
        }
    }
}

// ------------------------------------------------------------- provider

/// What the provider is driving right now, for the scheduled stops,
/// the pattern runner, and the heartbeat. Generations supersede: a
/// new command for a device bumps its generation, and a scheduled
/// stop from an older generation does nothing.
#[derive(Default)]
struct Active {
    /// (slug, feature) → the device generation that started it.
    outputs: HashMap<(String, String), u64>,
    /// The running pattern's slug and cancel flag, if any.
    pattern: Option<(String, Arc<AtomicBool>)>,
    /// Per-device generation counters.
    generations: HashMap<String, u64>,
}

impl Active {
    fn bump_generation(&mut self, slug: &str) -> u64 {
        let generation = self.generations.entry(slug.to_string()).or_insert(0);
        *generation += 1;
        *generation
    }

    fn generation(&self, slug: &str) -> u64 {
        self.generations.get(slug).copied().unwrap_or(0)
    }

    fn any_output(&self) -> bool {
        !self.outputs.is_empty() || self.pattern.is_some()
    }
}

/// The XToys provider: declared devices, probe-confirmed over the
/// relay, gate plans executed as script actions. Constructed only
/// when the operator enabled it; the disabled case is an
/// [`crate::provider::InertProvider`], never a half-wired instance
/// of this type.
pub struct XtoysProvider {
    transport: Arc<dyn XtoysTransport>,
    declared: Vec<XtoysDeviceDecl>,
    watchdog_secs: u8,
    fixture: bool,
    probe_timeout: Duration,
    zero_timeout: Duration,
    confirmed: Mutex<HashSet<String>>,
    ever_confirmed: AtomicBool,
    degraded: Arc<AtomicBool>,
    active: Arc<Mutex<Active>>,
    heartbeat: Mutex<Option<Arc<AtomicBool>>>,
    ids: AtomicU64,
}

impl XtoysProvider {
    pub fn new(
        config: &XtoysConfig,
        transport: Arc<dyn XtoysTransport>,
        watchdog_secs: u8,
        fixture: bool,
    ) -> XtoysProvider {
        XtoysProvider {
            transport,
            declared: config.devices.clone(),
            watchdog_secs,
            fixture,
            probe_timeout: PROBE_TIMEOUT,
            zero_timeout: ZERO_ACK_TIMEOUT,
            confirmed: Mutex::new(HashSet::new()),
            ever_confirmed: AtomicBool::new(false),
            degraded: Arc::new(AtomicBool::new(false)),
            active: Arc::new(Mutex::new(Active::default())),
            heartbeat: Mutex::new(None),
            ids: AtomicU64::new(0),
        }
    }

    /// Shorten the probe / zero-ack waits. The production bounds are
    /// the constants; tests state their own rather than wait out a
    /// cloud-shaped timeout against a local fake.
    #[cfg(test)]
    #[must_use]
    pub fn with_timeouts(
        mut self,
        probe_timeout: Duration,
        zero_timeout: Duration,
    ) -> XtoysProvider {
        self.probe_timeout = probe_timeout;
        self.zero_timeout = zero_timeout;
        self
    }

    fn next_id(&self, kind: &str) -> String {
        let n = self.ids.fetch_add(1, Ordering::SeqCst);
        format!("ache-{kind}-{}-{n}", std::process::id())
    }

    fn degraded_error<T>(&self) -> Result<T> {
        err(
            ErrorCode::ProviderUnavailable,
            "xtoys route is latched off after a transport failure; \
             a successful probe (ache_devices) re-arms the route",
        )
    }

    /// The heartbeat cadence: inside the watchdog window with margin
    /// (the script zeroes its toys when heartbeats cease), clamped
    /// so a 60 s watchdog does not stretch it and a 1 s watchdog
    /// still fits.
    fn heartbeat_interval(&self) -> Duration {
        Duration::from_millis((u64::from(self.watchdog_secs) * 400).clamp(200, 2000))
    }

    /// Start the heartbeat thread if output is active and none is
    /// running. The thread owns itself: it exits when output ends,
    /// and signals through its stop flag, which the provider reaps
    /// on the next kick.
    fn kick_heartbeat(&self) {
        let mut slot = self
            .heartbeat
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if slot.is_some() {
            return;
        }
        let stop = Arc::new(AtomicBool::new(false));
        *slot = Some(stop.clone());
        let transport = self.transport.clone();
        let active = self.active.clone();
        let degraded = self.degraded.clone();
        let interval = self.heartbeat_interval();
        let thread_stop = stop.clone();
        let spawned = std::thread::Builder::new()
            .name("ache-xtoys-heartbeat".into())
            .spawn(move || {
                loop {
                    std::thread::sleep(interval);
                    if thread_stop.load(Ordering::SeqCst) {
                        return;
                    }
                    let any = active
                        .lock()
                        .unwrap_or_else(|poison| poison.into_inner())
                        .any_output();
                    if !any {
                        thread_stop.store(true, Ordering::SeqCst);
                        return;
                    }
                    if transport.send_message(&heartbeat_message()).is_err() {
                        // Output is (believed) active and ache can no
                        // longer reach the script: the script's
                        // dead-man switch is now the only thing that
                        // ends it, inside its heartbeat window. Latch
                        // the route off and stop beating.
                        degraded.store(true, Ordering::SeqCst);
                        thread_stop.store(true, Ordering::SeqCst);
                        return;
                    }
                }
            });
        if spawned.is_err() {
            *slot = None;
        }
    }

    /// Reap a finished heartbeat thread's slot, if it signalled exit.
    fn reap_heartbeat(&self) {
        let mut slot = self
            .heartbeat
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if let Some(stop) = slot.as_ref()
            && stop.load(Ordering::SeqCst)
        {
            *slot = None;
        }
    }

    /// Schedule ache's own stop dispatch for one function at its
    /// gate bound (the script auto-zeroes too — defence in depth,
    /// DESIGN §5.2). Superseded generations do nothing.
    fn schedule_stop(&self, slug: String, feature: String, generation: u64, time_ms: i64) {
        let transport = self.transport.clone();
        let active = self.active.clone();
        let stop_id = self.next_id("stop");
        let wait = Duration::from_millis(u64::try_from(time_ms).unwrap_or(0));
        let _ = std::thread::Builder::new()
            .name("ache-xtoys-scheduled-stop".into())
            .spawn(move || {
                let deadline = Instant::now() + wait;
                loop {
                    let now = Instant::now();
                    if now >= deadline {
                        break;
                    }
                    std::thread::sleep((deadline - now).min(Duration::from_millis(100)));
                }
                let mut active = active.lock().unwrap_or_else(|poison| poison.into_inner());
                if active.generation(&slug) != generation {
                    return;
                }
                if active.outputs.remove(&(slug.clone(), feature)).is_none() {
                    return;
                }
                drop(active);
                let _ = transport.send_message(&stop_message(&stop_id, Some(&slug)));
            });
    }

    /// Run the probe handshake and return the confirmed blocks. A
    /// successful probe clears the degraded latch (the design's
    /// "latched off until a fresh probe" — this is the fresh probe).
    fn probe_handshake(&self) -> Result<Vec<ProbeBlock>> {
        let probe_id = self.next_id("probe");
        self.transport.send_message(&probe_message(&probe_id))?;
        let deadline = Instant::now() + self.probe_timeout;
        loop {
            let now = Instant::now();
            if now >= deadline {
                return err(
                    ErrorCode::TargetUnreachable,
                    "the xtoys reference script did not answer the probe; \
                     is the script running with outbound messages enabled?",
                );
            }
            match self.transport.poll_message(deadline - now)? {
                Some(message) => {
                    if message.get("action").and_then(Value::as_str) == Some("ache_probe_reply") {
                        let blocks = parse_probe_reply(&message, &probe_id)?;
                        self.degraded.store(false, Ordering::SeqCst);
                        return Ok(blocks);
                    }
                    // Other inbound traffic (a late stop ack) is not
                    // this probe's answer; keep waiting for it.
                }
                None => {
                    return err(
                        ErrorCode::TargetUnreachable,
                        "the xtoys reference script did not answer the probe; \
                         is the script running with outbound messages enabled?",
                    );
                }
            }
        }
    }

    /// Build the unified device for one confirmed declaration.
    fn declared_device(&self, decl: &XtoysDeviceDecl, block: Option<&str>) -> Device {
        let capabilities = decl
            .capabilities
            .iter()
            .map(|cap: &XtoysCapabilityDecl| Capability {
                feature: cap.feature.clone(),
                max: cap.max,
                native: format!("xtoys:{}", cap.feature),
                steps: None,
            })
            .collect();
        let class_marks = if decl.class_e {
            vec![json!({
                "class": "E",
                "label": "Class E (electrical)",
                "waveform_documented": decl.waveform_documented,
                "advisory": "SAFETY-ADVISORY-CLASS-E.md",
                "note": "ache ceilings are percentages of a device-reported maximum; \
                         for electrical output that percentage does not model \
                         electrical safety",
            })]
        } else {
            Vec::new()
        };
        Device {
            id: format!("xtoys:{}", decl.slug),
            provider: ProviderId::Xtoys,
            name: decl.name.clone(),
            kind: block.map(str::to_string).or_else(|| decl.kind.clone()),
            battery: None,
            capabilities,
            capability_source: if self.fixture { "fixture" } else { "declared" },
            class_marks,
            diagnostics: None,
        }
    }

    fn cancel_pattern(&self) {
        let mut active = self
            .active
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if let Some((_, cancel)) = active.pattern.take() {
            cancel.store(true, Ordering::SeqCst);
        }
    }
}

impl DeviceProvider for XtoysProvider {
    fn probe(&self) -> ProviderProbe {
        if self.fixture {
            return ProviderProbe {
                provider: ProviderId::Xtoys,
                state: "mock",
                available: true,
                note: "fixture transport: declared fixture devices only; \
                       no relay, script, or device is contacted"
                    .to_string(),
            };
        }
        if self.declared.is_empty() {
            return ProviderProbe {
                provider: ProviderId::Xtoys,
                state: "unconfigured",
                available: false,
                note: "xtoys provider is enabled but declares no devices; \
                       declare [[xtoys.device]] entries to serve this route"
                    .to_string(),
            };
        }
        if self.degraded.load(Ordering::SeqCst) {
            return ProviderProbe {
                provider: ProviderId::Xtoys,
                state: "unavailable",
                available: false,
                note: "xtoys route is latched off after a transport failure; \
                       a successful probe (ache_devices) re-arms the route"
                    .to_string(),
            };
        }
        ProviderProbe {
            provider: ProviderId::Xtoys,
            state: "ready",
            available: true,
            note: format!(
                "xtoys enabled: {} declared device(s), confirmed by the reference \
                 script's probe over the XToys cloud relay; the webhook id is \
                 loaded from the password store at first use. Stop on this \
                 route is synchronous dispatch with acknowledged zero over a \
                 third-party relay — NOT a synchronous zero (DESIGN §5.2)",
                self.declared.len()
            ),
        }
    }

    fn discover(&self) -> Result<Vec<Device>> {
        let blocks = self.probe_handshake()?;
        let confirmed: HashSet<String> = blocks
            .iter()
            .filter(|block| block.connected)
            .map(|block| block.slug.clone())
            .collect();
        let mut devices = Vec::new();
        for decl in &self.declared {
            if confirmed.contains(&decl.slug) {
                let block = blocks
                    .iter()
                    .find(|block| block.slug == decl.slug)
                    .and_then(|block| block.block.as_deref());
                devices.push(self.declared_device(decl, block));
            }
        }
        let mut slot = self
            .confirmed
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        *slot = devices
            .iter()
            .map(|device| device.id.trim_start_matches("xtoys:").to_string())
            .collect();
        if !devices.is_empty() {
            self.ever_confirmed.store(true, Ordering::SeqCst);
        }
        Ok(devices)
    }

    fn execute(&self, plan: &AllowedOutput) -> Result<()> {
        match plan {
            AllowedOutput::Stop => {
                self.zero()?;
                Ok(())
            }
            AllowedOutput::Preset { .. } => err(
                ErrorCode::CapabilityUnsupported,
                "presets are built into the Lovense Remote app; xtoys has no presets",
            ),
            AllowedOutput::Function {
                feature,
                strength,
                time_ms,
                toy,
                ..
            } => {
                if self.degraded.load(Ordering::SeqCst) {
                    return self.degraded_error();
                }
                let Some(slug) = toy.strip_prefix("xtoys:") else {
                    return err(
                        ErrorCode::DeviceNotFound,
                        format!("no xtoys device {toy:?} is present"),
                    );
                };
                let slug = slug.to_string();
                if !self
                    .confirmed
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner())
                    .contains(&slug)
                {
                    return err(
                        ErrorCode::DeviceNotFound,
                        format!(
                            "xtoys device {slug:?} is not probe-confirmed; \
                             run ache_devices so the script can confirm it"
                        ),
                    );
                }
                // A new command supersedes this device's pattern and
                // its pending scheduled stops.
                self.cancel_pattern();
                let generation = {
                    let mut active = self
                        .active
                        .lock()
                        .unwrap_or_else(|poison| poison.into_inner());
                    active.bump_generation(&slug)
                };
                let percent = function_percent(feature, *strength);
                self.transport
                    .send_message(&function_message(&slug, feature, percent, *time_ms))?;
                {
                    let mut active = self
                        .active
                        .lock()
                        .unwrap_or_else(|poison| poison.into_inner());
                    if percent == 0 {
                        active.outputs.remove(&(slug.clone(), feature.clone()));
                    } else {
                        active
                            .outputs
                            .insert((slug.clone(), feature.clone()), generation);
                    }
                }
                if percent > 0 {
                    self.schedule_stop(slug, feature.clone(), generation, *time_ms);
                    self.reap_heartbeat();
                    self.kick_heartbeat();
                }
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
                if self.degraded.load(Ordering::SeqCst) {
                    return self.degraded_error();
                }
                let Some(slug) = toy.strip_prefix("xtoys:") else {
                    return err(
                        ErrorCode::DeviceNotFound,
                        format!("no xtoys device {toy:?} is present"),
                    );
                };
                let slug = slug.to_string();
                let Some(decl) = self.declared.iter().find(|decl| decl.slug == slug) else {
                    return err(
                        ErrorCode::DeviceNotFound,
                        format!("no xtoys device {slug:?} is present"),
                    );
                };
                if !self
                    .confirmed
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner())
                    .contains(&slug)
                {
                    return err(
                        ErrorCode::DeviceNotFound,
                        format!(
                            "xtoys device {slug:?} is not probe-confirmed; \
                             run ache_devices so the script can confirm it"
                        ),
                    );
                }
                // The features this pattern drives: the named
                // letters, or every mapped feature the declaration
                // offers when unnamed (the Buttplug rule).
                let driven: Vec<String> = if features.is_empty() {
                    decl.capabilities
                        .iter()
                        .filter(|cap| cap.max.is_some() && cap.feature != "All")
                        .map(|cap| cap.feature.clone())
                        .collect()
                } else {
                    features
                        .bytes()
                        .filter_map(crate::decide::pattern_letter_action)
                        .map(str::to_string)
                        .collect()
                };
                if driven.is_empty() {
                    return err(
                        ErrorCode::CapabilityUnsupported,
                        "the device offers no function a pattern can drive",
                    );
                }
                self.cancel_pattern();
                let generation = {
                    let mut active = self
                        .active
                        .lock()
                        .unwrap_or_else(|poison| poison.into_inner());
                    active.bump_generation(&slug)
                };
                let cancel = Arc::new(AtomicBool::new(false));
                {
                    let mut active = self
                        .active
                        .lock()
                        .unwrap_or_else(|poison| poison.into_inner());
                    active.pattern = Some((slug.clone(), cancel.clone()));
                    for feature in &driven {
                        active
                            .outputs
                            .insert((slug.clone(), feature.clone()), generation);
                    }
                }
                let transport = self.transport.clone();
                let active = self.active.clone();
                let stop_id = self.next_id("stop");
                let strengths = strengths.clone();
                let interval = Duration::from_millis(u64::try_from(*interval_ms).unwrap_or(0));
                let deadline = Duration::from_millis(u64::try_from(*time_ms).unwrap_or(0));
                let slug_run = slug.clone();
                let driven_run = driven.clone();
                let spawned = std::thread::Builder::new()
                    .name("ache-xtoys-pattern".into())
                    .spawn(move || {
                        let started = Instant::now();
                        let mut step = 0usize;
                        'steps: loop {
                            if cancel.load(Ordering::SeqCst) {
                                return;
                            }
                            let strength = strengths[step % strengths.len()];
                            let percent = pattern_percent(strength);
                            for feature in &driven_run {
                                if transport
                                    .send_message(&pattern_step_message(
                                        &slug_run, feature, percent,
                                    ))
                                    .is_err()
                                {
                                    break 'steps;
                                }
                            }
                            step += 1;
                            // Sleep the interval in slices so a stop
                            // lands promptly; never run past the
                            // gate's deadline.
                            let step_end = Instant::now() + interval;
                            loop {
                                if cancel.load(Ordering::SeqCst) {
                                    return;
                                }
                                let now = Instant::now();
                                if now >= step_end || started.elapsed() >= deadline {
                                    break;
                                }
                                std::thread::sleep((step_end - now).min(Duration::from_millis(10)));
                            }
                            if started.elapsed() >= deadline {
                                break;
                            }
                        }
                        // A pattern ends by zeroing what it drove —
                        // unless a stop or a newer command already
                        // superseded it (the cancel flag is set in
                        // both cases, and both send their own stop).
                        if cancel.load(Ordering::SeqCst) {
                            return;
                        }
                        let mut active = active.lock().unwrap_or_else(|poison| poison.into_inner());
                        if active.generation(&slug_run) == generation {
                            active.pattern = None;
                            for feature in &driven_run {
                                active.outputs.remove(&(slug_run.clone(), feature.clone()));
                            }
                            drop(active);
                            let _ =
                                transport.send_message(&stop_message(&stop_id, Some(&slug_run)));
                        }
                    });
                if spawned.is_err() {
                    let mut active = self
                        .active
                        .lock()
                        .unwrap_or_else(|poison| poison.into_inner());
                    active.pattern = None;
                    for feature in &driven {
                        active.outputs.remove(&(slug.clone(), feature.clone()));
                    }
                    return err(
                        ErrorCode::ProviderUnavailable,
                        "the xtoys pattern runner could not start; nothing was sent",
                    );
                }
                self.reap_heartbeat();
                self.kick_heartbeat();
                Ok(())
            }
        }
    }

    fn zero(&self) -> Result<bool> {
        self.cancel_pattern();
        let had_output = {
            let mut active = self
                .active
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            let had = active.any_output();
            active.outputs.clear();
            active.pattern = None;
            // Supersede every pending scheduled stop.
            let slugs: Vec<String> = active.generations.keys().cloned().collect();
            for slug in slugs {
                active.bump_generation(&slug);
            }
            had
        };
        if !had_output && !self.ever_confirmed.load(Ordering::SeqCst) {
            // Nothing was ever started through this provider, so
            // there is no target to zero: the local zero still stands.
            // A clean `Ok(false)`, never an error on the panic path
            // (the Server API provider's rule).
            return Ok(false);
        }
        // Synchronous dispatch, acknowledged zero (DESIGN §5.2): the
        // ack — not the send — is what confirms the zero, inside a
        // bounded wait. A timeout is reported as the failure it is
        // and latches the route off; it is never dressed as a
        // synchronous zero.
        let stop_id = self.next_id("stop");
        self.transport.send_message(&stop_message(&stop_id, None))?;
        let deadline = Instant::now() + self.zero_timeout;
        loop {
            let now = Instant::now();
            if now >= deadline {
                self.degraded.store(true, Ordering::SeqCst);
                self.transport.disconnect();
                return err(
                    ErrorCode::TargetUnreachable,
                    "the xtoys stop was dispatched but NOT acknowledged within \
                     the bound; the zero is unconfirmed and the route is \
                     latched off until a fresh probe",
                );
            }
            match self.transport.poll_message(deadline - now)? {
                Some(message) => {
                    if is_stop_ack(&message, &stop_id) {
                        return Ok(true);
                    }
                }
                None => {
                    self.degraded.store(true, Ordering::SeqCst);
                    self.transport.disconnect();
                    return err(
                        ErrorCode::TargetUnreachable,
                        "the xtoys stop was dispatched but NOT acknowledged within \
                         the bound; the zero is unconfirmed and the route is \
                         latched off until a fresh probe",
                    );
                }
            }
        }
    }
}

// ------------------------------------------------------ fixture (mock)

/// The fixture transport: an in-process reference-script peer for
/// tests and mock mode. It answers probes with its configured
/// blocks, acks stops (unless told not to), records every message it
/// is handed, and can inject send failures for the session-drop
/// path. Labelled fixture everywhere its data appears; it contacts
/// nothing.
#[derive(Clone)]
pub struct FakeXtoysTransport {
    sent: Arc<Mutex<Vec<Value>>>,
    blocks: Arc<Mutex<Vec<ProbeBlock>>>,
    inbox: Arc<Mutex<VecDeque<Value>>>,
    ack_stops: Arc<AtomicBool>,
    answer_probes: Arc<AtomicBool>,
    fail_sends: Arc<AtomicBool>,
    probe_reply_override: Arc<Mutex<Option<Value>>>,
}

impl Default for FakeXtoysTransport {
    fn default() -> FakeXtoysTransport {
        FakeXtoysTransport::new()
    }
}

impl FakeXtoysTransport {
    pub fn new() -> FakeXtoysTransport {
        FakeXtoysTransport {
            sent: Arc::new(Mutex::new(Vec::new())),
            blocks: Arc::new(Mutex::new(Vec::new())),
            inbox: Arc::new(Mutex::new(VecDeque::new())),
            ack_stops: Arc::new(AtomicBool::new(true)),
            answer_probes: Arc::new(AtomicBool::new(true)),
            fail_sends: Arc::new(AtomicBool::new(false)),
            probe_reply_override: Arc::new(Mutex::new(None)),
        }
    }

    /// The toy blocks the fake script hosts.
    pub fn set_blocks(&self, blocks: Vec<ProbeBlock>) {
        *self
            .blocks
            .lock()
            .unwrap_or_else(|poison| poison.into_inner()) = blocks;
    }

    /// Every message the provider has sent, in order.
    #[cfg(test)]
    pub fn sent(&self) -> Vec<Value> {
        self.sent
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone()
    }

    /// Stop acking stops (the unacknowledged-zero path).
    #[cfg(test)]
    pub fn set_ack_stops(&self, ack: bool) {
        self.ack_stops.store(ack, Ordering::SeqCst);
    }

    /// Stop answering probes (the script-absent path).
    #[cfg(test)]
    pub fn set_answer_probes(&self, answer: bool) {
        self.answer_probes.store(answer, Ordering::SeqCst);
    }

    /// Fail every send (the relay-unreachable path).
    #[cfg(test)]
    pub fn set_fail_sends(&self, fail: bool) {
        self.fail_sends.store(fail, Ordering::SeqCst);
    }

    /// Answer probes with this exact (malformed) message instead of
    /// a well-formed reply.
    #[cfg(test)]
    pub fn set_probe_reply_override(&self, reply: Option<Value>) {
        *self
            .probe_reply_override
            .lock()
            .unwrap_or_else(|poison| poison.into_inner()) = reply;
    }
}

impl XtoysTransport for FakeXtoysTransport {
    fn send_message(&self, message: &Value) -> Result<()> {
        if self.fail_sends.load(Ordering::SeqCst) {
            return err(
                ErrorCode::TargetUnreachable,
                "fixture transport: sends are injected to fail",
            );
        }
        self.sent
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .push(message.clone());
        match message.get("action").and_then(Value::as_str) {
            Some("ache_probe") => {
                if self.answer_probes.load(Ordering::SeqCst) {
                    let reply = self
                        .probe_reply_override
                        .lock()
                        .unwrap_or_else(|poison| poison.into_inner())
                        .clone()
                        .unwrap_or_else(|| {
                            let blocks = self
                                .blocks
                                .lock()
                                .unwrap_or_else(|poison| poison.into_inner());
                            json!({
                                "action": "ache_probe_reply",
                                "probe": message.get("probe").cloned().unwrap_or(Value::Null),
                                "toys": blocks.iter().map(|block| json!({
                                    "slug": block.slug,
                                    "block": block.block,
                                    "connected": block.connected,
                                })).collect::<Vec<_>>(),
                            })
                        });
                    self.inbox
                        .lock()
                        .unwrap_or_else(|poison| poison.into_inner())
                        .push_back(reply);
                }
            }
            Some("ache_stop") if self.ack_stops.load(Ordering::SeqCst) => {
                let ack = json!({
                    "action": "ache_stop_ack",
                    "stop": message.get("stop").cloned().unwrap_or(Value::Null),
                });
                self.inbox
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner())
                    .push_back(ack);
            }
            Some("ache_stop") => {}
            _ => {}
        }
        Ok(())
    }

    fn poll_message(&self, wait: Duration) -> Result<Option<Value>> {
        let deadline = Instant::now() + wait;
        loop {
            if let Some(message) = self
                .inbox
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .pop_front()
            {
                return Ok(Some(message));
            }
            if Instant::now() >= deadline {
                return Ok(None);
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn disconnect(&self) {}
}

// ---------------------------------------------------------------- tests

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::provider_server_api::FixtureSecretSource;
    use std::net::TcpListener;

    fn config() -> XtoysConfig {
        Config::from_toml_str(
            "[xtoys]\nenabled = true\n\
             [[xtoys.device]]\nslug = \"lush-4\"\nname = \"Lush 4\"\n\
             [[xtoys.device.capability]]\nfeature = \"Vibrate\"\nmax = 20\n\
             [[xtoys.device.capability]]\nfeature = \"Pump\"\nmax = 3\n\
             [[xtoys.device]]\nslug = \"estim-unit\"\nname = \"EStim Unit\"\nclass_e = true\n\
             [[xtoys.device.capability]]\nfeature = \"Shock\"\n",
        )
        .unwrap()
        .xtoys
    }

    fn provider(fake: &FakeXtoysTransport) -> XtoysProvider {
        XtoysProvider::new(&config(), Arc::new(fake.clone()), 1, false)
            .with_timeouts(Duration::from_millis(400), Duration::from_millis(400))
    }

    fn block(slug: &str, connected: bool) -> ProbeBlock {
        ProbeBlock {
            slug: slug.to_string(),
            block: Some("Vibrator".to_string()),
            connected,
        }
    }

    fn function(feature: &str, strength: i64, time_ms: i64, toy: &str) -> AllowedOutput {
        AllowedOutput::Function {
            feature: feature.to_string(),
            strength,
            time_ms,
            toy: toy.to_string(),
            clamped: false,
        }
    }

    fn sent_actions(fake: &FakeXtoysTransport) -> Vec<String> {
        fake.sent()
            .iter()
            .filter_map(|m| m.get("action").and_then(Value::as_str).map(str::to_string))
            .collect()
    }

    fn wait_for(what: &str, mut condition: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if condition() {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("timed out waiting for {what}");
    }

    #[test]
    fn message_shapes_are_the_design_contract() {
        assert_eq!(
            probe_message("p1"),
            json!({ "action": "ache_probe", "probe": "p1" })
        );
        assert_eq!(
            function_message("lush-4", "Vibrate", 50, 30_000),
            json!({
                "action": "ache_function", "device": "lush-4",
                "feature": "Vibrate", "strength": 50, "duration_ms": 30_000,
            })
        );
        assert_eq!(
            pattern_step_message("lush-4", "Vibrate", 75),
            json!({
                "action": "ache_pattern_step", "device": "lush-4",
                "feature": "Vibrate", "strength": 75,
            })
        );
        // A stop with no device is the global zero; with a device it
        // is that block's zero. The distinction is the contract.
        assert_eq!(
            stop_message("s1", None),
            json!({ "action": "ache_stop", "stop": "s1" })
        );
        assert_eq!(
            stop_message("s1", Some("lush-4")),
            json!({ "action": "ache_stop", "stop": "s1", "device": "lush-4" })
        );
        assert_eq!(heartbeat_message(), json!({ "action": "ache_heartbeat" }));
    }

    #[test]
    fn percent_conversion_uses_each_features_api_max() {
        assert_eq!(function_percent("Vibrate", 10), 50);
        assert_eq!(function_percent("Vibrate", 20), 100);
        assert_eq!(function_percent("Vibrate", 0), 0);
        // Pump's API max is 3: full strength is 100%, not 15%.
        assert_eq!(function_percent("Pump", 3), 100);
        assert_eq!(function_percent("Pump", 1), 33);
        assert_eq!(function_percent("Pump", 2), 67);
        // Stroke's API max is 100: the percent is the strength.
        assert_eq!(function_percent("Stroke", 42), 42);
        // Pattern steps live on the 0..=20 contract scale.
        assert_eq!(pattern_percent(10), 50);
        assert_eq!(pattern_percent(20), 100);
        assert_eq!(pattern_percent(0), 0);
    }

    #[test]
    fn probe_reply_parsing_is_strict() {
        let good = json!({
            "action": "ache_probe_reply", "probe": "p1",
            "toys": [{ "slug": "lush-4", "block": "Vibrator", "connected": true }],
        });
        let blocks = parse_probe_reply(&good, "p1").unwrap();
        assert_eq!(blocks.len(), 1);
        assert!(blocks[0].connected);
        // Wrong probe id, missing toys, missing connected: all
        // response_invalid, never half-read.
        for bad in [
            json!({ "action": "ache_probe_reply", "probe": "other", "toys": [] }),
            json!({ "action": "ache_probe_reply", "probe": "p1" }),
            json!({ "action": "ache_probe_reply", "probe": "p1", "toys": [{ "slug": "x" }] }),
            json!({ "action": "something_else", "probe": "p1", "toys": [] }),
        ] {
            assert_eq!(
                parse_probe_reply(&bad, "p1").unwrap_err().code,
                ErrorCode::ResponseInvalid,
                "{bad}"
            );
        }
    }

    #[test]
    fn discovery_is_declared_and_probe_confirmed_only() {
        let fake = FakeXtoysTransport::new();
        fake.set_blocks(vec![
            block("lush-4", true),
            block("estim-unit", false), // declared, script hosts it, toy off
            block("stranger", true),    // script hosts it, never declared
        ]);
        let provider = provider(&fake);
        let devices = provider.discover().unwrap();
        // Exactly the declared ∩ connected device exists.
        assert_eq!(devices.len(), 1);
        let lush = &devices[0];
        assert_eq!(lush.id, "xtoys:lush-4");
        assert_eq!(lush.provider, ProviderId::Xtoys);
        assert_eq!(lush.capability_source, "declared");
        assert_eq!(lush.caps().max_for("Vibrate"), Some(20));
        assert_eq!(lush.caps().max_for("Pump"), Some(3));
        assert!(lush.class_marks.is_empty());
        assert!(lush.to_json().get("class_marks").is_none());

        // The Class E device, once connected, carries its mark and
        // its unmapped capability (the gate refuses Shock by name).
        fake.set_blocks(vec![block("lush-4", true), block("estim-unit", true)]);
        let devices = provider.discover().unwrap();
        assert_eq!(devices.len(), 2);
        let estim = devices.iter().find(|d| d.id == "xtoys:estim-unit").unwrap();
        assert_eq!(estim.class_marks.len(), 1);
        assert_eq!(estim.class_marks[0]["class"], "E");
        assert_eq!(estim.class_marks[0]["waveform_documented"], false);
        assert_eq!(
            estim.to_json()["class_marks"][0]["advisory"],
            "SAFETY-ADVISORY-CLASS-E.md"
        );
        assert_eq!(estim.caps().max_for("Shock"), None);
    }

    #[test]
    fn probe_unanswered_is_target_unreachable_never_an_empty_list() {
        let fake = FakeXtoysTransport::new();
        fake.set_answer_probes(false);
        let provider = provider(&fake);
        assert_eq!(
            provider.discover().unwrap_err().code,
            ErrorCode::TargetUnreachable
        );
    }

    #[test]
    fn malformed_probe_reply_is_response_invalid() {
        let fake = FakeXtoysTransport::new();
        fake.set_probe_reply_override(Some(json!({
            "action": "ache_probe_reply", "probe": "not-ours", "toys": [],
        })));
        let provider = provider(&fake);
        assert_eq!(
            provider.discover().unwrap_err().code,
            ErrorCode::ResponseInvalid
        );
    }

    #[test]
    fn relay_send_failure_is_typed_not_a_fake_empty_discovery() {
        let fake = FakeXtoysTransport::new();
        fake.set_fail_sends(true);
        let provider = provider(&fake);
        assert_eq!(
            provider.discover().unwrap_err().code,
            ErrorCode::TargetUnreachable
        );
    }

    #[test]
    fn function_sends_contract_payload_and_scheduled_stop_fires() {
        let fake = FakeXtoysTransport::new();
        fake.set_blocks(vec![block("lush-4", true)]);
        let provider = provider(&fake);
        provider.discover().unwrap();
        provider
            .execute(&function("Vibrate", 10, 1_000, "xtoys:lush-4"))
            .unwrap();
        let sent = fake.sent();
        let call = sent
            .iter()
            .find(|m| m.get("action").and_then(Value::as_str) == Some("ache_function"))
            .expect("the function message was sent");
        assert_eq!(call["device"], "lush-4");
        assert_eq!(call["feature"], "Vibrate");
        assert_eq!(call["strength"], 50);
        assert_eq!(call["duration_ms"], 1_000);
        // Ache's own scheduled stop lands at the gate bound
        // (defence in depth beside the script's auto-zero).
        wait_for("the scheduled stop", || {
            fake.sent().iter().any(|m| {
                m.get("action").and_then(Value::as_str) == Some("ache_stop")
                    && m.get("device").and_then(Value::as_str) == Some("lush-4")
            })
        });
    }

    #[test]
    fn unconfirmed_device_is_device_not_found() {
        let fake = FakeXtoysTransport::new();
        fake.set_blocks(vec![block("lush-4", true)]);
        let provider = provider(&fake);
        // No discovery yet: nothing is confirmed, so nothing runs.
        assert_eq!(
            provider
                .execute(&function("Vibrate", 10, 5, "xtoys:lush-4"))
                .unwrap_err()
                .code,
            ErrorCode::DeviceNotFound
        );
        assert!(fake.sent().is_empty());
    }

    #[test]
    fn zero_with_nothing_started_is_ok_false_and_sends_nothing() {
        let fake = FakeXtoysTransport::new();
        let provider = provider(&fake);
        assert!(!provider.zero().unwrap());
        assert!(fake.sent().is_empty());
    }

    #[test]
    fn acknowledged_zero_is_ok_true_unacknowledged_zero_latches_off() {
        let fake = FakeXtoysTransport::new();
        fake.set_blocks(vec![block("lush-4", true)]);
        let provider = provider(&fake);
        provider.discover().unwrap();
        provider
            .execute(&function("Vibrate", 10, 30, "xtoys:lush-4"))
            .unwrap();
        assert!(provider.zero().unwrap());

        // The script stops acking: the zero is dispatched but
        // unconfirmed — an error, a latch, and no dressing up.
        fake.set_ack_stops(false);
        assert_eq!(
            provider.zero().unwrap_err().code,
            ErrorCode::TargetUnreachable
        );
        assert_eq!(provider.probe().state, "unavailable");
        assert_eq!(
            provider
                .execute(&function("Vibrate", 10, 5, "xtoys:lush-4"))
                .unwrap_err()
                .code,
            ErrorCode::ProviderUnavailable
        );

        // A fresh successful probe re-arms the route.
        fake.set_ack_stops(true);
        provider.discover().unwrap();
        assert_eq!(provider.probe().state, "ready");
    }

    #[test]
    fn pattern_steps_in_order_and_ends_with_a_device_zero() {
        let fake = FakeXtoysTransport::new();
        fake.set_blocks(vec![block("lush-4", true)]);
        let provider = provider(&fake);
        provider.discover().unwrap();
        provider
            .execute(&AllowedOutput::Pattern {
                features: "v".to_string(),
                interval_ms: 50,
                strengths: vec![10, 20],
                time_ms: 1_000,
                toy: "xtoys:lush-4".to_string(),
                clamped: false,
            })
            .unwrap();
        wait_for("the pattern's closing device stop", || {
            let actions = sent_actions(&fake);
            actions.last().map(String::as_str) == Some("ache_stop")
                && fake
                    .sent()
                    .iter()
                    .last()
                    .is_some_and(|m| m.get("device").and_then(Value::as_str) == Some("lush-4"))
        });
        let steps: Vec<i64> = fake
            .sent()
            .iter()
            .filter(|m| m.get("action").and_then(Value::as_str) == Some("ache_pattern_step"))
            .map(|m| m["strength"].as_i64().unwrap())
            .collect();
        assert!(steps.len() >= 4, "steps: {steps:?}");
        assert_eq!(&steps[..2], &[50, 100]);
        assert!(steps.iter().all(|s| *s == 50 || *s == 100));
    }

    #[test]
    fn heartbeat_beats_while_a_function_is_active() {
        let fake = FakeXtoysTransport::new();
        fake.set_blocks(vec![block("lush-4", true)]);
        let provider = provider(&fake);
        provider.discover().unwrap();
        provider
            .execute(&function("Vibrate", 10, 3_000, "xtoys:lush-4"))
            .unwrap();
        wait_for("a heartbeat", || {
            fake.sent()
                .iter()
                .any(|m| m.get("action").and_then(Value::as_str) == Some("ache_heartbeat"))
        });
        assert!(provider.zero().unwrap());
    }

    #[test]
    fn probe_note_states_the_weakened_stop_in_words() {
        let fake = FakeXtoysTransport::new();
        let provider = provider(&fake);
        let probe = provider.probe();
        assert_eq!(probe.state, "ready");
        assert!(
            probe.note.contains("NOT a synchronous zero"),
            "{}",
            probe.note
        );
    }

    /// The loopback rung (TESTING.md shape): the REAL `WsTransport`
    /// against a local tungstenite server playing the reference
    /// script's contract — probe reply, stop ack — over a real
    /// socket on 127.0.0.1. No relay, no credential: the webhook id
    /// is a fixture string in a fixture secret source.
    #[test]
    fn loopback_round_trip_over_a_real_socket() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut socket = tungstenite::accept(stream).unwrap();
            while let Ok(message) = socket.read() {
                let Message::Text(text) = message else {
                    continue;
                };
                let Ok(value) = serde_json::from_str::<Value>(&text) else {
                    continue;
                };
                match value.get("action").and_then(Value::as_str) {
                    Some("ache_probe") => {
                        let reply = json!({
                            "action": "ache_probe_reply",
                            "probe": value.get("probe").cloned().unwrap_or(Value::Null),
                            "toys": [{
                                "slug": "lush-4", "block": "Vibrator", "connected": true,
                            }],
                        });
                        let _ = socket.send(Message::Text(reply.to_string().into()));
                    }
                    Some("ache_stop") => {
                        let ack = json!({
                            "action": "ache_stop_ack",
                            "stop": value.get("stop").cloned().unwrap_or(Value::Null),
                        });
                        let _ = socket.send(Message::Text(ack.to_string().into()));
                    }
                    _ => {}
                }
            }
        });
        let config = config();
        let secrets = Box::new(FixtureSecretSource::with(&[(
            "xtoys/webhook-id",
            "fixture-webhook-id",
        )]));
        let transport = WsTransport::with_base(format!("ws://127.0.0.1:{port}"), &config, secrets);
        let provider = XtoysProvider::new(&config, Arc::new(transport), 5, false)
            .with_timeouts(Duration::from_secs(3), Duration::from_secs(3));
        let devices = provider.discover().unwrap();
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0].id, "xtoys:lush-4");
        provider
            .execute(&function("Vibrate", 20, 30, "xtoys:lush-4"))
            .unwrap();
        assert!(provider.zero().unwrap());
    }
}
