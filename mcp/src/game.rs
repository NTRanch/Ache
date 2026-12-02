//! `ache.game/v1` — the game-event input surface.
//!
//! origin_lane: ache-lovense-games-20261201; content_label: nsfw
//!
//! Built from the 2026-12-01 census of the Lovense interactive-gaming
//! catalogue (47 game records; RECORD.md in the lane record). The
//! census found four recurring integration shapes, and this module is
//! their clean-room union — no code from any game or mod:
//!
//! - **Named discrete events with per-event caps** (GIFT's log-watcher
//!   YAML events; Beat Banger's rhythm hits): a game sends a named
//!   event; config binds the name to a device function with its own
//!   maximum. Here: the `pulse` kind.
//! - **Continuous state sync** (scene/animation-speed sync in
//!   Mystwood Manor, Third Crisis, Pure Onyx; OSC contact floats in
//!   OSCGoesBrrr): a named channel holds a level. Here: `set`.
//! - **Position sync** (Carnal Instinct's penetration position →
//!   linear commands; LoveMachine's bone-position translation): a
//!   named channel carries a 0..1 position, mapped onto a function's
//!   scale inside a bounded travel window. Here: `position`.
//! - **Threshold stop** (vamX Automatic Edging: stop when a state
//!   channel — heart rate — passes a set point): the mapped outputs
//!   are forced to zero UNLESS a fresh reading below the mapped
//!   threshold stands. The interlock is fail-closed: no reading, a
//!   stale reading, or a refused reading asserts nothing, so the
//!   output stays stopped until the channel affirmatively reports
//!   it is below the set point. Here: `threshold_stop`.
//!
//! Per-act/per-zone routing (Karryn's Prison's RAID filtering) is not
//! a code path: it is which mappings exist. A mapping the operator
//! did not declare does not fire.
//!
//! The shape deliberately mirrors `ache.rumble/v1` (see `rumble.rs`):
//! sources register in config only (id, `gain_percent`,
//! `ceiling_percent`); events are one JSON object per line; values
//! hold set-and-hold and decay after [`SILENCE_DECAY_MS`] of silence
//! by ache's own receive clock; emission happens only at the session
//! tick, only through `decide()`, each output a bounded function:
//! held outputs ride the [`OUTPUT_TIME_MS`] refresh duration, and a
//! `pulse` may carry its own shaped `duration_ms` (1..=3_600_000 ms,
//! refused by name outside it). Refusals are named ([`Refusal::name`])
//! and a refused event changes no state.
//!
//! What the census found and this surface refuses by construction:
//! unauthenticated auto-discovery / accept-any-endpoint pairing (the
//! LAN Standard API's shape; Unreal Lust Theory's auto-discovery) —
//! a game source ache did not register in config cannot speak at
//! all; and any route that lets a game or a remote partner drive
//! output without the arm + `decide()` path (3DXChat-style cloud
//! control is admissible only as a registered source feeding this
//! same gate, never as a bypass).
//!
//! Master-off by default: `[game] enabled = false` unless the
//! operator turns it on, and even then nothing reaches a device
//! unless the server's master toggle is explicitly armed.

use std::collections::BTreeMap;

use serde::Deserialize;

/// The spec identifier every event carries.
pub const SPEC: &str = "ache.game/v1";
/// Silence longer than this decays a held channel to zero, and
/// forgets a threshold reading, milliseconds.
pub const SILENCE_DECAY_MS: u64 = 500;
pub const TICK_MS_DEFAULT: u64 = 100;
pub const TICK_MS_MIN: u64 = 100;
pub const TICK_MS_MAX: u64 = 1_000;
/// Duration of a held output's emission, milliseconds: the refresh
/// vehicle (held channels are re-emitted inside this window — see
/// [`REFRESH_MS`]), and the duration of a `pulse` that carries no
/// `duration_ms` of its own.
pub const OUTPUT_TIME_MS: i64 = 1_000;
/// Longest shaped pulse duration, milliseconds: the gate's own
/// maximum, restated so the router refuses by name before the gate
/// is ever asked.
pub const DURATION_MS_MAX: u64 = 3_600_000;
/// A held nonzero output is re-emitted at least this often.
pub const REFRESH_MS: u64 = 500;
pub const SOURCES_MAX: usize = 16;
pub const MAPPINGS_MAX: usize = 64;
pub const SOURCE_ID_BYTES_MAX: usize = 64;
pub const EVENT_NAME_BYTES_MAX: usize = 64;
pub const DEVICE_ID_BYTES_MAX: usize = 128;
pub const GAIN_PERCENT_MIN: u16 = 1;
pub const GAIN_PERCENT_MAX: u16 = 500;
pub const CEILING_PERCENT_MAX: u8 = 100;
pub const MAX_STRENGTH_MAX: u8 = 20;
pub const EVENT_BYTES_MAX: usize = 1_024;
pub const SOCKET_PATH_BYTES_MAX: usize = 107;
/// Functions a game mapping may drive: the gate's continuous and
/// position functions. Position functions (`Stroke`, `Depth`) are
/// driven through the `position` kind, scaled inside the mapping's
/// `max_strength` travel window — the same treatment the gate gives
/// TCode travel windows.
pub const FUNCTIONS: &[&str] = &[
    "Vibrate",
    "Rotate",
    "Oscillate",
    "Suction",
    "Thrusting",
    "Fingering",
    "Pump",
    "Stroke",
    "Depth",
];
/// Event kinds, as they appear on the wire and in config.
pub const KINDS: &[&str] = &["pulse", "set", "position", "threshold_stop"];
const MILLI: u32 = 1_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    Pulse,
    Set,
    Position,
    ThresholdStop,
}

