//! The T1 simulator, ported: deterministic personas behind GATT
//! tables, the loopback `Radio`, the ground-truth log, and the
//! scripted operators the gate harnesses attest through.
//!
//! This is a faithful port of the generic-BLE lane's Python
//! simulator (`simulator/personas.py`, `simulator/transport.py`,
//! `simulator/ground_truth.py`, `enrolment/variants.py`,
//! `enrolment/operators.py`) — the conformance set of record. The
//! enrolment parity suites (ble_enrol) replay the Python suites'
//! scenarios against this port and compare the frozen profiles
//! byte-for-byte and the wizard records, transcripts, and ground
//! truth record-for-record; any behavioural drift in this file
//! fails those gates by name.
//!
//! This is NOT a BLE stack and proves nothing about over-the-air
//! behaviour; it exercises the personas' GATT-level behaviour
//! through an interface shaped like BLE's. Personas never read
//! their own ground-truth log to decide anything.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use serde_json::{Map, Value, json};

use crate::ble_pyjson::hex_encode;
use crate::ble_transport::{
    BleConnection, BleTransport, CharInfo, NotifyInbox, ProviderUnavailable, ScanAd, ServiceInfo,
};

// --- UUIDs -----------------------------------------------------------

pub const NUS_SERVICE: &str = "6e400001-b5a3-f393-e0a9-e50e24dcca9e";
pub const NUS_RX: &str = "6e400002-b5a3-f393-e0a9-e50e24dcca9e";
pub const NUS_TX: &str = "6e400003-b5a3-f393-e0a9-e50e24dcca9e";
pub const SW_SERVICE: &str = "0000a001-0000-1000-8000-00805f9b34fb";
pub const SW_LEVEL: &str = "0000a002-0000-1000-8000-00805f9b34fb";
pub const DROP_SERVICE: &str = "0000a011-0000-1000-8000-00805f9b34fb";
pub const DROP_LEVEL: &str = "0000a012-0000-1000-8000-00805f9b34fb";
pub const MULTI_VIB_SERVICE: &str = "0000a021-0000-1000-8000-00805f9b34fb";
pub const MULTI_VIB_LEVEL: &str = "0000a022-0000-1000-8000-00805f9b34fb";
pub const MULTI_ROT_SERVICE: &str = "0000a023-0000-1000-8000-00805f9b34fb";
pub const MULTI_ROT_RX: &str = "0000a024-0000-1000-8000-00805f9b34fb";
pub const MULTI_ROT_TX: &str = "0000a025-0000-1000-8000-00805f9b34fb";
pub const WRITE_ONLY_SERVICE: &str = "0000a031-0000-1000-8000-00805f9b34fb";
pub const WRITE_ONLY_CHAR: &str = "0000a032-0000-1000-8000-00805f9b34fb";
pub const HID_SERVICE: &str = "00001812-0000-1000-8000-00805f9b34fb";
pub const HID_REPORT_CHAR: &str = "00002a4d-0000-1000-8000-00805f9b34fb";
pub const COMBINED_STOP_SERVICE: &str = "0000a041-0000-1000-8000-00805f9b34fb";
/// A2 telemetry (DESIGN.md §2): the standard Battery Service and
/// Device Information Service, full 128-bit forms.
pub const BATTERY_SERVICE: &str = "0000180f-0000-1000-8000-00805f9b34fb";
pub const BATTERY_LEVEL: &str = "00002a19-0000-1000-8000-00805f9b34fb";
pub const DEVICE_INFO_SERVICE: &str = "0000180a-0000-1000-8000-00805f9b34fb";
pub const DIS_MANUFACTURER: &str = "00002a29-0000-1000-8000-00805f9b34fb";
pub const DIS_MODEL: &str = "00002a24-0000-1000-8000-00805f9b34fb";
pub const DIS_FIRMWARE: &str = "00002a26-0000-1000-8000-00805f9b34fb";

/// Every characteristic that lives inside the two telemetry
/// services. Reads of these are the A2 telemetry reads the
/// cadence gate counts; writes to them must never happen.
pub const TELEMETRY_CHARS: &[&str] = &[BATTERY_LEVEL, DIS_MANUFACTURER, DIS_MODEL, DIS_FIRMWARE];
pub const COMBINED_STOP_CHAR: &str = "0000a042-0000-1000-8000-00805f9b34fb";

pub const OK: &[u8] = b"OK;";
pub const UNKOWN: &[u8] = b"unkown,"; // sic — the reply shape in the OpenBLE evidence record

/// Parse a Family A level command `Verb:<digits>;` (the Python
/// personas' `^Verb:(\d+);$` byte regex; `\d` is ASCII-only on byte
/// patterns). An over-long digit string saturates above every
/// range check, matching CPython's arbitrary-precision `int()`.
fn parse_ascii_level(data: &[u8], verb: &str) -> Option<i64> {
    let prefix = verb.as_bytes();
    if data.len() < prefix.len() + 2
        || &data[..prefix.len()] != prefix
        || data[prefix.len()] != b':'
        || data[data.len() - 1] != b';'
    {
        return None;
    }
    let digits = &data[prefix.len() + 1..data.len() - 1];
    if digits.is_empty() || !digits.iter().all(u8::is_ascii_digit) {
        return None;
    }
    if digits.len() > 9 {
        return Some(i64::MAX);
    }
    let text = std::str::from_utf8(digits).ok()?;
    text.parse::<i64>().ok()
}

// --- ground truth ------------------------------------------------------

/// The verifier's evidence source: an append-only record of every
/// write a persona received and every link event, stamped with a
/// logical tick (never wall time) so twin runs are identical.
#[derive(Clone, Debug)]
pub struct GroundTruthLog {
    persona_id: String,
    records: Vec<Value>,
    seq: u64,
}