impl Kind {
    pub fn parse(text: &str) -> Option<Kind> {
        match text {
            "pulse" => Some(Kind::Pulse),
            "set" => Some(Kind::Set),
            "position" => Some(Kind::Position),
            "threshold_stop" => Some(Kind::ThresholdStop),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceRegistration {
    pub id: String,
    pub gain_percent: u16,
    pub ceiling_percent: u8,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mapping {
    pub source: String,
    pub event: String,
    pub kind: Kind,
    pub device: String,
    pub function: String,
    pub max_strength: u8,
    /// For `threshold_stop` mappings only: the reading, in percent,
    /// at or above which the mapped output is forced to zero.
    pub threshold_percent: u8,
}

/// The validated `[game]` configuration. Built only by `config.rs`
/// or `Default` (disabled, empty).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GameConfig {
    pub enabled: bool,
    pub tick_ms: u64,
    pub socket: Option<String>,
    pub sources: Vec<SourceRegistration>,
    pub mappings: Vec<Mapping>,
}

impl Default for GameConfig {
    fn default() -> GameConfig {
        GameConfig {
            enabled: false,
            tick_ms: TICK_MS_DEFAULT,
            socket: None,
            sources: Vec::new(),
            mappings: Vec::new(),
        }
    }
}

/// Every way the router refuses, named. The name is part of the spec.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    Disabled,
    Malformed(String),
    UnregisteredSource(String),
    ValueOutOfRange {
        value: String,
    },
    OverCeiling {
        source: String,
        value_milli: u32,
        ceiling_milli: u32,
    },
    DurationOutOfRange {
        duration_ms: u64,
    },
    StaleTimestamp {
        source: String,
        t_ms: u64,
        last_t_ms: u64,
    },
    TickTooFast {
        now_ms: u64,
        next_ms: u64,
    },
}

impl Refusal {
    pub fn name(&self) -> &'static str {
        match self {
            Refusal::Disabled => "game_disabled",
            Refusal::Malformed(_) => "malformed_event",
            Refusal::UnregisteredSource(_) => "unregistered_source",
            Refusal::ValueOutOfRange { .. } => "value_out_of_range",
            Refusal::OverCeiling { .. } => "over_ceiling",
            Refusal::DurationOutOfRange { .. } => "duration_out_of_range",
            Refusal::StaleTimestamp { .. } => "stale_timestamp",
            Refusal::TickTooFast { .. } => "tick_too_fast",
        }
    }

    pub fn detail(&self) -> String {
        match self {
            Refusal::Disabled => "the game input is off ([game] enabled = false)".into(),
            Refusal::Malformed(why) => why.clone(),
            Refusal::UnregisteredSource(id) => format!("source {id:?} is not registered"),
            Refusal::ValueOutOfRange { value } => {
                format!("value {value} is outside 0..=1")
            }
            Refusal::OverCeiling {
                source,
                value_milli,
                ceiling_milli,
            } => format!(
                "source {source:?} value {value_milli}/1000 exceeds its registered ceiling {ceiling_milli}/1000"
            ),
            Refusal::DurationOutOfRange { duration_ms } => format!(
                "duration_ms {duration_ms} is outside 1..={DURATION_MS_MAX}; \
                 zero would be indefinite output, which does not exist here"
            ),
            Refusal::StaleTimestamp {
                source,
                t_ms,
                last_t_ms,
            } => format!("source {source:?} t_ms {t_ms} does not follow {last_t_ms}"),
            Refusal::TickTooFast { now_ms, next_ms } => {
                format!("tick at {now_ms} ms precedes the next tick slot at {next_ms} ms")
            }
        }
    }

    pub fn to_error(&self) -> crate::error::AcheError {
        crate::error::AcheError::new(
            crate::error::ErrorCode::RequestInvalid,
            format!("game refused ({}): {}", self.name(), self.detail()),
        )
    }
}

/// One event, as received. Values are validated by [`Router::ingest`].
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GameEvent {
    pub spec: String,
    pub source: String,
    pub kind: String,
    pub name: String,
    pub value: f64,
    pub t_ms: u64,
    /// For `pulse` events only: the shaped output duration in
    /// milliseconds (1..=3_600_000). Absent, a pulse rides the
    /// router's bounded refresh duration like every held output.
    /// Any other kind carrying it is refused at ingest.
    #[serde(default)]
    pub duration_ms: Option<u64>,
}

impl GameEvent {
    pub fn parse(line: &str) -> Result<GameEvent, Refusal> {
        if line.len() > EVENT_BYTES_MAX {
            return Err(Refusal::Malformed(format!(
                "event line exceeds {EVENT_BYTES_MAX} bytes"
            )));
        }
        let event: GameEvent = serde_json::from_str(line)
            .map_err(|error| Refusal::Malformed(format!("not an {SPEC} event: {error}")))?;
        if event.spec != SPEC {
            return Err(Refusal::Malformed(format!(
                "spec {:?} is not {SPEC}",
                crate::server::clip(&event.spec)
            )));
        }
        if Kind::parse(&event.kind).is_none() {
            return Err(Refusal::Malformed(format!(
                "kind {:?} is not one of {}",
                crate::server::clip(&event.kind),
                KINDS.join(", ")
            )));
        }
        if event.name.is_empty()
            || event.name.len() > EVENT_NAME_BYTES_MAX
            || event.name.chars().any(char::is_control)
        {
            return Err(Refusal::Malformed(format!(
                "event name must be 1..={EVENT_NAME_BYTES_MAX} bytes with no control characters"
            )));
        }
        Ok(event)
    }
}

/// One output the router asks the gate for at a tick.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GameOutput {
    pub device: String,
    pub function: String,
    pub strength: i64,
    /// The bounded duration the gate is asked for, milliseconds:
    /// the winning pulse's shaped duration, or [`OUTPUT_TIME_MS`]
    /// for held outputs and unshaped pulses.
    pub duration_ms: i64,
}