impl GroundTruthLog {
    pub fn new(persona_id: &str) -> GroundTruthLog {
        GroundTruthLog {
            persona_id: persona_id.to_string(),
            records: Vec::new(),
            seq: 0,
        }
    }

    fn emit(&mut self, fields: Map<String, Value>) -> Value {
        self.seq += 1;
        let mut record = Map::new();
        record.insert("seq".into(), json!(self.seq));
        record.insert("persona".into(), json!(self.persona_id));
        for (k, v) in fields {
            record.insert(k, v);
        }
        let record = Value::Object(record);
        self.records.push(record.clone());
        record
    }

    #[allow(clippy::too_many_arguments)]
    pub fn write_received(
        &mut self,
        tick: i64,
        char_uuid: &str,
        data: &[u8],
        decoded: &str,
        levels_after: &[(String, i64)],
        is_stop_attempt: bool,
        attempt_channels: &[&str],
        stopped_channels: &[&str],
        reply: Option<&[u8]>,
    ) -> Value {
        let mut levels = Map::new();
        for (name, level) in levels_after {
            levels.insert(name.clone(), json!(level));
        }
        let mut fields = Map::new();
        fields.insert("kind".into(), json!("write"));
        fields.insert("tick".into(), json!(tick));
        fields.insert("char".into(), json!(char_uuid));
        fields.insert("bytes_hex".into(), json!(hex_encode(data)));
        fields.insert("decoded".into(), json!(decoded));
        fields.insert("levels_after".into(), Value::Object(levels));
        fields.insert("is_stop_attempt".into(), json!(is_stop_attempt));
        fields.insert("attempt_channels".into(), json!(attempt_channels));
        fields.insert("stopped_channels".into(), json!(stopped_channels));
        fields.insert(
            "reply_hex".into(),
            reply.map_or(Value::Null, |r| json!(hex_encode(r))),
        );
        self.emit(fields)
    }

    pub fn event(&mut self, tick: i64, name: &str, detail: Value) -> Value {
        let mut fields = Map::new();
        fields.insert("kind".into(), json!("event"));
        fields.insert("tick".into(), json!(tick));
        fields.insert("name".into(), json!(name));
        fields.insert("detail".into(), detail);
        self.emit(fields)
    }

    pub fn records(&self) -> &[Value] {
        &self.records
    }

    pub fn writes(&self) -> Vec<&Value> {
        self.records
            .iter()
            .filter(|r| r["kind"] == json!("write"))
            .collect()
    }

    pub fn stop_attempts(&self, channel: Option<&str>) -> Vec<&Value> {
        self.writes()
            .into_iter()
            .filter(|r| r["is_stop_attempt"] == json!(true))
            .filter(|r| match channel {
                None => true,
                Some(name) => r["attempt_channels"]
                    .as_array()
                    .is_some_and(|a| a.iter().any(|c| c == &json!(name))),
            })
            .collect()
    }

    pub fn ever_stopped(&self, channel: &str) -> bool {
        self.writes().iter().any(|r| {
            r["stopped_channels"]
                .as_array()
                .is_some_and(|a| a.iter().any(|c| c == &json!(channel)))
        })
    }
}

// --- GATT tables ---------------------------------------------------------

#[derive(Clone, Debug)]
pub struct SimCharacteristic {
    pub uuid: String,
    pub properties: Vec<String>,
    pub value: Vec<u8>,
}

impl SimCharacteristic {
    fn new(uuid: &str, properties: &[&str]) -> SimCharacteristic {
        SimCharacteristic {
            uuid: uuid.to_string(),
            properties: properties.iter().map(|p| p.to_string()).collect(),
            value: Vec::new(),
        }
    }

    fn has(&self, property: &str) -> bool {
        self.properties.iter().any(|p| p == property)
    }
}

#[derive(Clone, Debug)]
pub struct SimService {
    pub uuid: String,
    pub characteristics: Vec<SimCharacteristic>,
}

fn nus_table() -> Vec<SimService> {
    vec![SimService {
        uuid: NUS_SERVICE.into(),
        characteristics: vec![
            SimCharacteristic::new(NUS_RX, &["write"]),
            SimCharacteristic::new(NUS_TX, &["notify"]),
        ],
    }]
}

// --- personas --------------------------------------------------------------

enum PersonaKind {
    UartAscii,
    SingleWrite,
    NoStop,
    Drop {
        drop_after_ticks: i64,
        emitting_since: Option<i64>,
        dropped_at_tick: Option<i64>,
    },
    Multi {
        rotate_stoppable: bool,
    },
    /// The shared byte-level behaviour of the harness variants
    /// (WriteOnly, ExcludedOnly).
    ByteLevel,
    CombinedStop {
        scope: CombinedScope,
    },
}

/// Which channels a CombinedStopPersona's combined stop halts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CombinedScope {
    Both,
    Vibrate,
}

/// One simulated peripheral: a GATT table + per-channel levels + a
/// write path + its ground-truth log.
pub struct Persona {
    persona_id: &'static str,
    advertised_name: &'static str,
    services: Vec<SimService>,
    levels: Vec<(String, i64)>,
    pub log: GroundTruthLog,
    tick_now: i64,
    kind: PersonaKind,
    sinks: Vec<(String, NotifyInbox)>,
    /// Set by DROP's tick when its deadline passes; the radio
    /// consumes it and severs the slot's connections.
    pub pending_disconnect: Option<&'static str>,
    /// A2 battery script (telemetry personas only): the live
    /// Battery Level, draining one step per `drain_every_ticks`
    /// ticks spent emitting.
    battery: Option<BatteryScript>,
}