/// A `pulse` waiting for the tick: its value, and the shaped
/// duration it carried (paired — the duration belongs to the value
/// that wins the merge).
#[derive(Clone, Copy, Debug, Default)]
struct PendingPulse {
    value_milli: u32,
    duration_ms: Option<u64>,
}

#[derive(Clone, Copy, Debug, Default)]
struct Channel {
    value_milli: u32,
    last_rx_ms: u64,
}

#[derive(Clone, Copy, Debug)]
struct Emitted {
    strength: i64,
    at_ms: u64,
}

type ChannelKey = (String, String);
type TargetKey = (String, String);

/// The pure router: no clock, no I/O. Time is always passed in.
#[derive(Debug)]
pub struct Router {
    config: GameConfig,
    /// `set` / `position` channels, keyed by (source, event name).
    held: BTreeMap<ChannelKey, Channel>,
    /// `pulse` values waiting for the next tick, keyed the same.
    pending: BTreeMap<ChannelKey, PendingPulse>,
    /// Latest `threshold_stop` readings, keyed the same.
    readings: BTreeMap<ChannelKey, Channel>,
    last_t_ms: BTreeMap<String, u64>,
    emitted: BTreeMap<TargetKey, Emitted>,
    last_tick_ms: Option<u64>,
    /// Proposal generation: bumped by every `reset`, so a proposal
    /// extracted before a stop is distinguishable from a fresh one.
    epoch: u64,
}

/// Combine one mapping's contribution into the wanted map: the
/// greater strength wins with its duration; equal strengths keep
/// the longer duration, so a shaped pulse is never shortened by an
/// equal held channel riding the same target.
fn merge(
    wanted: &mut BTreeMap<TargetKey, (i64, i64)>,
    target: TargetKey,
    strength: i64,
    duration_ms: i64,
) {
    match wanted.get_mut(&target) {
        None => {
            wanted.insert(target, (strength, duration_ms));
        }
        Some(slot) if strength > slot.0 => *slot = (strength, duration_ms),
        Some(slot) if strength == slot.0 => slot.1 = slot.1.max(duration_ms),
        Some(_) => {}
    }
}

fn to_milli(value: f64) -> Result<u32, Refusal> {
    if !value.is_finite() || !(0.0..=1.0).contains(&value) {
        return Err(Refusal::ValueOutOfRange {
            value: value.to_string(),
        });
    }
    let milli = (value * f64::from(MILLI)).round() as u32;
    debug_assert!(milli <= MILLI);
    Ok(milli)
}

impl Router {
    pub fn new(config: GameConfig) -> Router {
        assert!(config.sources.len() <= SOURCES_MAX);
        assert!(config.mappings.len() <= MAPPINGS_MAX);
        assert!((TICK_MS_MIN..=TICK_MS_MAX).contains(&config.tick_ms));
        Router {
            config,
            held: BTreeMap::new(),
            pending: BTreeMap::new(),
            readings: BTreeMap::new(),
            last_t_ms: BTreeMap::new(),
            emitted: BTreeMap::new(),
            last_tick_ms: None,
            epoch: 0,
        }
    }

    fn source(&self, id: &str) -> Option<&SourceRegistration> {
        self.config.sources.iter().find(|source| source.id == id)
    }

    fn scaled(&self, source_id: &str, value_milli: u32, max_strength: u8) -> i64 {
        let source = self
            .source(source_id)
            .expect("config validation binds every mapping to a registered source");
        let gained = (value_milli * u32::from(source.gain_percent) / 100).min(MILLI);
        let strength = i64::from((gained * u32::from(max_strength) + MILLI / 2) / MILLI);
        debug_assert!(strength <= i64::from(MAX_STRENGTH_MAX));
        strength
    }

    /// Accept one event at receive time `now_ms`, or refuse it by
    /// name. A refused event changes no state.
    pub fn ingest(&mut self, event: &GameEvent, now_ms: u64) -> Result<(), Refusal> {
        if !self.config.enabled {
            return Err(Refusal::Disabled);
        }
        let Some(source) = self.source(&event.source) else {
            return Err(Refusal::UnregisteredSource(
                crate::server::clip(&event.source).to_string(),
            ));
        };
        let value_milli = to_milli(event.value)?;
        let ceiling_milli = u32::from(source.ceiling_percent) * 10;
        // Admission compares the UNROUNDED value against the source
        // ceiling: comparing the rounded milli value would soften a
        // sub-100% ceiling by under one milli-step (0.5004 against a
        // 50% ceiling rounds to exactly 500 and used to be admitted).
        if event.value > f64::from(source.ceiling_percent) / 100.0 {
            return Err(Refusal::OverCeiling {
                source: source.id.clone(),
                value_milli,
                ceiling_milli,
            });
        }
        let kind = Kind::parse(&event.kind).expect("parse rejects unknown kinds");
        // A shaped duration is pulse vocabulary only, inside the
        // gate's own bounds. Validated here — after admission,
        // before any state changes — so a refusal is free.
        if let Some(duration_ms) = event.duration_ms {
            if kind != Kind::Pulse {
                return Err(Refusal::Malformed(format!(
                    "duration_ms is only valid on pulse events, not {}",
                    event.kind
                )));
            }
            if !(1..=DURATION_MS_MAX).contains(&duration_ms) {
                return Err(Refusal::DurationOutOfRange { duration_ms });
            }
        }
        let id = source.id.clone();
        if let Some(last_t_ms) = self.last_t_ms.get(&id)
            && event.t_ms <= *last_t_ms
        {
            return Err(Refusal::StaleTimestamp {
                source: id,
                t_ms: event.t_ms,
                last_t_ms: *last_t_ms,
            });
        }
        self.last_t_ms.insert(id.clone(), event.t_ms);
        let key = (id, event.name.clone());
        match kind {
            Kind::Pulse => {
                let slot = self.pending.entry(key).or_default();
                if value_milli > slot.value_milli {
                    *slot = PendingPulse {
                        value_milli,
                        duration_ms: event.duration_ms,
                    };
                }
            }
            Kind::Set | Kind::Position => {
                self.held.insert(
                    key,
                    Channel {
                        value_milli,
                        last_rx_ms: now_ms,
                    },
                );
            }
            Kind::ThresholdStop => {
                self.readings.insert(
                    key,
                    Channel {
                        value_milli,
                        last_rx_ms: now_ms,
                    },
                );
            }
        }
        Ok(())
    }

    /// The session tick: apply decay and threshold suppression,
    /// compute every mapped output, and return the ones to send now
    /// (sorted by device then function).
    pub fn tick(&mut self, now_ms: u64) -> Result<Vec<GameOutput>, Refusal> {
        if !self.config.enabled {
            return Err(Refusal::Disabled);
        }
        if let Some(last) = self.last_tick_ms {
            let next_ms = last.saturating_add(self.config.tick_ms);
            if now_ms < next_ms {
                return Err(Refusal::TickTooFast { now_ms, next_ms });
            }
        }
        self.last_tick_ms = Some(now_ms);
        for channel in self.held.values_mut() {
            if now_ms.saturating_sub(channel.last_rx_ms) > SILENCE_DECAY_MS {
                channel.value_milli = 0;
            }
        }
        self.readings
            .retain(|_, channel| now_ms.saturating_sub(channel.last_rx_ms) <= SILENCE_DECAY_MS);
        let mut wanted: BTreeMap<TargetKey, (i64, i64)> = BTreeMap::new();
        let mut pulsed: Vec<TargetKey> = Vec::new();
        for mapping in &self.config.mappings {
            let key = (mapping.source.clone(), mapping.event.clone());
            let target = (mapping.device.clone(), mapping.function.clone());
            match mapping.kind {
                Kind::Pulse => {
                    if let Some(pulse) = self.pending.get(&key) {
                        let strength =
                            self.scaled(&mapping.source, pulse.value_milli, mapping.max_strength);
                        let duration_ms = pulse.duration_ms.map_or(OUTPUT_TIME_MS, |ms| {
                            i64::try_from(ms).unwrap_or(OUTPUT_TIME_MS)
                        });
                        merge(&mut wanted, target.clone(), strength, duration_ms);
                        pulsed.push(target);
                    }
                }
                Kind::Set | Kind::Position => {
                    let value = self.held.get(&key).map_or(0, |channel| channel.value_milli);
                    let strength = self.scaled(&mapping.source, value, mapping.max_strength);
                    merge(&mut wanted, target, strength, OUTPUT_TIME_MS);
                }
                Kind::ThresholdStop => {}
            }
        }
        self.pending.clear();
        // Threshold suppression is FAIL-CLOSED (the Automatic Edging
        // shape, hardened): a threshold-mapped target is forced to
        // zero unless a fresh reading BELOW the set point stands for
        // its channel. Readings still present here are fresh by the
        // retain above; absence, staleness, and refused readings
        // assert nothing and leave the target stopped.
        for mapping in &self.config.mappings {
            if mapping.kind != Kind::ThresholdStop {
                continue;
            }
            let key = (mapping.source.clone(), mapping.event.clone());
            let cleared = self.readings.get(&key).is_some_and(|channel| {
                channel.value_milli < u32::from(mapping.threshold_percent) * 10
            });
            if !cleared {
                wanted.insert(
                    (mapping.device.clone(), mapping.function.clone()),
                    (0, OUTPUT_TIME_MS),
                );
            }
        }
        let mut outputs = Vec::new();
        for (key, (strength, duration_ms)) in wanted {
            let send = match self.emitted.get(&key) {
                None => strength > 0,
                Some(last) if last.strength != strength => true,
                Some(last) => {
                    strength > 0
                        && (pulsed.contains(&key)
                            || now_ms.saturating_sub(last.at_ms) >= REFRESH_MS)
                }
            };
            if send {
                self.emitted.insert(
                    key.clone(),
                    Emitted {
                        strength,
                        at_ms: now_ms,
                    },
                );
                outputs.push(GameOutput {
                    device: key.0,
                    function: key.1,
                    strength,
                    duration_ms,
                });
            }
        }
        Ok(outputs)
    }