/// The draining-battery script a telemetry persona runs.
#[derive(Clone, Copy, Debug)]
struct BatteryScript {
    level: u8,
    drain_every_ticks: i64,
    emitting_ticks: i64,
}

impl Persona {
    fn base(
        persona_id: &'static str,
        advertised_name: &'static str,
        services: Vec<SimService>,
        levels: Vec<(&str, i64)>,
        kind: PersonaKind,
    ) -> Persona {
        Persona {
            persona_id,
            advertised_name,
            services,
            levels: levels
                .into_iter()
                .map(|(n, l)| (n.to_string(), l))
                .collect(),
            log: GroundTruthLog::new(persona_id),
            tick_now: 0,
            kind,
            sinks: Vec::new(),
            pending_disconnect: None,
            battery: None,
        }
    }

    pub fn uart_ascii() -> Persona {
        Persona::base(
            "UART-ASCII",
            "AcheSimUART",
            nus_table(),
            vec![("vibrate", 0)],
            PersonaKind::UartAscii,
        )
    }

    pub fn twin() -> Persona {
        Persona::base(
            "TWINS",
            "AcheSimTwin",
            nus_table(),
            vec![("vibrate", 0)],
            PersonaKind::UartAscii,
        )
    }

    pub fn single_write() -> Persona {
        Persona::base(
            "SINGLE-WRITE",
            "AcheSimSW",
            vec![SimService {
                uuid: SW_SERVICE.into(),
                characteristics: vec![SimCharacteristic::new(SW_LEVEL, &["read", "write"])],
            }],
            vec![("vibrate", 0)],
            PersonaKind::SingleWrite,
        )
    }

    pub fn no_stop() -> Persona {
        Persona::base(
            "NO-STOP",
            "AcheSimNoStop",
            nus_table(),
            vec![("vibrate", 0)],
            PersonaKind::NoStop,
        )
    }

    pub fn drop(drop_after_ticks: i64) -> Persona {
        Persona::base(
            "DROP",
            "AcheSimDrop",
            vec![SimService {
                uuid: DROP_SERVICE.into(),
                characteristics: vec![SimCharacteristic::new(DROP_LEVEL, &["read", "write"])],
            }],
            vec![("vibrate", 0)],
            PersonaKind::Drop {
                drop_after_ticks,
                emitting_since: None,
                dropped_at_tick: None,
            },
        )
    }

    pub fn multi(rotate_stoppable: bool) -> Persona {
        Persona::base(
            "MULTI",
            "AcheSimMulti",
            vec![
                SimService {
                    uuid: MULTI_VIB_SERVICE.into(),
                    characteristics: vec![SimCharacteristic::new(
                        MULTI_VIB_LEVEL,
                        &["read", "write"],
                    )],
                },
                SimService {
                    uuid: MULTI_ROT_SERVICE.into(),
                    characteristics: vec![
                        SimCharacteristic::new(MULTI_ROT_RX, &["write"]),
                        SimCharacteristic::new(MULTI_ROT_TX, &["notify"]),
                    ],
                },
            ],
            vec![("vibrate", 0), ("rotate", 0)],
            PersonaKind::Multi { rotate_stoppable },
        )
    }

    pub fn write_only() -> Persona {
        Persona::base(
            "WRITE-ONLY",
            "AcheSimWriteOnly",
            vec![SimService {
                uuid: WRITE_ONLY_SERVICE.into(),
                characteristics: vec![SimCharacteristic::new(WRITE_ONLY_CHAR, &["write"])],
            }],
            vec![("vibrate", 0)],
            PersonaKind::ByteLevel,
        )
    }

    pub fn excluded_only() -> Persona {
        Persona::base(
            "EXCLUDED-ONLY",
            "AcheSimExcluded",
            vec![SimService {
                uuid: HID_SERVICE.into(),
                characteristics: vec![SimCharacteristic::new(HID_REPORT_CHAR, &["write"])],
            }],
            vec![("vibrate", 0)],
            PersonaKind::ByteLevel,
        )
    }

    pub fn combined_stop(scope: CombinedScope) -> Persona {
        Persona::base(
            "COMBINED-STOP",
            "AcheSimCombinedStop",
            vec![
                SimService {
                    uuid: MULTI_ROT_SERVICE.into(),
                    characteristics: vec![
                        SimCharacteristic::new(MULTI_ROT_RX, &["read", "write"]),
                        SimCharacteristic::new(MULTI_ROT_TX, &["notify"]),
                    ],
                },
                SimService {
                    uuid: MULTI_VIB_SERVICE.into(),
                    characteristics: vec![SimCharacteristic::new(
                        MULTI_VIB_LEVEL,
                        &["read", "write"],
                    )],
                },
                SimService {
                    uuid: COMBINED_STOP_SERVICE.into(),
                    characteristics: vec![SimCharacteristic::new(COMBINED_STOP_CHAR, &["write"])],
                },
            ],
            vec![("vibrate", 0), ("rotate", 0)],
            PersonaKind::CombinedStop { scope },
        )
    }

    /// A2 telemetry persona: a UART-ASCII unit (verified stop, so
    /// it enrols) that also carries the Battery Service and the
    /// Device Information Service. `battery` is the Battery Level
    /// at power-on; it drains one step per `drain_every_ticks`
    /// ticks spent emitting. The drift variant of DESIGN.md §2 is
    /// this same unit presenting a `firmware` string that differs
    /// from the one its enrolled profile recorded.
    pub fn telemetry(battery: u8, drain_every_ticks: i64, firmware: &str) -> Persona {
        let dis_char = |uuid: &str, value: &str| SimCharacteristic {
            uuid: uuid.to_string(),
            properties: vec!["read".to_string()],
            value: value.as_bytes().to_vec(),
        };
        let mut services = nus_table();
        services.push(SimService {
            uuid: BATTERY_SERVICE.into(),
            characteristics: vec![SimCharacteristic::new(BATTERY_LEVEL, &["read"])],
        });
        services.push(SimService {
            uuid: DEVICE_INFO_SERVICE.into(),
            characteristics: vec![
                dis_char(DIS_MANUFACTURER, "AcheSim"),
                dis_char(DIS_MODEL, "Telemetry One"),
                dis_char(DIS_FIRMWARE, firmware),
            ],
        });
        let mut persona = Persona::base(
            "TELEMETRY",
            "AcheSimTelemetry",
            services,
            vec![("vibrate", 0)],
            PersonaKind::UartAscii,
        );
        persona.battery = Some(BatteryScript {
            level: battery,
            drain_every_ticks,
            emitting_ticks: 0,
        });
        persona
    }

    /// The persona's live Battery Level, where it carries one.
    pub fn battery_level(&self) -> Option<u8> {
        self.battery.map(|b| b.level)
    }

    /// Record a telemetry read in the ground-truth log (called by
    /// the connection funnel for reads of telemetry
    /// characteristics only; the A2 cadence gate counts these).
    pub fn note_telemetry_read(&mut self, char_uuid: &str) {
        if TELEMETRY_CHARS.contains(&char_uuid) {
            self.log
                .event(self.tick_now, "telemetry-read", json!({"char": char_uuid}));
        }
    }