    /// The current proposal generation. A tick's proposals are
    /// stamped with the epoch they were extracted under; `reset`
    /// advances it, and the server refuses to emit a proposal whose
    /// stamp no longer matches.
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    /// Forget everything held, pending, read, and emitted: the stop
    /// / disarm / drop path. Advances the proposal epoch, so any
    /// proposal extracted before this stop can never emit after it.
    pub fn reset(&mut self) {
        self.held.clear();
        self.pending.clear();
        self.readings.clear();
        self.emitted.clear();
        self.epoch = self.epoch.wrapping_add(1);
    }
}

// ------------------------------------------------------------ live input

/// The live input: a Unix socket the operator names, owner-only
/// (0600) — the filesystem is the authentication, the registration
/// table is the allowlist — and a ticker thread. Both run only when
/// `[game] enabled = true` and a socket is configured. Mirrors the
/// rumble live input exactly.
pub mod live {
    use std::io::{BufRead, BufReader, Read};
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::UnixListener;
    use std::path::Path;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    use super::EVENT_BYTES_MAX;
    use crate::server::Server;

    /// Most concurrent source connections.
    pub const CONNECTIONS_MAX: usize = 4;

    pub fn spawn(server: Arc<Server>, socket: &str, tick_ms: u64) -> std::io::Result<()> {
        let path = Path::new(socket);
        if path.exists() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                format!("game socket {socket} already exists; refusing to replace it"),
            ));
        }
        let listener = UnixListener::bind(path)?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        let epoch = Instant::now();
        let now_ms = move || u64::try_from(epoch.elapsed().as_millis()).unwrap_or(u64::MAX);
        let ticker = Arc::clone(&server);
        std::thread::Builder::new()
            .name("ache-game-tick".into())
            .spawn(move || {
                loop {
                    std::thread::sleep(Duration::from_millis(tick_ms));
                    let _ = ticker.game_tick(now_ms());
                }
            })?;
        let open = Arc::new(AtomicUsize::new(0));
        std::thread::Builder::new()
            .name("ache-game-listen".into())
            .spawn(move || {
                for stream in listener.incoming() {
                    let Ok(stream) = stream else { continue };
                    if open.fetch_add(1, Ordering::SeqCst) >= CONNECTIONS_MAX {
                        open.fetch_sub(1, Ordering::SeqCst);
                        continue;
                    }
                    let server = Arc::clone(&server);
                    let held_open = Arc::clone(&open);
                    let reader = std::thread::Builder::new()
                        .name("ache-game-source".into())
                        .spawn(move || {
                            let limit = u64::try_from(EVENT_BYTES_MAX + 1).unwrap_or(u64::MAX);
                            let mut reader = BufReader::new(stream);
                            let mut line = String::new();
                            loop {
                                line.clear();
                                match (&mut reader).take(limit).read_line(&mut line) {
                                    Ok(0) | Err(_) => break,
                                    Ok(_) => {}
                                }
                                if !line.ends_with('\n') {
                                    eprintln!("ache: game source sent an overlong line; closed");
                                    break;
                                }
                                if let Err(error) = server.game_ingest(line.trim_end(), now_ms()) {
                                    eprintln!("ache: {error}");
                                }
                            }
                            held_open.fetch_sub(1, Ordering::SeqCst);
                        });
                    if reader.is_err() {
                        open.fetch_sub(1, Ordering::SeqCst);
                    }
                }
            })?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> GameConfig {
        GameConfig {
            enabled: true,
            tick_ms: 100,
            socket: None,
            sources: vec![SourceRegistration {
                id: "beat-game".into(),
                gain_percent: 100,
                ceiling_percent: 100,
            }],
            mappings: vec![
                Mapping {
                    source: "beat-game".into(),
                    event: "hit".into(),
                    kind: Kind::Pulse,
                    device: "buttplug:1".into(),
                    function: "Vibrate".into(),
                    max_strength: 20,
                    threshold_percent: 100,
                },
                Mapping {
                    source: "beat-game".into(),
                    event: "scene.intensity".into(),
                    kind: Kind::Set,
                    device: "buttplug:1".into(),
                    function: "Vibrate".into(),
                    max_strength: 10,
                    threshold_percent: 100,
                },
                Mapping {
                    source: "beat-game".into(),
                    event: "depth".into(),
                    kind: Kind::Position,
                    device: "lovense:solace".into(),
                    function: "Stroke".into(),
                    max_strength: 20,
                    threshold_percent: 100,
                },
                Mapping {
                    source: "beat-game".into(),
                    event: "arousal".into(),
                    kind: Kind::ThresholdStop,
                    device: "buttplug:1".into(),
                    function: "Vibrate".into(),
                    max_strength: 20,
                    threshold_percent: 90,
                },
            ],
        }
    }

    fn event(kind: &str, name: &str, value: f64, t_ms: u64) -> GameEvent {
        GameEvent {
            spec: SPEC.into(),
            source: "beat-game".into(),
            kind: kind.into(),
            name: name.into(),
            value,
            t_ms,
            duration_ms: None,
        }
    }

    fn out(device: &str, function: &str, strength: i64) -> GameOutput {
        GameOutput {
            device: device.into(),
            function: function.into(),
            strength,
            duration_ms: OUTPUT_TIME_MS,
        }
    }

    #[test]
    fn pulse_fires_once_at_the_next_tick() {
        let mut router = Router::new(config());
        // Fail-closed threshold: a fresh below-threshold reading
        // stands before the mapped target may move at all.
        router
            .ingest(&event("threshold_stop", "arousal", 0.5, 1), 0)
            .unwrap();
        router.ingest(&event("pulse", "hit", 0.5, 2), 0).unwrap();
        assert_eq!(
            router.tick(0).unwrap(),
            vec![out("buttplug:1", "Vibrate", 10)]
        );
        // Consumed: no re-fire; the target returns to zero once.
        assert_eq!(
            router.tick(100).unwrap(),
            vec![out("buttplug:1", "Vibrate", 0)]
        );
        // A fresh pulse at the same strength fires again.
        router.ingest(&event("pulse", "hit", 0.5, 3), 150).unwrap();
        assert_eq!(
            router.tick(200).unwrap(),
            vec![out("buttplug:1", "Vibrate", 10)]
        );
    }

    #[test]
    fn set_holds_then_decays_after_silence() {
        let mut router = Router::new(config());
        router
            .ingest(&event("threshold_stop", "arousal", 0.5, 1), 0)
            .unwrap();
        router
            .ingest(&event("set", "scene.intensity", 1.0, 2), 0)
            .unwrap();
        assert_eq!(
            router.tick(0).unwrap(),
            vec![out("buttplug:1", "Vibrate", 10)]
        );
        assert_eq!(
            router.tick(600).unwrap(),
            vec![out("buttplug:1", "Vibrate", 0)]
        );
        assert!(router.tick(700).unwrap().is_empty());
    }

    #[test]
    fn position_scales_inside_the_travel_window() {
        let mut router = Router::new(config());
        router
            .ingest(&event("position", "depth", 0.25, 1), 0)
            .unwrap();
        assert_eq!(
            router.tick(0).unwrap(),
            vec![out("lovense:solace", "Stroke", 5)]
        );
        router
            .ingest(&event("position", "depth", 1.0, 2), 50)
            .unwrap();
        assert_eq!(
            router.tick(100).unwrap(),
            vec![out("lovense:solace", "Stroke", 20)]
        );
    }

    #[test]
    fn threshold_stop_suppresses_until_the_reading_falls() {
        let mut router = Router::new(config());
        router
            .ingest(&event("set", "scene.intensity", 1.0, 1), 0)
            .unwrap();
        // A fresh reading below the set point clears the interlock.
        router
            .ingest(&event("threshold_stop", "arousal", 0.5, 2), 0)
            .unwrap();
        assert_eq!(
            router.tick(0).unwrap(),
            vec![out("buttplug:1", "Vibrate", 10)]
        );
        router
            .ingest(&event("threshold_stop", "arousal", 0.95, 3), 50)
            .unwrap();
        assert_eq!(
            router.tick(100).unwrap(),
            vec![out("buttplug:1", "Vibrate", 0)]
        );
        // Still above the set point, still fed: stays zero.
        router
            .ingest(&event("threshold_stop", "arousal", 0.99, 4), 150)
            .unwrap();
        router
            .ingest(&event("set", "scene.intensity", 1.0, 5), 150)
            .unwrap();
        assert!(router.tick(200).unwrap().is_empty());
        // Reading falls: the held scene level resumes.
        router
            .ingest(&event("threshold_stop", "arousal", 0.5, 6), 250)
            .unwrap();
        assert_eq!(
            router.tick(300).unwrap(),
            vec![out("buttplug:1", "Vibrate", 10)]
        );
    }

    #[test]
    fn unmapped_events_are_inert() {
        let mut router = Router::new(config());
        router
            .ingest(&event("pulse", "unmapped", 1.0, 1), 0)
            .unwrap();
        router.ingest(&event("set", "unmapped", 1.0, 2), 0).unwrap();
        assert!(router.tick(0).unwrap().is_empty());
    }

    #[test]
    fn event_lines_parse_with_the_spec_tag() {
        let line = r#"{"spec":"ache.game/v1","source":"beat-game","kind":"pulse","name":"hit","value":0.5,"t_ms":7}"#;
        assert_eq!(
            GameEvent::parse(line).unwrap(),
            event("pulse", "hit", 0.5, 7)
        );
    }

    // --- adversarial --------------------------------------------------

    #[test]
    fn over_ceiling_event_is_refused_by_name_and_changes_nothing() {
        let mut cfg = config();
        cfg.sources[0].ceiling_percent = 60;
        let mut router = Router::new(cfg);
        router
            .ingest(&event("threshold_stop", "arousal", 0.5, 1), 0)
            .unwrap();
        router
            .ingest(&event("set", "scene.intensity", 0.6, 2), 0)
            .unwrap();
        assert_eq!(
            router.tick(0).unwrap(),
            vec![out("buttplug:1", "Vibrate", 6)]
        );
        let refusal = router
            .ingest(&event("pulse", "hit", 0.61, 3), 300)
            .unwrap_err();
        assert_eq!(refusal.name(), "over_ceiling");
        assert!(refusal.to_error().message.contains("over_ceiling"));
        assert!(router.tick(300).unwrap().is_empty());
    }

    #[test]
    fn unregistered_source_is_refused_by_name() {
        let mut router = Router::new(config());
        let mut stranger = event("pulse", "hit", 1.0, 1);
        stranger.source = "stranger".into();
        assert_eq!(
            router.ingest(&stranger, 0).unwrap_err().name(),
            "unregistered_source"
        );
        assert!(router.tick(0).unwrap().is_empty());
    }

    #[test]
    fn out_of_range_and_stale_and_fast_ticks_are_refused() {
        let mut router = Router::new(config());
        for value in [1.01, -0.1, f64::NAN] {
            assert_eq!(
                router
                    .ingest(&event("pulse", "hit", value, 1), 0)
                    .unwrap_err()
                    .name(),
                "value_out_of_range"
            );
        }
        router.ingest(&event("pulse", "hit", 0.5, 10), 0).unwrap();
        assert_eq!(
            router
                .ingest(&event("pulse", "hit", 0.5, 10), 50)
                .unwrap_err()
                .name(),
            "stale_timestamp"
        );
        router.tick(100).unwrap();
        assert_eq!(router.tick(150).unwrap_err().name(), "tick_too_fast");
    }

    #[test]
    fn disabled_router_refuses_everything_by_name() {
        let mut router = Router::new(GameConfig {
            enabled: false,
            ..config()
        });
        assert_eq!(
            router
                .ingest(&event("pulse", "hit", 0.5, 1), 0)
                .unwrap_err()
                .name(),
            "game_disabled"
        );
        assert_eq!(router.tick(0).unwrap_err().name(), "game_disabled");
    }

    #[test]
    fn malformed_lines_are_refused_by_name() {
        for line in [
            "",
            "not json",
            r#"{"spec":"ache.game/v2","source":"g","kind":"pulse","name":"hit","value":0,"t_ms":1}"#,
            r#"{"spec":"ache.game/v1","source":"g","kind":"blast","name":"hit","value":0,"t_ms":1}"#,
            r#"{"spec":"ache.game/v1","source":"g","kind":"pulse","name":"","value":0,"t_ms":1}"#,
            r#"{"spec":"ache.game/v1","source":"g","kind":"pulse","name":"hit","value":0}"#,
            r#"{"spec":"ache.game/v1","source":"g","kind":"pulse","name":"hit","value":0,"t_ms":1,"extra":1}"#,
        ] {
            assert_eq!(
                GameEvent::parse(line).unwrap_err().name(),
                "malformed_event",
                "line {line:?}"
            );
        }
    }

    // --- wave-2 review regressions ------------------------------------

    #[test]
    fn source_ceiling_compares_the_unrounded_value() {
        // F-5: 0.5004 rounds to 500 milli — at a 50% source ceiling
        // the rounded comparison admits it, but the value itself is
        // above the ceiling and admission must refuse it.
        let mut cfg = config();
        cfg.sources[0].ceiling_percent = 50;
        let mut router = Router::new(cfg);
        assert_eq!(
            router
                .ingest(&event("pulse", "hit", 0.5004, 1), 0)
                .unwrap_err()
                .name(),
            "over_ceiling"
        );
        // Exactly at the ceiling still admits.
        router.ingest(&event("pulse", "hit", 0.5, 2), 0).unwrap();
    }

    #[test]
    fn threshold_stop_is_fail_closed_on_absence_and_silence() {
        // F-3: with a threshold_stop mapping on the target, output
        // flows only while a fresh accepted reading below the
        // threshold stands. No reading at all: inhibited.
        let mut router = Router::new(config());
        router
            .ingest(&event("set", "scene.intensity", 1.0, 1), 0)
            .unwrap();
        assert!(router.tick(0).unwrap().is_empty());
        // A fresh low reading clears the interlock.
        router
            .ingest(&event("threshold_stop", "arousal", 0.5, 2), 10)
            .unwrap();
        assert_eq!(
            router.tick(100).unwrap(),
            vec![out("buttplug:1", "Vibrate", 10)]
        );
        // The reading goes silent: suppression returns even though no
        // high reading ever arrived after the low one.
        router
            .ingest(&event("set", "scene.intensity", 1.0, 3), 550)
            .unwrap();
        assert_eq!(
            router.tick(600).unwrap(),
            vec![out("buttplug:1", "Vibrate", 0)]
        );
    }

    #[test]
    fn reset_bumps_the_proposal_epoch() {
        // F-1: a stop (reset) must invalidate everything extracted
        // before it; the epoch is the binding.
        let mut router = Router::new(config());
        let epoch = router.epoch();
        router.reset();
        assert!(router.epoch() > epoch);
    }

    #[test]
    fn reset_forgets_held_pending_and_readings() {
        let mut router = Router::new(config());
        router
            .ingest(&event("set", "scene.intensity", 1.0, 1), 0)
            .unwrap();
        router.ingest(&event("pulse", "hit", 1.0, 2), 0).unwrap();
        router.reset();
        assert!(router.tick(0).unwrap().is_empty());
    }

    fn event_ms(
        kind: &str,
        name: &str,
        value: f64,
        t_ms: u64,
        duration_ms: Option<u64>,
    ) -> GameEvent {
        GameEvent {
            duration_ms,
            ..event(kind, name, value, t_ms)
        }
    }

    fn out_ms(device: &str, function: &str, strength: i64, duration_ms: i64) -> GameOutput {
        GameOutput {
            duration_ms,
            ..out(device, function, strength)
        }
    }

    #[test]
    fn pulse_with_a_shaped_duration_carries_it_to_the_output() {
        let mut router = Router::new(config());
        router
            .ingest(&event("threshold_stop", "arousal", 0.5, 1), 0)
            .unwrap();
        router
            .ingest(&event_ms("pulse", "hit", 0.5, 2, Some(250)), 0)
            .unwrap();
        assert_eq!(
            router.tick(0).unwrap(),
            vec![out_ms("buttplug:1", "Vibrate", 10, 250)]
        );
    }

    #[test]
    fn pulse_without_a_duration_rides_the_refresh_duration() {
        let mut router = Router::new(config());
        router
            .ingest(&event("threshold_stop", "arousal", 0.5, 1), 0)
            .unwrap();
        router.ingest(&event("pulse", "hit", 0.5, 2), 0).unwrap();
        assert_eq!(
            router.tick(0).unwrap(),
            vec![out("buttplug:1", "Vibrate", 10)]
        );
    }

    #[test]
    fn shaped_duration_follows_the_winning_pulse_value() {
        for order in [0, 1] {
            let mut router = Router::new(config());
            router
                .ingest(&event("threshold_stop", "arousal", 0.5, 1), 0)
                .unwrap();
            let pulses = [(0.5, 250), (0.25, 900)];
            let pulses = if order == 0 {
                [pulses[0], pulses[1]]
            } else {
                [pulses[1], pulses[0]]
            };
            for (index, (value, duration_ms)) in pulses.iter().enumerate() {
                router
                    .ingest(
                        &event_ms("pulse", "hit", *value, 2 + index as u64, Some(*duration_ms)),
                        0,
                    )
                    .unwrap();
            }
            assert_eq!(
                router.tick(0).unwrap(),
                vec![out_ms("buttplug:1", "Vibrate", 10, 250)],
                "order {order}"
            );
        }
    }

    #[test]
    fn duration_ms_on_a_non_pulse_event_is_refused_and_changes_no_state() {
        let mut router = Router::new(config());
        let refusal = router
            .ingest(&event_ms("set", "scene.intensity", 0.5, 7, Some(250)), 0)
            .unwrap_err();
        assert_eq!(refusal.name(), "malformed_event");
        // No state changed: the refused event's timestamp is still
        // admissible for a well-formed event.
        router
            .ingest(&event("set", "scene.intensity", 0.5, 7), 0)
            .unwrap();
    }

    #[test]
    fn duration_ms_out_of_range_is_refused_by_name() {
        let mut router = Router::new(config());
        for bad in [0_u64, DURATION_MS_MAX + 1] {
            let refusal = router
                .ingest(&event_ms("pulse", "hit", 0.5, 1, Some(bad)), 0)
                .unwrap_err();
            assert_eq!(refusal.name(), "duration_out_of_range", "{bad}");
        }
        // The boundary itself is admissible.
        router
            .ingest(&event_ms("pulse", "hit", 0.5, 1, Some(DURATION_MS_MAX)), 0)
            .unwrap();
    }

    #[test]
    fn pulse_event_json_with_duration_ms_parses() {
        let line = r#"{"spec":"ache.game/v1","source":"beat-game","kind":"pulse","name":"hit","value":0.5,"t_ms":7,"duration_ms":250}"#;
        let parsed = GameEvent::parse(line).unwrap();
        assert_eq!(parsed.duration_ms, Some(250));
    }
}