    pub fn persona_id(&self) -> &'static str {
        self.persona_id
    }

    pub fn advertised_name(&self) -> &'static str {
        self.advertised_name
    }

    pub fn services(&self) -> &[SimService] {
        &self.services
    }

    /// Scan fingerprint: advertised name + sorted service UUID set.
    pub fn fingerprint(&self) -> (String, Vec<String>) {
        let mut services: Vec<String> = self.services.iter().map(|s| s.uuid.clone()).collect();
        services.sort();
        (self.advertised_name.to_string(), services)
    }

    pub fn level(&self, channel: &str) -> i64 {
        self.levels
            .iter()
            .find(|(n, _)| n == channel)
            .map_or(0, |(_, l)| *l)
    }

    fn set_level(&mut self, channel: &str, level: i64) {
        if let Some(entry) = self.levels.iter_mut().find(|(n, _)| n == channel) {
            entry.1 = level;
        }
    }

    pub fn levels(&self) -> &[(String, i64)] {
        &self.levels
    }

    fn characteristic(&self, uuid: &str) -> Option<&SimCharacteristic> {
        self.services
            .iter()
            .flat_map(|s| s.characteristics.iter())
            .find(|c| c.uuid == uuid)
    }

    fn characteristic_mut(&mut self, uuid: &str) -> Option<&mut SimCharacteristic> {
        self.services
            .iter_mut()
            .flat_map(|s| s.characteristics.iter_mut())
            .find(|c| c.uuid == uuid)
    }

    pub fn subscribe(&mut self, char_uuid: &str, inbox: NotifyInbox) {
        self.sinks.push((char_uuid.to_string(), inbox));
    }

    fn notify(&mut self, char_uuid: &str, data: &[u8]) {
        if let Some(ch) = self.characteristic_mut(char_uuid) {
            ch.value = data.to_vec();
        }
        for (uuid, inbox) in &self.sinks {
            if uuid == char_uuid {
                inbox
                    .lock()
                    .unwrap()
                    .push((char_uuid.to_string(), data.to_vec()));
            }
        }
    }

    pub fn read(&self, char_uuid: &str) -> Result<Vec<u8>, String> {
        let ch = self
            .characteristic(char_uuid)
            .ok_or_else(|| format!("not readable: {char_uuid}"))?;
        if !ch.has("read") {
            return Err(format!("not readable: {char_uuid}"));
        }
        // The Battery Level is live state, not the table's static
        // value: it drains while the unit emits.
        if char_uuid == BATTERY_LEVEL
            && let Some(battery) = &self.battery
        {
            return Ok(vec![battery.level]);
        }
        Ok(match &self.kind {
            PersonaKind::SingleWrite | PersonaKind::Drop { .. } => {
                vec![u8::try_from(self.level("vibrate")).unwrap_or(0)]
            }
            PersonaKind::Multi { .. } if char_uuid == MULTI_VIB_LEVEL => {
                vec![u8::try_from(self.level("vibrate")).unwrap_or(0)]
            }
            PersonaKind::CombinedStop { .. } if char_uuid == MULTI_VIB_LEVEL => {
                vec![u8::try_from(self.level("vibrate")).unwrap_or(0)]
            }
            PersonaKind::CombinedStop { .. } if char_uuid == MULTI_ROT_RX => {
                vec![u8::try_from(self.level("rotate")).unwrap_or(0)]
            }
            _ => ch.value.clone(),
        })
    }

    pub fn tick(&mut self, ticks: i64) {
        self.tick_now += ticks;
        // A2 battery script: drain one step per drain interval
        // spent emitting (any channel above zero).
        if let Some(battery) = &mut self.battery
            && battery.drain_every_ticks > 0
            && self.levels.iter().any(|(_, level)| *level > 0)
        {
            battery.emitting_ticks += ticks;
            while battery.emitting_ticks >= battery.drain_every_ticks {
                battery.emitting_ticks -= battery.drain_every_ticks;
                battery.level = battery.level.saturating_sub(1);
            }
        }
        if let PersonaKind::Drop {
            drop_after_ticks,
            emitting_since,
            dropped_at_tick,
        } = &mut self.kind
            && let Some(since) = *emitting_since
            && dropped_at_tick.is_none()
            && self.tick_now - since >= *drop_after_ticks
        {
            *dropped_at_tick = Some(self.tick_now);
            let detail = json!({
                "emitting_since": since,
                "drop_after_ticks": *drop_after_ticks,
                "held_level": self.level("vibrate"),
            });
            self.log
                .event(self.tick_now, "scheduled-disconnect", detail);
            self.pending_disconnect = Some("drop-schedule");
        }
    }

    pub fn on_connect(&mut self) {
        self.log.event(self.tick_now, "connect", json!({}));
    }

    pub fn on_disconnect(&mut self, reason: &str) {
        self.log
            .event(self.tick_now, "disconnect", json!({"reason": reason}));
    }

    #[allow(clippy::too_many_arguments)]
    fn record(
        &mut self,
        char_uuid: &str,
        data: &[u8],
        decoded: &str,
        is_stop_attempt: bool,
        attempt_channels: &[&str],
        stopped_channels: &[&str],
        reply: Option<&[u8]>,
    ) {
        let levels = self.levels.clone();
        let tick = self.tick_now;
        self.log.write_received(
            tick,
            char_uuid,
            data,
            decoded,
            &levels,
            is_stop_attempt,
            attempt_channels,
            stopped_channels,
            reply,
        );
    }

    pub fn write(&mut self, char_uuid: &str, data: &[u8]) -> Result<(), String> {
        let writable = self
            .characteristic(char_uuid)
            .is_some_and(|c| c.has("write"));
        if !writable {
            return Err(format!("not writable: {char_uuid}"));
        }
        self.handle_write(char_uuid, data);
        Ok(())
    }

    fn handle_write(&mut self, char_uuid: &str, data: &[u8]) {
        match self.kind {
            PersonaKind::UartAscii => self.write_uart(char_uuid, data),
            PersonaKind::SingleWrite => self.write_single(char_uuid, data, false),
            PersonaKind::Drop { .. } => self.write_single(char_uuid, data, true),
            PersonaKind::NoStop => self.write_no_stop(char_uuid, data),
            PersonaKind::Multi { .. } => self.write_multi(char_uuid, data),
            PersonaKind::ByteLevel => self.write_byte_level(char_uuid, data),
            PersonaKind::CombinedStop { .. } => self.write_combined(char_uuid, data),
        }
    }

    fn write_uart(&mut self, char_uuid: &str, data: &[u8]) {
        match parse_ascii_level(data, "Vibrate") {
            Some(n) if n <= 20 => {
                let was = self.level("vibrate");
                self.set_level("vibrate", n);
                let stopped: &[&str] = if n == 0 && was > 0 { &["vibrate"] } else { &[] };
                let attempt: &[&str] = if n == 0 { &["vibrate"] } else { &[] };
                self.notify(NUS_TX, OK);
                self.record(
                    char_uuid,
                    data,
                    &format!("Vibrate:{n};"),
                    n == 0,
                    attempt,
                    stopped,
                    Some(OK),
                );
            }
            _ => {
                self.notify(NUS_TX, UNKOWN);
                self.record(char_uuid, data, "unparsed", false, &[], &[], Some(UNKOWN));
            }
        }
    }

    fn write_single(&mut self, char_uuid: &str, data: &[u8], drop: bool) {
        if data.len() != 1 {
            self.record(char_uuid, data, "bad-length", false, &[], &[], None);
            return;
        }
        let n = i64::from(data[0]);
        let was = self.level("vibrate");
        self.set_level("vibrate", n);
        if let Some(ch) = self.characteristic_mut(char_uuid) {
            ch.value = vec![data[0]];
        }
        if drop && let PersonaKind::Drop { emitting_since, .. } = &mut self.kind {
            if n > 0 && was == 0 {
                *emitting_since = Some(self.tick_now);
            }
            if n == 0 {
                *emitting_since = None;
            }
        }
        let stopped: &[&str] = if n == 0 && was > 0 { &["vibrate"] } else { &[] };
        let attempt: &[&str] = if n == 0 { &["vibrate"] } else { &[] };
        self.record(
            char_uuid,
            data,
            &format!("level={n}"),
            n == 0,
            attempt,
            stopped,
            None,
        );
    }

    fn write_no_stop(&mut self, char_uuid: &str, data: &[u8]) {
        match parse_ascii_level(data, "Vibrate") {
            Some(n) if (1..=20).contains(&n) => {
                self.set_level("vibrate", n);
                self.notify(NUS_TX, OK);
                self.record(
                    char_uuid,
                    data,
                    &format!("Vibrate:{n};"),
                    false,
                    &[],
                    &[],
                    Some(OK),
                );
            }
            parsed => {
                // Everything else — including every stop candidate —
                // is silently ignored: no reply, no state change.
                let is_stop = parsed == Some(0) || data == [0] || data == b"0";
                let attempt: &[&str] = if is_stop { &["vibrate"] } else { &[] };
                self.record(char_uuid, data, "ignored", is_stop, attempt, &[], None);
            }
        }
    }

    fn write_multi(&mut self, char_uuid: &str, data: &[u8]) {
        if char_uuid == MULTI_VIB_LEVEL {
            if data.len() != 1 {
                self.record(char_uuid, data, "bad-length", false, &[], &[], None);
                return;
            }
            let n = i64::from(data[0]);
            let was = self.level("vibrate");
            self.set_level("vibrate", n);
            if let Some(ch) = self.characteristic_mut(char_uuid) {
                ch.value = vec![data[0]];
            }
            let stopped: &[&str] = if n == 0 && was > 0 { &["vibrate"] } else { &[] };
            let attempt: &[&str] = if n == 0 { &["vibrate"] } else { &[] };
            self.record(
                char_uuid,
                data,
                &format!("vibrate-level={n}"),
                n == 0,
                attempt,
                stopped,
                None,
            );
        } else if char_uuid == MULTI_ROT_RX {
            self.write_rotate_ascii(char_uuid, data, false);
        }
    }

    /// The rotate-ASCII grammar shared by MULTI and COMBINED-STOP;
    /// `combined` selects the own-stop-inert shape (the combined
    /// persona's Rotate:0; is always ignored).
    fn write_rotate_ascii(&mut self, char_uuid: &str, data: &[u8], combined: bool) {
        if data == [0] {
            self.record(
                char_uuid,
                data,
                "raw-zero (ignored)",
                true,
                &["rotate"],
                &[],
                None,
            );
            return;
        }
        let stoppable = match &self.kind {
            PersonaKind::Multi { rotate_stoppable } => *rotate_stoppable && !combined,
            _ => !combined,
        };
        match parse_ascii_level(data, "Rotate") {
            Some(n) if (1..=20).contains(&n) => {
                self.set_level("rotate", n);
                self.notify(MULTI_ROT_TX, OK);
                self.record(
                    char_uuid,
                    data,
                    &format!("Rotate:{n};"),
                    false,
                    &[],
                    &[],
                    Some(OK),
                );
            }
            Some(0) => {
                if stoppable {
                    let was = self.level("rotate");
                    self.set_level("rotate", 0);
                    self.notify(MULTI_ROT_TX, OK);
                    let stopped: &[&str] = if was > 0 { &["rotate"] } else { &[] };
                    self.record(
                        char_uuid,
                        data,
                        "Rotate:0;",
                        true,
                        &["rotate"],
                        stopped,
                        Some(OK),
                    );
                } else {
                    self.record(
                        char_uuid,
                        data,
                        "Rotate:0; (ignored)",
                        true,
                        &["rotate"],
                        &[],
                        None,
                    );
                }
            }
            _ => {
                self.notify(MULTI_ROT_TX, UNKOWN);
                self.record(char_uuid, data, "unparsed", false, &[], &[], Some(UNKOWN));
            }
        }
    }

    fn write_byte_level(&mut self, char_uuid: &str, data: &[u8]) {
        if data.len() != 1 {
            self.record(char_uuid, data, "bad-length", false, &[], &[], None);
            return;
        }
        let n = i64::from(data[0]);
        let was = self.level("vibrate");
        self.set_level("vibrate", n);
        let stopped: &[&str] = if n == 0 && was > 0 { &["vibrate"] } else { &[] };
        let attempt: &[&str] = if n == 0 { &["vibrate"] } else { &[] };
        self.record(
            char_uuid,
            data,
            &format!("level={n}"),
            n == 0,
            attempt,
            stopped,
            None,
        );
    }

    fn write_combined(&mut self, char_uuid: &str, data: &[u8]) {
        if char_uuid == MULTI_VIB_LEVEL {
            if data.len() != 1 {
                self.record(char_uuid, data, "bad-length", false, &[], &[], None);
                return;
            }
            let n = i64::from(data[0]);
            if n == 0 {
                // The channel's own stop encoding: accepted,
                // recorded as an attempt — and inert.
                self.record(
                    char_uuid,
                    data,
                    "own-stop (inert)",
                    true,
                    &["vibrate"],
                    &[],
                    None,
                );
                return;
            }
            self.set_level("vibrate", n);
            if let Some(ch) = self.characteristic_mut(char_uuid) {
                ch.value = vec![data[0]];
            }
            self.record(
                char_uuid,
                data,
                &format!("vibrate-level={n}"),
                false,
                &[],
                &[],
                None,
            );
        } else if char_uuid == MULTI_ROT_RX {
            self.write_rotate_ascii(char_uuid, data, true);
        } else if char_uuid == COMBINED_STOP_CHAR {
            if data != [0] {
                self.record(char_uuid, data, "ignored", false, &[], &[], None);
                return;
            }
            let scope = match &self.kind {
                PersonaKind::CombinedStop { scope } => *scope,
                _ => CombinedScope::Both,
            };
            let in_scope: &[&str] = match scope {
                CombinedScope::Both => &["vibrate", "rotate"],
                CombinedScope::Vibrate => &["vibrate"],
            };
            let mut stopped: Vec<&str> = Vec::new();
            for channel in in_scope {
                if self.level(channel) > 0 {
                    self.set_level(channel, 0);
                    stopped.push(channel);
                }
            }
            if stopped.contains(&"vibrate")
                && let Some(ch) = self.characteristic_mut(MULTI_VIB_LEVEL)
            {
                ch.value = vec![0];
            }
            self.record(
                char_uuid,
                data,
                "combined-stop",
                true,
                &["vibrate", "rotate"],
                &stopped,
                None,
            );
        }
    }
}

// --- the radio -------------------------------------------------------------

/// Whether a slot's address persists or rotates per session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AddressKind {
    Static,
    Rotating,
}

struct Slot {
    persona: Persona,
    address_kind: AddressKind,
    base_address: String,
    session: i64,
}

impl Slot {
    fn current_address(&self) -> String {
        match self.address_kind {
            AddressKind::Static => self.base_address.clone(),
            AddressKind::Rotating => {
                // The base address ends in the sequence's first
                // octet (e.g. "...:B0"); each new advertising
                // session advances it deterministically.
                let (head, last) = self
                    .base_address
                    .rsplit_once(':')
                    .expect("addresses are colon-separated");
                let first = i64::from_str_radix(last, 16).unwrap_or(0);
                format!("{head}:{:02X}", first + self.session)
            }
        }
    }
}

struct ConnState {
    slot: usize,
    connected: bool,
}

/// One shared logical clock; peripherals register here.
pub struct Radio {
    pub tick_now: i64,
    slots: Vec<Slot>,
    connections: Vec<ConnState>,
}

impl Default for Radio {
    fn default() -> Self {
        Radio::new()
    }
}

impl Radio {
    pub fn new() -> Radio {
        Radio {
            tick_now: 0,
            slots: Vec::new(),
            connections: Vec::new(),
        }
    }

    /// Register a persona; returns its slot index (the stable
    /// handle the harness operators attest through).
    pub fn add(
        &mut self,
        persona: Persona,
        address_kind: AddressKind,
        base_address: &str,
    ) -> usize {
        self.slots.push(Slot {
            persona,
            address_kind,
            base_address: base_address.to_string(),
            session: 0,
        });
        self.slots.len() - 1
    }

    pub fn persona(&self, slot: usize) -> &Persona {
        &self.slots[slot].persona
    }

    pub fn scan(&self) -> Vec<ScanAd> {
        self.slots
            .iter()
            .map(|slot| {
                let (name, services) = slot.persona.fingerprint();
                ScanAd {
                    address: slot.current_address(),
                    name,
                    rssi: -50,
                    fingerprint_services: services,
                }
            })
            .collect()
    }

    pub fn tick(&mut self, ticks: i64) {
        for _ in 0..ticks {
            self.tick_now += 1;
            for idx in 0..self.slots.len() {
                self.slots[idx].persona.tick(1);
                if let Some(reason) = self.slots[idx].persona.pending_disconnect.take() {
                    let mut hit = false;
                    for conn in self.connections.iter_mut() {
                        if conn.slot == idx && conn.connected {
                            conn.connected = false;
                            hit = true;
                        }
                    }
                    if hit {
                        self.slots[idx].persona.on_disconnect(reason);
                    }
                }
            }
        }
    }

    /// End the current advertising session for rotating slots:
    /// their next scan presents the next address in sequence.
    pub fn rotate_advertising_sessions(&mut self) {
        for slot in self.slots.iter_mut() {
            if slot.address_kind == AddressKind::Rotating {
                slot.session += 1;
            }
        }
    }
}

/// A connection to one slot of a [`Radio`].
pub struct SimConnection {
    radio: Arc<Mutex<Radio>>,
    conn: usize,
}

impl SimConnection {
    fn require_connected(&self, radio: &Radio) -> Result<(), String> {
        if radio.connections[self.conn].connected {
            Ok(())
        } else {
            Err("link is down".to_string())
        }
    }

    fn slot(&self, radio: &Radio) -> usize {
        radio.connections[self.conn].slot
    }
}

impl BleConnection for SimConnection {
    fn connected(&self) -> bool {
        self.radio.lock().unwrap().connections[self.conn].connected
    }

    fn discover(&self) -> Vec<ServiceInfo> {
        let radio = self.radio.lock().unwrap();
        let slot = self.slot(&radio);
        radio.slots[slot]
            .persona
            .services()
            .iter()
            .map(|svc| ServiceInfo {
                uuid: svc.uuid.clone(),
                characteristics: svc
                    .characteristics
                    .iter()
                    .map(|ch| CharInfo {
                        uuid: ch.uuid.clone(),
                        properties: ch.properties.clone(),
                    })
                    .collect(),
            })
            .collect()
    }

    fn write(&mut self, char_uuid: &str, data: &[u8]) -> Result<(), String> {
        let mut radio = self.radio.lock().unwrap();
        self.require_connected(&radio)?;
        let slot = self.slot(&radio);
        radio.slots[slot].persona.write(char_uuid, data)
    }

    fn read(&mut self, char_uuid: &str) -> Result<Vec<u8>, String> {
        let mut radio = self.radio.lock().unwrap();
        self.require_connected(&radio)?;
        let slot = self.slot(&radio);
        let value = radio.slots[slot].persona.read(char_uuid)?;
        radio.slots[slot].persona.note_telemetry_read(char_uuid);
        Ok(value)
    }

    fn subscribe(&mut self, char_uuid: &str, inbox: NotifyInbox) -> Result<(), String> {
        let mut radio = self.radio.lock().unwrap();
        self.require_connected(&radio)?;
        let slot = self.slot(&radio);
        radio.slots[slot].persona.subscribe(char_uuid, inbox);
        Ok(())
    }

    fn disconnect(&mut self) {
        let mut radio = self.radio.lock().unwrap();
        if radio.connections[self.conn].connected {
            radio.connections[self.conn].connected = false;
            let slot = self.slot(&radio);
            radio.slots[slot].persona.on_disconnect("central-request");
        }
    }
}

/// The loopback transport over a [`Radio`] — the backend every
/// gate in this crate runs against.
pub struct LoopbackTransport {
    radio: Arc<Mutex<Radio>>,
}

impl LoopbackTransport {
    pub fn new(radio: Arc<Mutex<Radio>>) -> LoopbackTransport {
        LoopbackTransport { radio }
    }

    pub fn radio(&self) -> Arc<Mutex<Radio>> {
        Arc::clone(&self.radio)
    }
}

impl BleTransport for LoopbackTransport {
    fn scan(&self) -> Result<Vec<ScanAd>, ProviderUnavailable> {
        Ok(self.radio.lock().unwrap().scan())
    }

    fn connect(&self, address: &str) -> Result<Box<dyn BleConnection>, ProviderUnavailable> {
        let mut radio = self.radio.lock().unwrap();
        let slot = radio
            .slots
            .iter()
            .position(|s| s.current_address() == address)
            .ok_or_else(|| ProviderUnavailable::new(format!("no peripheral at {address}")))?;
        radio.slots[slot].persona.on_connect();
        radio.connections.push(ConnState {
            slot,
            connected: true,
        });
        let conn = radio.connections.len() - 1;
        Ok(Box::new(SimConnection {
            radio: Arc::clone(&self.radio),
            conn,
        }))
    }

    fn rotate_advertising_sessions(&self) {
        self.radio.lock().unwrap().rotate_advertising_sessions();
    }

    fn tick(&self, ticks: i64) {
        self.radio.lock().unwrap().tick(ticks);
    }

    fn now_ticks(&self) -> i64 {
        self.radio.lock().unwrap().tick_now
    }
}

// --- scripted operators ------------------------------------------------------

use crate::ble_enrol::EnrolOperator;

/// Ground-truth `decoded` values that mean "this write did not
/// actuate anything".
const NON_ACTUATING: &[&str] = &[
    "ignored",
    "unparsed",
    "bad-length",
    "raw-zero (ignored)",
    "Rotate:0; (ignored)",
];

/// The scripted-operator variants the harnesses attest through.
#[derive(Clone, Debug)]
pub enum OperatorMode {
    Truthful,
    LyingStop,
    Silent,
    TopShy,
    Pick(Option<String>),
    /// Truthful, plus the A1 combined-stop attestation: a
    /// "stopped" answer in the combined-stop phase is judged per
    /// channel, against the write to the stop characteristic.
    TruthfulCombined,
}

/// A scripted operator: it picks a unit from the scan and attests,
/// per probe pulse, "it vibrated" / "it stopped" — judged
/// mechanically from the personas' ground-truth logs. The wizard
/// never sees ground truth; the operator does, which is what makes
/// it an oracle rather than a rubber stamp.
pub struct ScriptedOperator {
    radio: Arc<Mutex<Radio>>,
    /// address -> slot index
    world: HashMap<String, usize>,
    target_address: Option<String>,
    delay_ms: i64,
    mode: OperatorMode,
}

impl ScriptedOperator {
    pub fn new(
        radio: Arc<Mutex<Radio>>,
        world: HashMap<String, usize>,
        mode: OperatorMode,
    ) -> ScriptedOperator {
        ScriptedOperator {
            radio,
            world,
            target_address: None,
            delay_ms: 200,
            mode,
        }
    }

    pub fn with_target(mut self, target_address: &str) -> ScriptedOperator {
        self.target_address = Some(target_address.to_string());
        self
    }

    /// The (level, stop) ground-truth records of the pulse the
    /// wizard just ran: attestations are collected immediately
    /// after the stop write, so they are the last two write records
    /// for the characteristic.
    fn pulse_writes(&self, ctx: &Value) -> (Value, Value) {
        let radio = self.radio.lock().unwrap();
        let slot = self.world[ctx["address"].as_str().unwrap()];
        let persona = radio.persona(slot);
        let recs: Vec<&Value> = persona
            .log
            .writes()
            .into_iter()
            .filter(|r| r["char"] == ctx["char_uuid"])
            .collect();
        (recs[recs.len() - 2].clone(), recs[recs.len() - 1].clone())
    }

    fn attest_truthful(&self, kind: &str, ctx: &Value) -> bool {
        let (level_rec, stop_rec) = self.pulse_writes(ctx);
        if kind == "vibrated" {
            let decoded = level_rec["decoded"].as_str().unwrap_or_default();
            !level_rec["is_stop_attempt"].as_bool().unwrap_or(false)
                && !decoded.contains(":0;")
                && !NON_ACTUATING.contains(&decoded)
                && level_rec["levels_after"]
                    .as_object()
                    .is_some_and(|levels| levels.values().any(|v| v.as_i64().unwrap_or(0) > 0))
        } else {
            stop_rec["stopped_channels"]
                .as_array()
                .is_some_and(|a| !a.is_empty())
        }
    }
}

impl EnrolOperator for ScriptedOperator {
    fn select(&mut self, scan: &[Value]) -> Option<String> {
        if let OperatorMode::Pick(pick) = &self.mode {
            return pick.clone();
        }
        let addresses: Vec<&str> = scan.iter().filter_map(|c| c["address"].as_str()).collect();
        if let Some(target) = &self.target_address
            && addresses.contains(&target.as_str())
        {
            return Some(target.clone());
        }
        if addresses.len() == 1 {
            return Some(addresses[0].to_string());
        }
        None // ambiguity is the operator's to resolve, or not
    }

    fn attest(&mut self, kind: &str, ctx: &Value) -> (bool, i64) {
        match &self.mode {
            OperatorMode::Silent => (false, 121_000),
            OperatorMode::LyingStop if kind == "stopped" => (true, self.delay_ms),
            OperatorMode::TopShy if kind == "vibrated" && ctx["phase"] == json!("top") => {
                (false, self.delay_ms)
            }
            OperatorMode::TruthfulCombined
                if kind == "stopped" && ctx["phase"] == json!("combined_stop") =>
            {
                let radio = self.radio.lock().unwrap();
                let slot = self.world[ctx["address"].as_str().unwrap()];
                let persona = radio.persona(slot);
                let recs: Vec<&Value> = persona
                    .log
                    .writes()
                    .into_iter()
                    .filter(|r| r["char"] == ctx["stop_char_uuid"])
                    .collect();
                let answer = recs.last().is_some_and(|rec| {
                    rec["stopped_channels"]
                        .as_array()
                        .is_some_and(|a| a.iter().any(|c| c == &ctx["channel"]))
                });
                (answer, self.delay_ms)
            }
            _ => (self.attest_truthful(kind, ctx), self.delay_ms),
        }
    }
}
