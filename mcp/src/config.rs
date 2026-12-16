//! Fail-closed configuration. Unknown keys, out-of-range values, and
//! malformed hosts are refused with a structured error; nothing is
//! silently defaulted past validation.
//!
//! S1 note: `intensity_ceiling` and `watchdog_secs` are parsed, validated,
//! and reported only. They bind output from S2, when an output path exists.

use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::decide::Feature;
use crate::error::{ErrorCode, Result, err};
use crate::game::{self, GameConfig};
use crate::rumble::{self, Mapping, Motor, RumbleConfig, SourceRegistration};

/// Environment variable naming the config file. Unset means defaults.
/// (Renamed from `LOVENSE_MCP_CONFIG` in the ache unification; the old
/// name is no longer read — see the merge report's breaking changes.)
pub const CONFIG_ENV: &str = "ACHE_MCP_CONFIG";

/// The XDG config file consulted when `ACHE_MCP_CONFIG` is unset:
/// `$XDG_CONFIG_HOME/ache/ache.toml`, falling back to
/// `~/.config/ache/ache.toml` when `XDG_CONFIG_HOME` is unset or
/// empty (the XDG base-directory rule). `None` when neither
/// variable yields a home.
pub fn xdg_config_path() -> Option<PathBuf> {
    xdg_config_path_from(
        std::env::var_os("XDG_CONFIG_HOME"),
        std::env::var_os("HOME"),
    )
}

fn xdg_config_path_from(
    xdg: Option<std::ffi::OsString>,
    home: Option<std::ffi::OsString>,
) -> Option<PathBuf> {
    let base = match xdg {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ => PathBuf::from(home?).join(".config"),
    };
    Some(base.join("ache").join("ache.toml"))
}
/// Default device-scan window for the Buttplug provider, milliseconds.
pub const BUTTPLUG_SCAN_MS_DEFAULT: u32 = 1500;
pub const BUTTPLUG_SCAN_MS_MIN: u32 = 100;
pub const BUTTPLUG_SCAN_MS_MAX: u32 = 10_000;
/// Largest config file accepted, in bytes.
pub const CONFIG_BYTES_MAX: u64 = 64 * 1024;
/// Default password-store path of the Lovense developer token. The
/// config names a path, never a value: credentials live in the
/// password store and are loaded at runtime (D-1451).
pub const SERVER_API_TOKEN_PASS_ENTRY_DEFAULT: &str = "lovense/ntr/token";
/// Default password-store path of the paired user id, placed there
/// by the Owner as the final step of QR pairing (D-1451).
pub const SERVER_API_UID_PASS_ENTRY_DEFAULT: &str = "lovense/ntr/uid";
/// Longest password-store path accepted, in bytes.
pub const PASS_ENTRY_BYTES_MAX: usize = 128;
/// Highest intensity the Lovense API accepts; also the default ceiling.
pub const INTENSITY_CEILING_MAX: u8 = 20;
pub const WATCHDOG_SECS_MIN: u8 = 1;
pub const WATCHDOG_SECS_MAX: u8 = 60;
/// Default password-store path of the XToys webhook id (DESIGN
/// §5.2; custody ruled by the Owner 2026-11-30, Q2). The config
/// names a path, never a value — the id is a bearer capability and
/// is loaded at runtime like every other credential in this file.
pub const XTOYS_WEBHOOK_ID_PASS_ENTRY_DEFAULT: &str = "xtoys/webhook-id";
/// Most XToys devices one config may declare.
pub const XTOYS_DEVICES_MAX: usize = 32;
/// Most capabilities one declared XToys device may carry.
pub const XTOYS_CAPABILITIES_MAX: usize = 16;
/// Longest XToys device slug, in bytes. A slug is the id ache and
/// the reference script agree on: `xtoys:<slug>`.
pub const XTOYS_SLUG_BYTES_MAX: usize = 64;
/// Longest DNS name, in bytes.
pub const HOST_BYTES_MAX: usize = 253;
pub const PORT_DEFAULT: u16 = 20010;
/// Default port of an external Intiface instance for the
/// `[intiface]` client provider (#251 landing, Owner decision 66,
/// 2026-12-06): the measured default from the specification of
/// record. A DEFAULT only — host and port are always
/// configuration, never constants: the instance's port moves.
pub const INTIFACE_PORT_DEFAULT: u16 = 62346;
/// Default host of an external Intiface instance, as measured
/// (the connection URL is built on 127.0.0.1).
pub const INTIFACE_HOST_DEFAULT: &str = "127.0.0.1";
pub const WATCHDOG_SECS_DEFAULT: u8 = 5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransportKind {
    Mock,
    Real,
}

impl TransportKind {
    pub fn as_str(self) -> &'static str {
        match self {
            TransportKind::Mock => "mock",
            TransportKind::Real => "real",
        }
    }
}

/// Validated configuration. Only constructed through `from_toml_str`,
/// `load`, or `Default`, so every instance satisfies the field ranges.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub transport: TransportKind,
    /// Empty means no target: no network call is ever made.
    pub host: String,
    pub port: u16,
    pub use_https: bool,
    pub intensity_ceiling: u8,
    pub watchdog_secs: u8,
    /// Whether the embedded Buttplug provider runs at all. Default on:
    /// the unified server serves both providers unless told otherwise.
    pub buttplug_enabled: bool,
    /// How long one Buttplug discovery scan listens, in milliseconds.
    pub buttplug_scan_ms: u32,
    /// Whether the Lovense Server API provider (the cloud route,
    /// D-1451) runs at all. Default OFF: local routes are the default
    /// and this provider is an explicit operator opt-in.
    pub server_api_enabled: bool,
    /// Password-store path of the developer token. A path, never a
    /// value; the credential itself is loaded at runtime.
    pub server_api_token_pass_entry: String,
    /// Password-store path of the paired user id.
    pub server_api_uid_pass_entry: String,
    /// The `ache.rumble/v1` event-source input. Default OFF.
    pub rumble: RumbleConfig,
    /// The `ache.game/v1` game-event input. Default OFF.
    pub game: GameConfig,
    /// The TCode multi-axis provider (KoiSync landing). Off by default.
    pub tcode: TcodeConfig,
    /// The XToys webhook provider (DESIGN §5.2). Off by default.
    pub xtoys: XtoysConfig,
    /// The generic-BLE provider: frozen `ble-device-profile/1`
    /// profiles bound to units by `[[ble.device]]` declarations.
    /// Off by default — an enrolled fleet is an explicit opt-in.
    pub ble: BleConfig,
    /// The Intiface client provider (#251 landing): a websocket
    /// client to an EXTERNAL Intiface instance. Off by default —
    /// the embedded Buttplug provider remains the default
    /// Buttplug route.
    pub intiface: IntifaceConfig,
    /// The custom-BLE `JoyAndAccelerometer` provider (#257).
    /// Off by default.
    pub joy: JoyConfig,
}

/// The `[intiface]` section, validated: the Intiface client
/// provider's posture and target. The measured contract (RECORD
/// §3/§6 of the #251 specification of record): the client
/// connects to `ws://<host>:<port>/buttplug`; the client kind is
/// `IntifaceEngine = 0` or `IntifaceCentral = 1`, naming which
/// Intiface flavour the operator runs — both are the same
/// websocket client contract. Host and port are configuration,
/// never constants; 62346 is only the default port value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IntifaceConfig {
    /// Whether the provider runs at all. Default OFF: an external
    /// Intiface is an explicit operator opt-in.
    pub enabled: bool,
    /// Which Intiface flavour the operator runs.
    pub kind: IntifaceClientKind,
    /// The Intiface instance's host (bare hostname or IPv4).
    pub host: String,
    /// The Intiface instance's websocket port, 1..=65535.
    pub port: u16,
}

impl Default for IntifaceConfig {
    fn default() -> IntifaceConfig {
        IntifaceConfig {
            enabled: false,
            kind: IntifaceClientKind::Engine,
            host: INTIFACE_HOST_DEFAULT.to_string(),
            port: INTIFACE_PORT_DEFAULT,
        }
    }
}

/// The dual Intiface client kinds, with the measured enum
/// discriminants of the specification of record:
/// `IntifaceEngine = 0`, `IntifaceCentral = 1`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IntifaceClientKind {
    Engine,
    Central,
}

impl IntifaceClientKind {
    pub fn as_str(self) -> &'static str {
        match self {
            IntifaceClientKind::Engine => "engine",
            IntifaceClientKind::Central => "central",
        }
    }

    /// The measured discriminant: Engine = 0, Central = 1.
    pub fn discriminant(self) -> u8 {
        match self {
            IntifaceClientKind::Engine => 0,
            IntifaceClientKind::Central => 1,
        }
    }

    pub fn parse(text: &str) -> Option<IntifaceClientKind> {
        match text {
            "engine" => Some(IntifaceClientKind::Engine),
            "central" => Some(IntifaceClientKind::Central),
            _ => None,
        }
    }
}

/// The `[joy]` section, validated: the custom-BLE
/// `JoyAndAccelerometer` provider's posture and contract data
/// (#257 landing, 2026-12-06). Off by default. The device name
/// and UUIDs are config data whose defaults are the measured
/// values of record (`provider_joy`); no credential can be named
/// here — this contract has none, and an unknown key (a stray
/// token above all) refuses the whole config.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JoyConfig {
    /// Whether the provider runs at all. Default OFF.
    pub enabled: bool,
    /// Advertised device name scanned for.
    pub device_name: String,
    /// GATT service UUID.
    pub service_uuid: String,
    /// Subscribe/read characteristic UUID (device->ache).
    pub notify_uuid: String,
    /// Write characteristic UUID (ache->device).
    pub write_uuid: String,
    /// MTU to request, 23..=517 (measured default 185).
    pub mtu: u16,
    /// RSSI poll interval, ms (measured default 2000).
    pub rssi_poll_ms: u32,
}

impl Default for JoyConfig {
    fn default() -> JoyConfig {
        JoyConfig {
            enabled: false,
            device_name: "JoyAndAccelerometer".to_string(),
            service_uuid: "40f2b352-5eb0-11ed-9b6a-0242ac120002".to_string(),
            notify_uuid: "40f2b6e0-5eb0-11ed-9b6a-0242ac120002".to_string(),
            write_uuid: "40f2b8f2-5eb0-11ed-9b6a-0242ac120002".to_string(),
            mtu: 185,
            rssi_poll_ms: 2000,
        }
    }
}

impl JoyConfig {
    /// The measured defaults with the provider enabled (tests and
    /// operator wiring that builds the config in code).
    pub fn default_enabled() -> JoyConfig {
        JoyConfig {
            enabled: true,
            ..JoyConfig::default()
        }
    }
}

/// The `[xtoys]` section, validated: the XToys webhook provider's
/// posture and its declared devices. The webhook cannot enumerate
/// XToys, so devices exist on this route only as declarations here,
/// confirmed live by the reference script's probe (provider_xtoys).
/// Capabilities are declared from the device's Buttplug protocol
/// definition / IoST record / manufacturer specification — the same
/// evidence classes the census used.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct XtoysConfig {
    /// Whether the provider runs at all. Default OFF: cloud routes
    /// are an explicit operator opt-in, never a default.
    pub enabled: bool,
    /// Password-store path of the webhook id. A path, never a value.
    pub webhook_id_pass_entry: String,
    /// Password-store path of the shared-webhook auth token, when
    /// the webhook is a shared one. Private webhooks need none.
    pub auth_token_pass_entry: Option<String>,
    /// The declared devices, in declaration order.
    pub devices: Vec<XtoysDeviceDecl>,
}

/// One `[[xtoys.device]]` declaration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct XtoysDeviceDecl {
    /// The slug ache and the reference script agree on; the unified
    /// id is `xtoys:<slug>`. Lowercase ASCII, digits, and `-`.
    pub slug: String,
    /// The display name the surface shows.
    pub name: String,
    /// XToys block type (e.g. `Vibrator`), when known; the script's
    /// probe answer overrides it at discovery.
    pub kind: Option<String>,
    /// Whether this device is Class E (electrical) under the
    /// taxonomy of SAFETY-ADVISORY-CLASS-E.md. A Class E device is
    /// presented with its class mark on every surface, always.
    pub class_e: bool,
    /// Whether the device's waveform is documented (the advisory's
    /// data flag). Meaningful only for Class E declarations.
    pub waveform_documented: bool,
    /// The declared capabilities, in declaration order.
    pub capabilities: Vec<XtoysCapabilityDecl>,
}

/// One `[[xtoys.device.capability]]` declaration. `feature` is a
/// unified gate feature name (mapped; `max` required, on the
/// unified scale, never above the feature's own API maximum) or a
/// provider-native name carried unmapped (`max` absent — the gate
/// refuses it by name). A capability outside the gate vocabulary —
/// an electrical modality, above all — is carried unmapped, never
/// folded into a motor modality (SAFETY-ADVISORY-CLASS-E.md).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct XtoysCapabilityDecl {
    pub feature: String,
    pub max: Option<u8>,
}

impl Default for XtoysConfig {
    fn default() -> XtoysConfig {
        XtoysConfig {
            enabled: false,
            webhook_id_pass_entry: XTOYS_WEBHOOK_ID_PASS_ENTRY_DEFAULT.to_string(),
            auth_token_pass_entry: None,
            devices: Vec::new(),
        }
    }
}

/// The `[ble]` section, validated: the generic-BLE provider's
/// posture and its device bindings. A binding names a frozen
/// profile (by profile id, resolved in `profiles_dir`), the
/// identity anchor the profile was enrolled under, and per-channel
/// ceilings. Ceilings narrow, never widen: a ceiling above the
/// profile's unified maximum refuses the whole config at provider
/// construction (provider_ble's binding resolution).
///
/// `profiles_dir` is a production addition: the reference
/// skeleton's config admitted only `enabled` + `device` because
/// its caller supplied the profiles; the production provider
/// loads them from this directory.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct BleConfig {
    /// Whether the provider runs at all. Default OFF.
    pub enabled: bool,
    /// Directory holding the frozen `ble-device-profile/1` JSON
    /// profiles. Empty means no profiles are loadable.
    pub profiles_dir: String,
    /// The declared bindings, in declaration order.
    pub devices: Vec<BleDeviceDecl>,
}

/// One `[[ble.device]]` binding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BleDeviceDecl {
    /// The frozen profile's id.
    pub profile: String,
    /// The identity anchor the profile was enrolled under; it
    /// must equal the profile's own anchor.
    pub anchor: String,
    /// Per-channel ceilings, in declaration order.
    pub channels: Vec<BleChannelDecl>,
}

/// One `[[ble.device.channel]]` ceiling. The ceiling is required:
/// a binding that does not state its ceiling for a channel does
/// not bind that channel's full range by accident.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BleChannelDecl {
    pub name: String,
    /// Unified-scale ceiling, 0..= the profile's unified maximum.
    pub ceiling: u32,
}

/// Which byte link the TCode provider opens in real mode.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TcodeLinkKind {
    Udp { host: String, port: u16 },
    Serial { path: String, baud: u32 },
}

/// The `[tcode]` section, validated. Windows and the slew bound are on
/// the 0..=100 position scale. Defaults follow KoiSync's global limits
/// (`Minimum 0.1, Maximum 0.9, MaxUnitsPerSecond 2`, Motion.cs:104):
/// a [10, 90] window and 4 units per 20 ms frame (200 %/s).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TcodeConfig {
    pub enabled: bool,
    pub device: String,
    pub link: TcodeLinkKind,
    pub axis_min: [u8; 6],
    pub axis_max: [u8; 6],
    pub max_step: u8,
}

pub const TCODE_UDP_PORT_DEFAULT: u16 = 8000;
pub const TCODE_BAUD_DEFAULT: u32 = 115_200;
pub const TCODE_MAX_STEP_DEFAULT: u8 = 4;

impl Default for TcodeConfig {
    fn default() -> TcodeConfig {
        TcodeConfig {
            enabled: false,
            device: "SR6".to_string(),
            link: TcodeLinkKind::Udp {
                host: "127.0.0.1".to_string(),
                port: TCODE_UDP_PORT_DEFAULT,
            },
            axis_min: [10; 6],
            axis_max: [90; 6],
            max_step: TCODE_MAX_STEP_DEFAULT,
        }
    }
}

impl Default for Config {
    fn default() -> Config {
        Config {
            transport: TransportKind::Mock,
            host: String::new(),
            port: PORT_DEFAULT,
            use_https: false,
            intensity_ceiling: INTENSITY_CEILING_MAX,
            watchdog_secs: WATCHDOG_SECS_DEFAULT,
            buttplug_enabled: true,
            buttplug_scan_ms: BUTTPLUG_SCAN_MS_DEFAULT,
            server_api_enabled: false,
            server_api_token_pass_entry: SERVER_API_TOKEN_PASS_ENTRY_DEFAULT.to_string(),
            server_api_uid_pass_entry: SERVER_API_UID_PASS_ENTRY_DEFAULT.to_string(),
            rumble: RumbleConfig::default(),
            game: GameConfig::default(),
            tcode: TcodeConfig::default(),
            xtoys: XtoysConfig::default(),
            ble: BleConfig::default(),
            intiface: IntifaceConfig::default(),
            joy: JoyConfig::default(),
        }
    }
}

// Integers are read as i64 so out-of-range values reach our validation
// (and its error message) instead of a generic deserializer overflow.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawConfig {
    transport: Option<String>,
    host: Option<String>,
    port: Option<i64>,
    use_https: Option<bool>,
    intensity_ceiling: Option<i64>,
    watchdog_secs: Option<i64>,
    buttplug: Option<RawButtplug>,
    server_api: Option<RawServerApi>,
    rumble: Option<RawRumble>,
    game: Option<RawGame>,
    tcode: Option<RawTcode>,
    xtoys: Option<RawXtoys>,
    ble: Option<RawBle>,
    intiface: Option<RawIntiface>,
    joy: Option<RawJoy>,
}

/// The `[rumble]` section: the `ache.rumble/v1` input. Sources and
/// mappings are declared here and nowhere else; unknown keys refuse.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRumble {
    enabled: Option<bool>,
    tick_ms: Option<i64>,
    socket: Option<String>,
    #[serde(default)]
    source: Vec<RawRumbleSource>,
    #[serde(default)]
    map: Vec<RawRumbleMap>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRumbleSource {
    id: String,
    gain_percent: Option<i64>,
    ceiling_percent: Option<i64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRumbleMap {
    source: String,
    motor: String,
    device: String,
    function: String,
    max_strength: Option<i64>,
}

/// The `[game]` section: the `ache.game/v1` input. Sources and
/// mappings are declared here and nowhere else; unknown keys refuse.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawGame {
    enabled: Option<bool>,
    tick_ms: Option<i64>,
    socket: Option<String>,
    #[serde(default)]
    source: Vec<RawGameSource>,
    #[serde(default)]
    map: Vec<RawGameMap>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawGameSource {
    id: String,
    gain_percent: Option<i64>,
    ceiling_percent: Option<i64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawGameMap {
    source: String,
    event: String,
    kind: String,
    device: String,
    function: String,
    max_strength: Option<i64>,
    threshold_percent: Option<i64>,
}

/// The `[tcode]` section. Same fail-closed discipline.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawTcode {
    enabled: Option<bool>,
    device: Option<String>,
    link: Option<String>,
    host: Option<String>,
    port: Option<i64>,
    serial: Option<String>,
    baud: Option<i64>,
    axis_min: Option<Vec<i64>>,
    axis_max: Option<Vec<i64>>,
    max_step: Option<i64>,
}

fn axis_array(field: &str, values: Option<Vec<i64>>, default: [u8; 6]) -> Result<[u8; 6]> {
    let Some(values) = values else {
        return Ok(default);
    };
    if values.len() != 6 {
        return invalid(field, "must list exactly six axes (L0 L1 L2 R0 R1 R2)");
    }
    let mut out = [0u8; 6];
    for (slot, value) in out.iter_mut().zip(values) {
        *slot = match u8::try_from(value) {
            Ok(v) if v <= 100 => v,
            _ => return invalid(field, format!("{value} is outside 0..=100")),
        };
    }
    Ok(out)
}

fn validate_tcode(raw: RawTcode) -> Result<TcodeConfig> {
    let defaults = TcodeConfig::default();
    let device = raw.device.unwrap_or(defaults.device);
    if !matches!(device.as_str(), "SR6" | "OSR2" | "SSR1") {
        return invalid(
            "tcode.device",
            format!("`{device}` is not SR6, OSR2, or SSR1"),
        );
    }
    let link = match raw.link.as_deref() {
        None | Some("udp") => {
            if raw.serial.is_some() || raw.baud.is_some() {
                return invalid("tcode", "serial/baud apply to link = \"serial\" only");
            }
            let host = match raw.host {
                None => "127.0.0.1".to_string(),
                Some(host) if !host.is_empty() => validate_host(host)?,
                Some(_) => return invalid("tcode.host", "must not be empty"),
            };
            let port = match raw.port {
                None => TCODE_UDP_PORT_DEFAULT,
                Some(port) => match u16::try_from(port) {
                    Ok(port) if port >= 1 => port,
                    _ => return invalid("tcode.port", format!("{port} is outside 1..=65535")),
                },
            };
            TcodeLinkKind::Udp { host, port }
        }
        Some("serial") => {
            if raw.host.is_some() || raw.port.is_some() {
                return invalid("tcode", "host/port apply to link = \"udp\" only");
            }
            let Some(path) = raw.serial else {
                return invalid("tcode.serial", "link = \"serial\" needs a device path");
            };
            let ok = path.starts_with("/dev/")
                && path.len() <= PASS_ENTRY_BYTES_MAX
                && path
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.'))
                && !path.split('/').any(|part| part == "..");
            if !ok {
                return invalid("tcode.serial", format!("`{path}` must be a /dev/ path"));
            }
            let baud = match raw.baud {
                None => TCODE_BAUD_DEFAULT,
                Some(baud) => match u32::try_from(baud) {
                    Ok(baud) if (1200..=2_000_000).contains(&baud) => baud,
                    _ => return invalid("tcode.baud", format!("{baud} is outside 1200..=2000000")),
                },
            };
            TcodeLinkKind::Serial { path, baud }
        }
        Some(other) => return invalid("tcode.link", format!("`{other}` is not udp or serial")),
    };
    let axis_min = axis_array("tcode.axis_min", raw.axis_min, defaults.axis_min)?;
    let axis_max = axis_array("tcode.axis_max", raw.axis_max, defaults.axis_max)?;
    if axis_min.iter().zip(axis_max.iter()).any(|(lo, hi)| lo > hi) {
        return invalid("tcode.axis_min", "every axis_min must be <= its axis_max");
    }
    let max_step = match raw.max_step {
        None => defaults.max_step,
        Some(step) => match u8::try_from(step) {
            Ok(step) if (1..=100).contains(&step) => step,
            _ => return invalid("tcode.max_step", format!("{step} is outside 1..=100")),
        },
    };
    Ok(TcodeConfig {
        enabled: raw.enabled.unwrap_or(defaults.enabled),
        device,
        link,
        axis_min,
        axis_max,
        max_step,
    })
}

/// Validate the `[xtoys]` section. A declaration is data the gate
/// will trust, so it is held to the gate's own standards: a mapped
/// capability's max must sit on the unified scale under the
/// feature's API maximum (a declaration may narrow a device, never
/// widen it past the API), and an unmapped capability may not claim
/// a max at all.
fn validate_xtoys(raw: RawXtoys) -> Result<XtoysConfig> {
    let defaults = XtoysConfig::default();
    let webhook_id_pass_entry = match raw.webhook_id_pass_entry {
        None => defaults.webhook_id_pass_entry,
        Some(entry) => validate_pass_entry("xtoys.webhook_id_pass_entry", entry)?,
    };
    let auth_token_pass_entry = match raw.auth_token_pass_entry {
        None => None,
        Some(entry) => Some(validate_pass_entry("xtoys.auth_token_pass_entry", entry)?),
    };
    if raw.device.len() > XTOYS_DEVICES_MAX {
        return invalid(
            "xtoys.device",
            format!("at most {XTOYS_DEVICES_MAX} devices may be declared"),
        );
    }
    let mut slugs: Vec<String> = Vec::new();
    let mut devices = Vec::new();
    for raw_device in raw.device {
        let slug = raw_device.slug;
        let slug_ok = !slug.is_empty()
            && slug.len() <= XTOYS_SLUG_BYTES_MAX
            && slug
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            && !slug.starts_with('-')
            && !slug.ends_with('-');
        if !slug_ok {
            return invalid(
                "xtoys.device.slug",
                format!(
                    "`{slug}` must be 1..={XTOYS_SLUG_BYTES_MAX} bytes of lowercase \
                     ASCII, digits, and `-`, not starting or ending with `-`"
                ),
            );
        }
        if slugs.contains(&slug) {
            return invalid(
                "xtoys.device.slug",
                format!("`{slug}` is declared twice; slugs are device identities"),
            );
        }
        slugs.push(slug.clone());
        validate_ident("xtoys.device.name", &raw_device.name, HOST_BYTES_MAX)?;
        if raw_device.capability.len() > XTOYS_CAPABILITIES_MAX {
            return invalid(
                "xtoys.device.capability",
                format!("at most {XTOYS_CAPABILITIES_MAX} capabilities per device"),
            );
        }
        let mut features: Vec<String> = Vec::new();
        let mut capabilities = Vec::new();
        for raw_cap in raw_device.capability {
            validate_ident("xtoys.device.capability.feature", &raw_cap.feature, 64)?;
            if features.contains(&raw_cap.feature) {
                return invalid(
                    "xtoys.device.capability.feature",
                    format!("`{}` is declared twice for one device", raw_cap.feature),
                );
            }
            features.push(raw_cap.feature.clone());
            let max = match (Feature::from_action(&raw_cap.feature), raw_cap.max) {
                (Some(feature), Some(max)) => match u8::try_from(max) {
                    Ok(max) if (1..=feature.api_max).contains(&max) => Some(max),
                    _ => {
                        return invalid(
                            "xtoys.device.capability.max",
                            format!(
                                "{max} is outside 1..={} for {}",
                                feature.api_max, feature.action
                            ),
                        );
                    }
                },
                (Some(feature), None) => {
                    return invalid(
                        "xtoys.device.capability.max",
                        format!(
                            "{} is a gate feature; its declaration must state a max \
                             in 1..={}",
                            feature.action, feature.api_max
                        ),
                    );
                }
                (None, Some(_)) => {
                    return invalid(
                        "xtoys.device.capability.max",
                        format!(
                            "`{}` is not a gate feature; an unmapped capability \
                             carries no max (the gate refuses it by name)",
                            raw_cap.feature
                        ),
                    );
                }
                (None, None) => None,
            };
            capabilities.push(XtoysCapabilityDecl {
                feature: raw_cap.feature,
                max,
            });
        }
        devices.push(XtoysDeviceDecl {
            slug,
            name: raw_device.name,
            kind: raw_device.kind,
            class_e: raw_device.class_e.unwrap_or(false),
            waveform_documented: raw_device.waveform_documented.unwrap_or(false),
            capabilities,
        });
    }
    Ok(XtoysConfig {
        enabled: raw.enabled.unwrap_or(defaults.enabled),
        webhook_id_pass_entry,
        auth_token_pass_entry,
        devices,
    })
}

/// The `[ble]` section. Same fail-closed discipline as the top
/// level — unknown keys refuse at every level.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawBle {
    enabled: Option<bool>,
    profiles_dir: Option<String>,
    #[serde(default)]
    device: Vec<RawBleDevice>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawBleDevice {
    profile: String,
    anchor: String,
    #[serde(default)]
    channel: Vec<RawBleChannel>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawBleChannel {
    name: String,
    ceiling: Option<i64>,
}

/// The `[joy]` section. Same fail-closed discipline.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawJoy {
    enabled: Option<bool>,
    device_name: Option<String>,
    service_uuid: Option<String>,
    notify_uuid: Option<String>,
    write_uuid: Option<String>,
    mtu: Option<i64>,
    rssi_poll_ms: Option<i64>,
}

fn validate_uuid(field: &str, value: String) -> Result<String> {
    let ok = value.len() == 36
        && value.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_hexdigit(),
        });
    if !ok {
        return invalid(field, format!("`{value}` is not a canonical UUID"));
    }
    Ok(value.to_ascii_lowercase())
}

fn validate_joy(raw: RawJoy) -> Result<JoyConfig> {
    let defaults = JoyConfig::default();
    let device_name = match raw.device_name {
        None => defaults.device_name,
        Some(name) => {
            validate_ident("joy.device_name", &name, 64)?;
            name
        }
    };
    let mtu = match raw.mtu {
        None => defaults.mtu,
        Some(mtu) => match u16::try_from(mtu) {
            Ok(mtu) if (23..=517).contains(&mtu) => mtu,
            _ => return invalid("joy.mtu", format!("{mtu} is outside 23..=517")),
        },
    };
    let rssi_poll_ms = match raw.rssi_poll_ms {
        None => defaults.rssi_poll_ms,
        Some(ms) => match u32::try_from(ms) {
            Ok(ms) if (100..=60_000).contains(&ms) => ms,
            _ => return invalid("joy.rssi_poll_ms", format!("{ms} is outside 100..=60000")),
        },
    };
    Ok(JoyConfig {
        enabled: raw.enabled.unwrap_or(defaults.enabled),
        device_name,
        service_uuid: match raw.service_uuid {
            None => defaults.service_uuid,
            Some(v) => validate_uuid("joy.service_uuid", v)?,
        },
        notify_uuid: match raw.notify_uuid {
            None => defaults.notify_uuid,
            Some(v) => validate_uuid("joy.notify_uuid", v)?,
        },
        write_uuid: match raw.write_uuid {
            None => defaults.write_uuid,
            Some(v) => validate_uuid("joy.write_uuid", v)?,
        },
        mtu,
        rssi_poll_ms,
    })
}

/// Validate the `[ble]` section. Structural law only — the
/// binding-versus-profile law (anchor equality, unknown channels,
/// widening ceilings) is provider_ble's binding resolution, which
/// refuses at provider construction with the same codes.
fn validate_ble(raw: RawBle) -> Result<BleConfig> {
    let defaults = BleConfig::default();
    let mut anchors: Vec<String> = Vec::new();
    let mut devices = Vec::new();
    for raw_device in raw.device {
        if raw_device.profile.is_empty() {
            return invalid(
                "ble.device.profile",
                "a binding must name a frozen profile id",
            );
        }
        if raw_device.anchor.is_empty() {
            return invalid(
                "ble.device.anchor",
                "a binding must name the profile's identity anchor",
            );
        }
        if anchors.contains(&raw_device.anchor) {
            return invalid(
                "ble.device.anchor",
                format!(
                    "duplicate device anchor '{}' in [ble] config",
                    raw_device.anchor
                ),
            );
        }
        anchors.push(raw_device.anchor.clone());
        let mut channels = Vec::new();
        for raw_channel in raw_device.channel {
            if raw_channel.name.is_empty() {
                return invalid(
                    "ble.device.channel.name",
                    "a channel ceiling must name its channel",
                );
            }
            let ceiling = match raw_channel.ceiling {
                Some(value) if (0..=i64::from(u32::MAX)).contains(&value) => value as u32,
                _ => {
                    return invalid(
                        "ble.device.channel.ceiling",
                        format!(
                            "ceiling for channel '{}' must be a non-negative integer",
                            raw_channel.name
                        ),
                    );
                }
            };
            channels.push(BleChannelDecl {
                name: raw_channel.name,
                ceiling,
            });
        }
        devices.push(BleDeviceDecl {
            profile: raw_device.profile,
            anchor: raw_device.anchor,
            channels,
        });
    }
    Ok(BleConfig {
        enabled: raw.enabled.unwrap_or(defaults.enabled),
        profiles_dir: raw.profiles_dir.unwrap_or(defaults.profiles_dir),
        devices,
    })
}

/// The `[buttplug]` section: the embedded Buttplug provider's knobs.
/// Same fail-closed discipline as the top level — unknown keys refuse.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawButtplug {
    enabled: Option<bool>,
    scan_ms: Option<i64>,
}

/// The `[intiface]` section: the Intiface client provider's
/// knobs (#251 landing). Same fail-closed discipline — unknown
/// keys refuse; there is no credential field at all (the route
/// is a local websocket to the operator's own Intiface).
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawIntiface {
    enabled: Option<bool>,
    kind: Option<String>,
    host: Option<String>,
    port: Option<i64>,
}

/// Validate the `[intiface]` section.
fn validate_intiface(raw: RawIntiface) -> Result<IntifaceConfig> {
    let defaults = IntifaceConfig::default();
    let kind = match raw.kind.as_deref() {
        None => defaults.kind,
        Some(text) => match IntifaceClientKind::parse(text) {
            Some(kind) => kind,
            None => {
                return invalid(
                    "intiface.kind",
                    format!("`{text}` is not engine or central"),
                );
            }
        },
    };
    let host = match raw.host {
        None => defaults.host,
        Some(host) if !host.is_empty() => validate_host(host)?,
        Some(_) => return invalid("intiface.host", "must not be empty"),
    };
    let port = match raw.port {
        None => defaults.port,
        Some(port) => match u16::try_from(port) {
            Ok(port) if port >= 1 => port,
            _ => return invalid("intiface.port", format!("{port} is outside 1..=65535")),
        },
    };
    Ok(IntifaceConfig {
        enabled: raw.enabled.unwrap_or(defaults.enabled),
        kind,
        host,
        port,
    })
}

/// The `[server_api]` section: the Server API provider's knobs
/// (D-1451). It can name password-store paths only — a credential
/// value has no field to land in, and an unknown key (a stray
/// `token = "..."` above all) refuses the whole config.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawServerApi {
    enabled: Option<bool>,
    token_pass_entry: Option<String>,
    uid_pass_entry: Option<String>,
}

/// The `[xtoys]` section (DESIGN §5.2). Same fail-closed discipline:
/// it can name password-store paths only — a webhook id value has
/// no field to land in, and an unknown key refuses the whole config.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawXtoys {
    enabled: Option<bool>,
    webhook_id_pass_entry: Option<String>,
    auth_token_pass_entry: Option<String>,
    #[serde(default)]
    device: Vec<RawXtoysDevice>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawXtoysDevice {
    slug: String,
    name: String,
    kind: Option<String>,
    class_e: Option<bool>,
    waveform_documented: Option<bool>,
    #[serde(default)]
    capability: Vec<RawXtoysCapability>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawXtoysCapability {
    feature: String,
    max: Option<i64>,
}

impl Config {
    pub fn from_toml_str(text: &str) -> Result<Config> {
        let raw: RawConfig = toml::from_str(text).map_err(|cause| {
            crate::error::AcheError::new(ErrorCode::ConfigInvalid, cause.to_string())
        })?;
        let defaults = Config::default();
        let transport = match raw.transport.as_deref() {
            None | Some("mock") => TransportKind::Mock,
            Some("real") => TransportKind::Real,
            Some(other) => return invalid("transport", format!("`{other}` is not mock or real")),
        };
        let host = match raw.host {
            None => defaults.host,
            Some(host) => validate_host(host)?,
        };
        let port = match raw.port {
            None => defaults.port,
            Some(port) => match u16::try_from(port) {
                Ok(port) if port >= 1 => port,
                _ => return invalid("port", format!("{port} is outside 1..=65535")),
            },
        };
        let intensity_ceiling = match raw.intensity_ceiling {
            None => defaults.intensity_ceiling,
            Some(ceiling) => match u8::try_from(ceiling) {
                Ok(ceiling) if ceiling <= INTENSITY_CEILING_MAX => ceiling,
                _ => return invalid("intensity_ceiling", format!("{ceiling} is outside 0..=20")),
            },
        };
        let watchdog_secs = match raw.watchdog_secs {
            None => defaults.watchdog_secs,
            Some(secs) => match u8::try_from(secs) {
                Ok(secs) if (WATCHDOG_SECS_MIN..=WATCHDOG_SECS_MAX).contains(&secs) => secs,
                _ => return invalid("watchdog_secs", format!("{secs} is outside 1..=60")),
            },
        };
        let (buttplug_enabled, buttplug_scan_ms) = match raw.buttplug {
            None => (defaults.buttplug_enabled, defaults.buttplug_scan_ms),
            Some(section) => {
                let scan_ms = match section.scan_ms {
                    None => defaults.buttplug_scan_ms,
                    Some(ms) => match u32::try_from(ms) {
                        Ok(ms) if (BUTTPLUG_SCAN_MS_MIN..=BUTTPLUG_SCAN_MS_MAX).contains(&ms) => ms,
                        _ => {
                            return invalid(
                                "buttplug.scan_ms",
                                format!(
                                    "{ms} is outside {BUTTPLUG_SCAN_MS_MIN}..={BUTTPLUG_SCAN_MS_MAX}"
                                ),
                            );
                        }
                    },
                };
                (
                    section.enabled.unwrap_or(defaults.buttplug_enabled),
                    scan_ms,
                )
            }
        };
        let (server_api_enabled, server_api_token_pass_entry, server_api_uid_pass_entry) =
            match raw.server_api {
                None => (
                    defaults.server_api_enabled,
                    defaults.server_api_token_pass_entry.clone(),
                    defaults.server_api_uid_pass_entry.clone(),
                ),
                Some(section) => {
                    let token_entry = match section.token_pass_entry {
                        None => defaults.server_api_token_pass_entry.clone(),
                        Some(entry) => validate_pass_entry("server_api.token_pass_entry", entry)?,
                    };
                    let uid_entry = match section.uid_pass_entry {
                        None => defaults.server_api_uid_pass_entry.clone(),
                        Some(entry) => validate_pass_entry("server_api.uid_pass_entry", entry)?,
                    };
                    (
                        section.enabled.unwrap_or(defaults.server_api_enabled),
                        token_entry,
                        uid_entry,
                    )
                }
            };
        let rumble = match raw.rumble {
            None => RumbleConfig::default(),
            Some(section) => validate_rumble(section)?,
        };
        let game = match raw.game {
            None => GameConfig::default(),
            Some(section) => validate_game(section)?,
        };
        Ok(Config {
            transport,
            host,
            port,
            use_https: raw.use_https.unwrap_or(defaults.use_https),
            intensity_ceiling,
            watchdog_secs,
            buttplug_enabled,
            buttplug_scan_ms,
            server_api_enabled,
            server_api_token_pass_entry,
            server_api_uid_pass_entry,
            rumble,
            game,
            tcode: match raw.tcode {
                None => TcodeConfig::default(),
                Some(section) => validate_tcode(section)?,
            },
            xtoys: match raw.xtoys {
                None => XtoysConfig::default(),
                Some(section) => validate_xtoys(section)?,
            },
            ble: match raw.ble {
                None => BleConfig::default(),
                Some(section) => validate_ble(section)?,
            },
            intiface: match raw.intiface {
                None => IntifaceConfig::default(),
                Some(section) => validate_intiface(section)?,
            },
            joy: match raw.joy {
                None => JoyConfig::default(),
                Some(section) => validate_joy(section)?,
            },
        })
    }

    pub fn load(path: &Path) -> Result<Config> {
        let metadata = match std::fs::metadata(path) {
            Ok(metadata) => metadata,
            Err(cause) if cause.kind() == std::io::ErrorKind::NotFound => {
                return err(
                    ErrorCode::ConfigMissing,
                    format!("config {} does not exist", path.display()),
                );
            }
            Err(cause) => {
                return err(
                    ErrorCode::ConfigUnreadable,
                    format!("config {}: {cause}", path.display()),
                );
            }
        };
        if !metadata.is_file() {
            return err(
                ErrorCode::ConfigUnreadable,
                format!("config {} is not a file", path.display()),
            );
        }
        if metadata.len() > CONFIG_BYTES_MAX {
            return err(
                ErrorCode::ConfigInvalid,
                format!("config {} exceeds {CONFIG_BYTES_MAX} bytes", path.display()),
            );
        }
        let text = std::fs::read_to_string(path).map_err(|cause| {
            crate::error::AcheError::new(
                ErrorCode::ConfigUnreadable,
                format!("config {}: {cause}", path.display()),
            )
        })?;
        Config::from_toml_str(&text)
    }
}

/// A host is a bare DNS name or IPv4 address: ASCII letters, digits, `.`
/// and `-` only. That excludes schemes, paths, userinfo, ports, and
/// whitespace, so a host value can never rewrite the request URL.
fn validate_host(host: String) -> Result<String> {
    if host.is_empty() {
        return Ok(host);
    }
    if host.len() > HOST_BYTES_MAX {
        return invalid("host", format!("longer than {HOST_BYTES_MAX} bytes"));
    }
    let allowed = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'.' || byte == b'-';
    if !host.bytes().all(allowed) || host.starts_with(['.', '-']) {
        return invalid(
            "host",
            format!("`{host}` must be a bare hostname or IPv4 address"),
        );
    }
    Ok(host)
}

/// A password-store path is a relative entry name: ASCII letters,
/// digits, `/`, `-`, `_`, and `.` only, never absolute, never with a
/// `..` component, never empty. That excludes traversal out of the
/// store and anything that could be mistaken for a credential value
/// with whitespace or punctuation in it.
fn validate_pass_entry(field: &str, entry: String) -> Result<String> {
    if entry.is_empty() || entry.len() > PASS_ENTRY_BYTES_MAX {
        return invalid(field, format!("must be 1..={PASS_ENTRY_BYTES_MAX} bytes"));
    }
    let allowed =
        |byte: u8| byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'-' | b'_' | b'.');
    if !entry.bytes().all(allowed)
        || entry.starts_with('/')
        || entry.split('/').any(|part| part.is_empty() || part == "..")
    {
        return invalid(
            field,
            format!("`{entry}` must be a relative password-store path"),
        );
    }
    Ok(entry)
}

/// A config identifier (source id, device id): printable, bounded.
fn validate_ident(field: &str, value: &str, max: usize) -> Result<()> {
    if value.is_empty() || value.len() > max || value.chars().any(char::is_control) {
        return invalid(
            field,
            format!("must be 1..={max} bytes with no control characters"),
        );
    }
    Ok(())
}

fn validate_rumble(section: RawRumble) -> Result<RumbleConfig> {
    let tick_ms = match section.tick_ms {
        None => rumble::TICK_MS_DEFAULT,
        Some(ms) => match u64::try_from(ms) {
            Ok(ms) if (rumble::TICK_MS_MIN..=rumble::TICK_MS_MAX).contains(&ms) => ms,
            _ => {
                return invalid(
                    "rumble.tick_ms",
                    format!(
                        "{ms} is outside {}..={}",
                        rumble::TICK_MS_MIN,
                        rumble::TICK_MS_MAX
                    ),
                );
            }
        },
    };
    let socket = match section.socket {
        None => None,
        Some(path) => {
            if !path.starts_with('/')
                || path.len() > rumble::SOCKET_PATH_BYTES_MAX
                || path.chars().any(char::is_control)
                || path.split('/').any(|part| part == "..")
            {
                return invalid(
                    "rumble.socket",
                    format!(
                        "must be an absolute path of at most {} bytes with no `..`",
                        rumble::SOCKET_PATH_BYTES_MAX
                    ),
                );
            }
            Some(path)
        }
    };
    if section.source.len() > rumble::SOURCES_MAX {
        return invalid(
            "rumble.source",
            format!("at most {} sources", rumble::SOURCES_MAX),
        );
    }
    if section.map.len() > rumble::MAPPINGS_MAX {
        return invalid(
            "rumble.map",
            format!("at most {} mappings", rumble::MAPPINGS_MAX),
        );
    }
    let mut sources: Vec<SourceRegistration> = Vec::new();
    for raw in section.source {
        validate_ident("rumble.source.id", &raw.id, rumble::SOURCE_ID_BYTES_MAX)?;
        if sources.iter().any(|source| source.id == raw.id) {
            return invalid(
                "rumble.source.id",
                format!("`{}` is registered twice", raw.id),
            );
        }
        let gain_percent = match raw.gain_percent {
            None => 100,
            Some(gain) => match u16::try_from(gain) {
                Ok(gain)
                    if (rumble::GAIN_PERCENT_MIN..=rumble::GAIN_PERCENT_MAX).contains(&gain) =>
                {
                    gain
                }
                _ => {
                    return invalid(
                        "rumble.source.gain_percent",
                        format!(
                            "{gain} is outside {}..={}",
                            rumble::GAIN_PERCENT_MIN,
                            rumble::GAIN_PERCENT_MAX
                        ),
                    );
                }
            },
        };
        let ceiling_percent = match raw.ceiling_percent {
            None => rumble::CEILING_PERCENT_MAX,
            Some(ceiling) => match u8::try_from(ceiling) {
                Ok(ceiling) if ceiling <= rumble::CEILING_PERCENT_MAX => ceiling,
                _ => {
                    return invalid(
                        "rumble.source.ceiling_percent",
                        format!("{ceiling} is outside 0..={}", rumble::CEILING_PERCENT_MAX),
                    );
                }
            },
        };
        sources.push(SourceRegistration {
            id: raw.id,
            gain_percent,
            ceiling_percent,
        });
    }
    let mut mappings: Vec<Mapping> = Vec::new();
    for raw in section.map {
        if !sources.iter().any(|source| source.id == raw.source) {
            return invalid(
                "rumble.map.source",
                format!("`{}` is not a registered source", raw.source),
            );
        }
        let Some(motor) = Motor::parse(&raw.motor) else {
            return invalid(
                "rumble.map.motor",
                format!("`{}` is not heavy or light", raw.motor),
            );
        };
        validate_ident(
            "rumble.map.device",
            &raw.device,
            rumble::DEVICE_ID_BYTES_MAX,
        )?;
        if !rumble::FUNCTIONS.contains(&raw.function.as_str()) {
            return invalid(
                "rumble.map.function",
                format!(
                    "`{}` is not one of {}",
                    raw.function,
                    rumble::FUNCTIONS.join(", ")
                ),
            );
        }
        let max_strength = match raw.max_strength {
            None => rumble::MAX_STRENGTH_MAX,
            Some(max) => match u8::try_from(max) {
                Ok(max) if max <= rumble::MAX_STRENGTH_MAX => max,
                _ => {
                    return invalid(
                        "rumble.map.max_strength",
                        format!("{max} is outside 0..={}", rumble::MAX_STRENGTH_MAX),
                    );
                }
            },
        };
        let mapping = Mapping {
            source: raw.source,
            motor,
            device: raw.device,
            function: raw.function,
            max_strength,
        };
        if mappings.iter().any(|m| {
            (&m.source, m.motor, &m.device, &m.function)
                == (
                    &mapping.source,
                    mapping.motor,
                    &mapping.device,
                    &mapping.function,
                )
        }) {
            return invalid("rumble.map", "the same mapping is declared twice");
        }
        mappings.push(mapping);
    }
    let enabled = section.enabled.unwrap_or(false);
    if enabled && mappings.is_empty() {
        return invalid("rumble.enabled", "enabled with no [[rumble.map]] entries");
    }
    Ok(RumbleConfig {
        enabled,
        tick_ms,
        socket,
        sources,
        mappings,
    })
}

fn validate_game(section: RawGame) -> Result<GameConfig> {
    let tick_ms = match section.tick_ms {
        None => game::TICK_MS_DEFAULT,
        Some(ms) => match u64::try_from(ms) {
            Ok(ms) if (game::TICK_MS_MIN..=game::TICK_MS_MAX).contains(&ms) => ms,
            _ => {
                return invalid(
                    "game.tick_ms",
                    format!(
                        "{ms} is outside {}..={}",
                        game::TICK_MS_MIN,
                        game::TICK_MS_MAX
                    ),
                );
            }
        },
    };
    let socket = match section.socket {
        None => None,
        Some(path) => {
            if !path.starts_with('/')
                || path.len() > game::SOCKET_PATH_BYTES_MAX
                || path.chars().any(char::is_control)
                || path.split('/').any(|part| part == "..")
            {
                return invalid(
                    "game.socket",
                    format!(
                        "must be an absolute path of at most {} bytes with no `..`",
                        game::SOCKET_PATH_BYTES_MAX
                    ),
                );
            }
            Some(path)
        }
    };
    if section.source.len() > game::SOURCES_MAX {
        return invalid(
            "game.source",
            format!("at most {} sources", game::SOURCES_MAX),
        );
    }
    if section.map.len() > game::MAPPINGS_MAX {
        return invalid(
            "game.map",
            format!("at most {} mappings", game::MAPPINGS_MAX),
        );
    }
    let mut sources: Vec<game::SourceRegistration> = Vec::new();
    for raw in section.source {
        validate_ident("game.source.id", &raw.id, game::SOURCE_ID_BYTES_MAX)?;
        if sources.iter().any(|source| source.id == raw.id) {
            return invalid(
                "game.source.id",
                format!("`{}` is registered twice", raw.id),
            );
        }
        let gain_percent = match raw.gain_percent {
            None => 100,
            Some(gain) => match u16::try_from(gain) {
                Ok(gain) if (game::GAIN_PERCENT_MIN..=game::GAIN_PERCENT_MAX).contains(&gain) => {
                    gain
                }
                _ => {
                    return invalid(
                        "game.source.gain_percent",
                        format!(
                            "{gain} is outside {}..={}",
                            game::GAIN_PERCENT_MIN,
                            game::GAIN_PERCENT_MAX
                        ),
                    );
                }
            },
        };
        let ceiling_percent = match raw.ceiling_percent {
            None => game::CEILING_PERCENT_MAX,
            Some(ceiling) => match u8::try_from(ceiling) {
                Ok(ceiling) if ceiling <= game::CEILING_PERCENT_MAX => ceiling,
                _ => {
                    return invalid(
                        "game.source.ceiling_percent",
                        format!("{ceiling} is outside 0..={}", game::CEILING_PERCENT_MAX),
                    );
                }
            },
        };
        sources.push(game::SourceRegistration {
            id: raw.id,
            gain_percent,
            ceiling_percent,
        });
    }
    let mut mappings: Vec<game::Mapping> = Vec::new();
    for raw in section.map {
        if !sources.iter().any(|source| source.id == raw.source) {
            return invalid(
                "game.map.source",
                format!("`{}` is not a registered source", raw.source),
            );
        }
        validate_ident("game.map.event", &raw.event, game::EVENT_NAME_BYTES_MAX)?;
        let Some(kind) = game::Kind::parse(&raw.kind) else {
            return invalid(
                "game.map.kind",
                format!("`{}` is not one of {}", raw.kind, game::KINDS.join(", ")),
            );
        };
        validate_ident("game.map.device", &raw.device, game::DEVICE_ID_BYTES_MAX)?;
        if !game::FUNCTIONS.contains(&raw.function.as_str()) {
            return invalid(
                "game.map.function",
                format!(
                    "`{}` is not one of {}",
                    raw.function,
                    game::FUNCTIONS.join(", ")
                ),
            );
        }
        let max_strength = match raw.max_strength {
            None => game::MAX_STRENGTH_MAX,
            Some(max) => match u8::try_from(max) {
                Ok(max) if max <= game::MAX_STRENGTH_MAX => max,
                _ => {
                    return invalid(
                        "game.map.max_strength",
                        format!("{max} is outside 0..={}", game::MAX_STRENGTH_MAX),
                    );
                }
            },
        };
        let threshold_percent = match raw.threshold_percent {
            None => game::CEILING_PERCENT_MAX,
            Some(threshold) => match u8::try_from(threshold) {
                Ok(threshold) if threshold <= game::CEILING_PERCENT_MAX => threshold,
                _ => {
                    return invalid(
                        "game.map.threshold_percent",
                        format!("{threshold} is outside 0..={}", game::CEILING_PERCENT_MAX),
                    );
                }
            },
        };
        if kind == game::Kind::ThresholdStop {
            let ceiling = sources
                .iter()
                .find(|source| source.id == raw.source)
                .map_or(game::CEILING_PERCENT_MAX, |source| source.ceiling_percent);
            if threshold_percent > ceiling {
                return invalid(
                    "game.map.threshold_percent",
                    format!(
                        "threshold {threshold_percent} can never be reached: source `{}` is capped at {ceiling}% and its readings are refused above the cap",
                        raw.source
                    ),
                );
            }
        }
        let mapping = game::Mapping {
            source: raw.source,
            event: raw.event,
            kind,
            device: raw.device,
            function: raw.function,
            max_strength,
            threshold_percent,
        };
        if mappings.iter().any(|m| {
            (&m.source, &m.event, m.kind, &m.device, &m.function)
                == (
                    &mapping.source,
                    &mapping.event,
                    mapping.kind,
                    &mapping.device,
                    &mapping.function,
                )
        }) {
            return invalid("game.map", "the same mapping is declared twice");
        }
        mappings.push(mapping);
    }
    let enabled = section.enabled.unwrap_or(false);
    if enabled && mappings.is_empty() {
        return invalid("game.enabled", "enabled with no [[game.map]] entries");
    }
    Ok(GameConfig {
        enabled,
        tick_ms,
        socket,
        sources,
        mappings,
    })
}

fn invalid<T>(field: &str, reason: impl AsRef<str>) -> Result<T> {
    err(
        ErrorCode::ConfigInvalid,
        format!("config field `{field}`: {}", reason.as_ref()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refused(text: &str) -> crate::error::AcheError {
        match Config::from_toml_str(text) {
            Ok(config) => panic!("config was accepted: {config:?}"),
            Err(error) => error,
        }
    }

    // --- validation ---

    #[test]
    fn empty_file_yields_documented_defaults() {
        let config = Config::from_toml_str("").unwrap();
        assert_eq!(config, Config::default());
        assert_eq!(config.transport, TransportKind::Mock);
        assert_eq!(config.host, "");
        assert_eq!(config.port, 20010);
        assert!(!config.use_https);
        assert_eq!(config.intensity_ceiling, 20);
        assert_eq!(config.watchdog_secs, 5);
    }

    #[test]
    fn full_real_config_is_accepted() {
        let text = "transport = \"real\"\nhost = \"192.168.1.5\"\nport = 30010\n\
                    use_https = true\nintensity_ceiling = 0\nwatchdog_secs = 60\n";
        let config = Config::from_toml_str(text).unwrap();
        assert_eq!(config.transport, TransportKind::Real);
        assert_eq!(config.host, "192.168.1.5");
        assert_eq!(config.port, 30010);
        assert!(config.use_https);
        assert_eq!(config.intensity_ceiling, 0);
        assert_eq!(config.watchdog_secs, 60);
    }

    #[test]
    fn range_edges_are_accepted() {
        let text = "port = 1\nintensity_ceiling = 20\nwatchdog_secs = 1\n";
        let config = Config::from_toml_str(text).unwrap();
        assert_eq!(
            (config.port, config.intensity_ceiling, config.watchdog_secs),
            (1, 20, 1)
        );
        assert_eq!(Config::from_toml_str("port = 65535").unwrap().port, 65535);
    }

    #[test]
    fn dns_hostname_is_accepted() {
        let config = Config::from_toml_str("host = \"192-168-1-5.lovense.club\"").unwrap();
        assert_eq!(config.host, "192-168-1-5.lovense.club");
    }

    #[test]
    fn buttplug_section_parses_and_defaults() {
        let config = Config::from_toml_str("[buttplug]\nenabled = false\nscan_ms = 250\n").unwrap();
        assert!(!config.buttplug_enabled);
        assert_eq!(config.buttplug_scan_ms, 250);
        let config = Config::from_toml_str("[buttplug]\n").unwrap();
        assert!(config.buttplug_enabled);
        assert_eq!(config.buttplug_scan_ms, BUTTPLUG_SCAN_MS_DEFAULT);
        let config = Config::from_toml_str("").unwrap();
        assert!(config.buttplug_enabled, "the provider is on by default");
    }

    #[test]
    fn server_api_section_defaults_off_with_store_paths() {
        // The D-1451 posture: off by default, local routes default;
        // the section names password-store paths, never values.
        let config = Config::from_toml_str("").unwrap();
        assert!(!config.server_api_enabled);
        assert_eq!(
            config.server_api_token_pass_entry,
            SERVER_API_TOKEN_PASS_ENTRY_DEFAULT
        );
        assert_eq!(
            config.server_api_uid_pass_entry,
            SERVER_API_UID_PASS_ENTRY_DEFAULT
        );
        let config = Config::from_toml_str("[server_api]\n").unwrap();
        assert!(!config.server_api_enabled, "an empty section stays off");
        let config = Config::from_toml_str(
            "[server_api]\nenabled = true\ntoken_pass_entry = \"lovense/dev/token\"\n",
        )
        .unwrap();
        assert!(config.server_api_enabled);
        assert_eq!(config.server_api_token_pass_entry, "lovense/dev/token");
        assert_eq!(
            config.server_api_uid_pass_entry,
            SERVER_API_UID_PASS_ENTRY_DEFAULT
        );
    }

    #[test]
    fn missing_file_is_config_missing() {
        let error = Config::load(Path::new("/nonexistent/lovense-mcp/none.toml")).unwrap_err();
        assert_eq!(error.code, ErrorCode::ConfigMissing);
    }

    // --- adversarial ---

    #[test]
    fn unknown_key_is_refused() {
        let error = refused("transport = \"mock\"\ntoken = \"x\"\n");
        assert_eq!(error.code, ErrorCode::ConfigInvalid);
        assert!(error.message.contains("token"), "{}", error.message);
    }

    #[test]
    fn ceiling_21_is_refused() {
        let error = refused("intensity_ceiling = 21");
        assert_eq!(error.code, ErrorCode::ConfigInvalid);
        assert!(error.message.contains("intensity_ceiling"));
        refused("intensity_ceiling = -1");
    }

    #[test]
    fn port_0_and_overflow_are_refused() {
        assert!(refused("port = 0").message.contains("port"));
        assert!(refused("port = 65536").message.contains("port"));
        assert!(refused("port = -1").message.contains("port"));
    }

    #[test]
    fn watchdog_0_and_61_are_refused() {
        assert!(
            refused("watchdog_secs = 0")
                .message
                .contains("watchdog_secs")
        );
        assert!(
            refused("watchdog_secs = 61")
                .message
                .contains("watchdog_secs")
        );
    }

    #[test]
    fn bad_transport_value_is_refused() {
        assert!(
            refused("transport = \"cloud\"")
                .message
                .contains("transport")
        );
        assert!(
            refused("transport = \"MOCK\"")
                .message
                .contains("transport")
        );
        refused("transport = 1");
    }

    #[test]
    fn hosts_that_could_rewrite_the_url_are_refused() {
        for host in [
            "http://evil",
            "evil/path",
            "user@host",
            "host:1234",
            "host name",
            "host?x=1",
            "host#frag",
            "-leading",
            "[::1]",
            "host\n",
        ] {
            let text = format!("host = {}", toml_string(host));
            assert!(refused(&text).message.contains("host"), "host {host:?}");
        }
        refused(&format!("host = \"{}\"", "a".repeat(254)));
    }

    #[test]
    fn intiface_section_defaults_off_with_measured_defaults() {
        let config = Config::default();
        assert!(
            !config.intiface.enabled,
            "the client provider is off by default"
        );
        assert_eq!(config.intiface.kind, IntifaceClientKind::Engine);
        assert_eq!(config.intiface.kind.discriminant(), 0);
        assert_eq!(config.intiface.host, "127.0.0.1");
        assert_eq!(config.intiface.port, 62346);
        let config = Config::from_toml_str("[intiface]\n").unwrap();
        assert!(!config.intiface.enabled, "an empty section stays off");
        assert_eq!(config.intiface.port, INTIFACE_PORT_DEFAULT);
    }

    #[test]
    fn intiface_section_parses_kind_host_and_port() {
        let config = Config::from_toml_str(
            "[intiface]\nenabled = true\nkind = \"central\"\nhost = \"192.168.1.20\"\nport = 12345\n",
        )
        .unwrap();
        assert!(config.intiface.enabled);
        assert_eq!(config.intiface.kind, IntifaceClientKind::Central);
        assert_eq!(config.intiface.kind.discriminant(), 1);
        assert_eq!(config.intiface.host, "192.168.1.20");
        assert_eq!(config.intiface.port, 12345);
    }

    #[test]
    fn intiface_section_is_fail_closed() {
        assert_eq!(
            refused("[intiface]\ntoken = \"x\"").code,
            crate::error::ErrorCode::ConfigInvalid,
            "an unknown key (a credential above all) refuses the config"
        );
        assert!(
            refused("[intiface]\nkind = \"desktop\"")
                .message
                .contains("intiface.kind")
        );
        assert!(
            refused("[intiface]\nport = 0")
                .message
                .contains("intiface.port")
        );
        assert!(
            refused("[intiface]\nport = 65536")
                .message
                .contains("intiface.port")
        );
        assert!(
            refused("[intiface]\nhost = \"\"")
                .message
                .contains("intiface.host")
        );
    }

    #[test]
    fn buttplug_section_is_fail_closed_too() {
        // Unknown keys inside the section refuse, exactly like the top
        // level — a stray credential-shaped key has nowhere to hide.
        assert!(
            refused("[buttplug]\ntoken = \"x\"")
                .message
                .contains("token")
        );
        assert!(
            refused("[buttplug]\nscan_ms = 99")
                .message
                .contains("buttplug.scan_ms")
        );
        assert!(
            refused("[buttplug]\nscan_ms = 10001")
                .message
                .contains("buttplug.scan_ms")
        );
        refused("[buttplug]\nenabled = \"yes\"");
    }

    #[test]
    fn server_api_section_is_fail_closed_too() {
        // A credential value has nowhere to land: `token` is an
        // unknown key here and refuses the config outright (D-1451:
        // the token lives in the password store, never in config).
        assert!(
            refused("[server_api]\ntoken = \"x\"")
                .message
                .contains("token")
        );
        assert!(refused("[server_api]\nuid = \"x\"").message.contains("uid"));
        refused("[server_api]\nenabled = \"yes\"");
        refused("[server_api]\nenabled = 1");
    }

    #[test]
    fn server_api_pass_entries_cannot_escape_the_store() {
        for entry in [
            "/etc/passwd",
            "../secret",
            "lovense/../secret",
            "lovense//token",
            "lovense/token ",
            "lovense\\token",
            "lovense/token\n",
            "",
        ] {
            let text = format!("[server_api]\ntoken_pass_entry = {}", toml_string(entry));
            assert!(
                refused(&text)
                    .message
                    .contains("server_api.token_pass_entry"),
                "entry {entry:?}"
            );
        }
        refused(&format!(
            "[server_api]\nuid_pass_entry = \"{}\"",
            "a/".repeat(70)
        ));
    }

    #[test]
    fn wrong_types_and_malformed_toml_are_refused() {
        refused("use_https = \"yes\"");
        refused("port = \"20010\"");
        refused("transport = ");
        refused("[section]\nhost = \"x\"");
    }

    // --- [tcode] (KoiSync landing) ------------------------------------

    #[test]
    fn tcode_is_off_by_default_with_koisync_limits() {
        let config = Config::from_toml_str("").unwrap();
        assert!(!config.tcode.enabled);
        assert_eq!(config.tcode.axis_min, [10; 6]);
        assert_eq!(config.tcode.axis_max, [90; 6]);
        assert_eq!(config.tcode.max_step, 4);
        let config = Config::from_toml_str(
            "[tcode]\nenabled = true\ndevice = \"OSR2\"\nlink = \"serial\"\n\
             serial = \"/dev/ttyUSB0\"\nbaud = 230400\naxis_min = [0,0,0,0,0,0]\n\
             axis_max = [100,100,100,100,100,100]\nmax_step = 100\n",
        )
        .unwrap();
        assert!(config.tcode.enabled);
        assert_eq!(
            config.tcode.link,
            TcodeLinkKind::Serial {
                path: "/dev/ttyUSB0".into(),
                baud: 230_400
            }
        );
    }

    #[test]
    fn tcode_section_fails_closed() {
        for text in [
            "[tcode]\ndevice = \"Handy\"",
            "[tcode]\nlink = \"bluetooth\"",
            "[tcode]\nlink = \"serial\"",
            "[tcode]\nlink = \"serial\"\nserial = \"COM3\"",
            "[tcode]\nlink = \"serial\"\nserial = \"/dev/../etc/passwd\"",
            "[tcode]\nlink = \"serial\"\nserial = \"/dev/ttyUSB0\"\nbaud = 9",
            "[tcode]\nlink = \"serial\"\nserial = \"/dev/ttyUSB0\"\nhost = \"x\"",
            "[tcode]\nport = 0",
            "[tcode]\nhost = \"http://x\"",
            "[tcode]\nbaud = 115200",
            "[tcode]\naxis_min = [0,0,0]",
            "[tcode]\naxis_max = [101,0,0,0,0,0]",
            "[tcode]\naxis_min = [50,0,0,0,0,0]\naxis_max = [40,90,90,90,90,90]",
            "[tcode]\nmax_step = 0",
            "[tcode]\nwebhook = \"x\"",
        ] {
            assert_eq!(refused(text).code, ErrorCode::ConfigInvalid, "{text}");
        }
    }

    fn toml_string(value: &str) -> String {
        format!(
            "\"{}\"",
            value
                .replace('\\', "\\\\")
                .replace('"', "\\\"")
                .replace('\n', "\\n")
        )
    }
}

#[cfg(test)]
mod rumble_config_tests {
    use super::*;

    const GOOD: &str = r#"[rumble]
enabled = true
tick_ms = 200
socket = "/run/user/1000/ache-rumble.sock"
[[rumble.source]]
id = "torogao"
gain_percent = 150
ceiling_percent = 80
[[rumble.map]]
source = "torogao"
motor = "heavy"
device = "buttplug:1"
function = "Vibrate"
max_strength = 12
[[rumble.map]]
source = "torogao"
motor = "light"
device = "buttplug:0"
function = "Suction"
"#;

    fn refused_field(text: &str) -> String {
        match Config::from_toml_str(text) {
            Ok(config) => panic!("config was accepted: {:?}", config.rumble),
            Err(error) => {
                assert_eq!(error.code, ErrorCode::ConfigInvalid);
                error.message
            }
        }
    }

    // --- validation ---

    #[test]
    fn rumble_is_off_by_default() {
        let config = Config::from_toml_str("").unwrap();
        assert!(!config.rumble.enabled);
        assert!(config.rumble.sources.is_empty() && config.rumble.mappings.is_empty());
        assert_eq!(config.rumble.socket, None);
        let config = Config::from_toml_str("[rumble]\n").unwrap();
        assert!(!config.rumble.enabled, "an empty section stays master-off");
    }

    #[test]
    fn a_full_rumble_section_parses_with_defaults_filled() {
        let rumble = Config::from_toml_str(GOOD).unwrap().rumble;
        assert!(rumble.enabled);
        assert_eq!(rumble.tick_ms, 200);
        assert_eq!(
            rumble.socket.as_deref(),
            Some("/run/user/1000/ache-rumble.sock")
        );
        assert_eq!(
            rumble.sources,
            vec![SourceRegistration {
                id: "torogao".into(),
                gain_percent: 150,
                ceiling_percent: 80
            }]
        );
        assert_eq!(rumble.mappings[0].motor, Motor::Heavy);
        assert_eq!(rumble.mappings[0].max_strength, 12);
        assert_eq!(rumble.mappings[1].function, "Suction");
        assert_eq!(rumble.mappings[1].max_strength, 20, "default is full scale");
    }

    // --- adversarial ---

    #[test]
    fn rumble_out_of_range_knobs_are_refused_by_field() {
        let socket = r#"socket = "/run/user/1000/ache-rumble.sock""#;
        for (from, to, field) in [
            ("tick_ms = 200", "tick_ms = 99", "rumble.tick_ms"),
            ("tick_ms = 200", "tick_ms = 1001", "rumble.tick_ms"),
            (
                "gain_percent = 150",
                "gain_percent = 0",
                "rumble.source.gain_percent",
            ),
            (
                "gain_percent = 150",
                "gain_percent = 501",
                "rumble.source.gain_percent",
            ),
            (
                "ceiling_percent = 80",
                "ceiling_percent = 101",
                "rumble.source.ceiling_percent",
            ),
            (
                "max_strength = 12",
                "max_strength = 21",
                "rumble.map.max_strength",
            ),
            (
                r#"motor = "heavy""#,
                r#"motor = "left""#,
                "rumble.map.motor",
            ),
            (
                r#"function = "Vibrate""#,
                r#"function = "Stroke""#,
                "rumble.map.function",
            ),
            (
                r#"function = "Vibrate""#,
                r#"function = "Thrusting""#,
                "rumble.map.function",
            ),
            (socket, r#"socket = "relative.sock""#, "rumble.socket"),
            (socket, r#"socket = "/run/../etc/x""#, "rumble.socket"),
        ] {
            let text = GOOD.replacen(from, to, 1);
            assert_ne!(text, GOOD, "{from} must occur in the fixture");
            let message = refused_field(&text);
            assert!(message.contains(field), "{to}: {message}");
        }
    }

    #[test]
    fn rumble_mapping_must_name_a_registered_source_and_be_unique() {
        let text = GOOD.replacen(
            "source = \"torogao\"\nmotor = \"heavy\"",
            "source = \"stranger\"\nmotor = \"heavy\"",
            1,
        );
        assert!(refused_field(&text).contains("rumble.map.source"));
        let text = format!("{GOOD}[[rumble.source]]\nid = \"torogao\"\n");
        assert!(refused_field(&text).contains("registered twice"));
        let text = format!(
            "{GOOD}[[rumble.map]]\nsource = \"torogao\"\nmotor = \"heavy\"\n\
             device = \"buttplug:1\"\nfunction = \"Vibrate\"\n"
        );
        assert!(refused_field(&text).contains("declared twice"));
    }

    #[test]
    fn rumble_enabled_without_mappings_and_unknown_keys_refuse() {
        assert!(refused_field("[rumble]\nenabled = true\n").contains("rumble.enabled"));
        let error = Config::from_toml_str("[rumble]\nstrength = 20\n").unwrap_err();
        assert_eq!(error.code, ErrorCode::ConfigInvalid);
        let error =
            Config::from_toml_str("[rumble]\n[[rumble.source]]\nid = \"a\"\ntoken = \"x\"\n")
                .unwrap_err();
        assert_eq!(error.code, ErrorCode::ConfigInvalid);
    }

    // --- xtoys ---

    #[test]
    fn xtoys_defaults_off_with_store_path() {
        let config = Config::from_toml_str("").unwrap();
        assert!(!config.xtoys.enabled);
        assert_eq!(
            config.xtoys.webhook_id_pass_entry,
            XTOYS_WEBHOOK_ID_PASS_ENTRY_DEFAULT
        );
        assert_eq!(config.xtoys.auth_token_pass_entry, None);
        assert!(config.xtoys.devices.is_empty());
        assert_eq!(config.xtoys, XtoysConfig::default());
    }

    #[test]
    fn xtoys_section_declares_devices_and_paths() {
        let text = "[xtoys]\nenabled = true\nwebhook_id_pass_entry = \"xtoys/main-hook\"\n\
                    auth_token_pass_entry = \"xtoys/main-token\"\n\
                    [[xtoys.device]]\nslug = \"lush-4\"\nname = \"Lush 4\"\n\
                    kind = \"Vibrator\"\n\
                    [[xtoys.device.capability]]\nfeature = \"Vibrate\"\nmax = 20\n\
                    [[xtoys.device]]\nslug = \"estim-unit\"\nname = \"EStim Unit\"\n\
                    class_e = true\nwaveform_documented = false\n\
                    [[xtoys.device.capability]]\nfeature = \"Shock\"\n";
        let config = Config::from_toml_str(text).unwrap();
        assert!(config.xtoys.enabled);
        assert_eq!(config.xtoys.webhook_id_pass_entry, "xtoys/main-hook");
        assert_eq!(
            config.xtoys.auth_token_pass_entry.as_deref(),
            Some("xtoys/main-token")
        );
        assert_eq!(config.xtoys.devices.len(), 2);
        let lush = &config.xtoys.devices[0];
        assert_eq!(lush.slug, "lush-4");
        assert_eq!(lush.capabilities.len(), 1);
        assert_eq!(lush.capabilities[0].max, Some(20));
        assert!(!lush.class_e);
        let estim = &config.xtoys.devices[1];
        assert!(estim.class_e);
        assert!(!estim.waveform_documented);
        // An electrical modality is carried unmapped, never folded
        // into a motor feature (SAFETY-ADVISORY-CLASS-E.md).
        assert_eq!(estim.capabilities[0].feature, "Shock");
        assert_eq!(estim.capabilities[0].max, None);
    }

    #[test]
    fn xtoys_credential_values_and_bad_shapes_refuse() {
        // A webhook id VALUE has no field to land in.
        let error = Config::from_toml_str("[xtoys]\nwebhook_id = \"abc123\"\n").unwrap_err();
        assert_eq!(error.code, ErrorCode::ConfigInvalid);
        // Wrong types refuse rather than coerce.
        let error = Config::from_toml_str("[xtoys]\nenabled = \"yes\"\n").unwrap_err();
        assert_eq!(error.code, ErrorCode::ConfigInvalid);
        // A pass entry is a relative store path, never a traversal.
        let message = refused_field("[xtoys]\nwebhook_id_pass_entry = \"../secret\"\n");
        assert!(message.contains("xtoys.webhook_id_pass_entry"), "{message}");
    }

    #[test]
    fn xtoys_declaration_validation_refuses() {
        let device = |body: &str| format!("[xtoys]\n[[xtoys.device]]\n{body}");
        // Slug charset: uppercase and a leading dash both refuse.
        let message = refused_field(&device("slug = \"Lush\"\nname = \"x\"\n"));
        assert!(message.contains("xtoys.device.slug"), "{message}");
        let message = refused_field(&device("slug = \"-lush\"\nname = \"x\"\n"));
        assert!(message.contains("xtoys.device.slug"), "{message}");
        // Duplicate slugs refuse: a slug is a device identity.
        let text = format!(
            "{}{}",
            device("slug = \"a\"\nname = \"x\"\n"),
            "[[xtoys.device]]\nslug = \"a\"\nname = \"y\"\n"
        );
        let message = refused_field(&text);
        assert!(message.contains("xtoys.device.slug"), "{message}");
        // A gate feature without a max refuses: the declaration is
        // data the gate trusts.
        let message = refused_field(&device(
            "slug = \"a\"\nname = \"x\"\n[[xtoys.device.capability]]\nfeature = \"Vibrate\"\n",
        ));
        assert!(message.contains("xtoys.device.capability.max"), "{message}");
        // A max above the feature's API maximum refuses (Pump is 3).
        let message = refused_field(&device(
            "slug = \"a\"\nname = \"x\"\n[[xtoys.device.capability]]\nfeature = \"Pump\"\nmax = 20\n",
        ));
        assert!(message.contains("xtoys.device.capability.max"), "{message}");
        // An unmapped feature claiming a max refuses.
        let message = refused_field(&device(
            "slug = \"a\"\nname = \"x\"\n[[xtoys.device.capability]]\nfeature = \"Shock\"\nmax = 100\n",
        ));
        assert!(message.contains("xtoys.device.capability.max"), "{message}");
    }

    #[test]
    fn xtoys_narrowed_max_is_accepted() {
        // A declaration may narrow a device below the API maximum.
        let text = "[xtoys]\n[[xtoys.device]]\nslug = \"a\"\nname = \"x\"\n\
                    [[xtoys.device.capability]]\nfeature = \"Pump\"\nmax = 2\n";
        let config = Config::from_toml_str(text).unwrap();
        assert_eq!(config.xtoys.devices[0].capabilities[0].max, Some(2));
    }
}

#[cfg(test)]
mod game_config_tests {
    use super::*;

    const GOOD: &str = r#"[game]
enabled = true
tick_ms = 200
socket = "/run/user/1000/ache-game.sock"
[[game.source]]
id = "beat-game"
gain_percent = 150
ceiling_percent = 80
[[game.map]]
source = "beat-game"
event = "hit"
kind = "pulse"
device = "buttplug:1"
function = "Vibrate"
max_strength = 12
[[game.map]]
source = "beat-game"
event = "depth"
kind = "position"
device = "lovense:solace"
function = "Stroke"
[[game.map]]
source = "beat-game"
event = "arousal"
kind = "threshold_stop"
device = "buttplug:1"
function = "Vibrate"
threshold_percent = 75
"#;

    fn refused_field(text: &str) -> String {
        match Config::from_toml_str(text) {
            Ok(config) => panic!("config was accepted: {:?}", config.game),
            Err(error) => {
                assert_eq!(error.code, ErrorCode::ConfigInvalid);
                error.message
            }
        }
    }

    #[test]
    fn game_is_off_by_default() {
        let config = Config::from_toml_str("").unwrap();
        assert!(!config.game.enabled);
        assert!(config.game.sources.is_empty() && config.game.mappings.is_empty());
        let config = Config::from_toml_str("[game]\n").unwrap();
        assert!(!config.game.enabled, "an empty section stays master-off");
    }

    #[test]
    fn a_full_game_section_parses_with_defaults_filled() {
        let config = Config::from_toml_str(GOOD).unwrap();
        assert!(config.game.enabled);
        assert_eq!(config.game.tick_ms, 200);
        assert_eq!(config.game.sources.len(), 1);
        assert_eq!(config.game.mappings.len(), 3);
        // Defaults: max_strength 20, threshold_percent 100.
        assert_eq!(config.game.mappings[1].max_strength, 20);
        assert_eq!(config.game.mappings[0].threshold_percent, 100);
        assert_eq!(config.game.mappings[2].threshold_percent, 75);
    }

    #[test]
    fn game_refuses_unknown_kinds_functions_and_unregistered_sources() {
        let bad_kind = GOOD.replace("kind = \"pulse\"", "kind = \"blast\"");
        assert!(refused_field(&bad_kind).contains("game.map.kind"));
        let bad_function = GOOD.replace("function = \"Stroke\"", "function = \"Zap\"");
        assert!(refused_field(&bad_function).contains("game.map.function"));
        let bad_source = GOOD.replace(
            "source = \"beat-game\"\nevent = \"hit\"",
            "source = \"ghost\"\nevent = \"hit\"",
        );
        assert!(refused_field(&bad_source).contains("game.map.source"));
        let bad_strength = GOOD.replace("max_strength = 12", "max_strength = 21");
        assert!(refused_field(&bad_strength).contains("game.map.max_strength"));
        let bad_threshold = GOOD.replace("threshold_percent = 75", "threshold_percent = 101");
        assert!(refused_field(&bad_threshold).contains("game.map.threshold_percent"));
    }

    #[test]
    fn game_threshold_above_the_source_ceiling_is_refused() {
        // F-3: GOOD's source is capped at 80%, so its readings can
        // never reach a 90% threshold — the interlock would validate
        // clean and never trip. (GOOD's own 75% threshold is
        // reachable and stays accepted.)
        let text = GOOD.replace("threshold_percent = 75", "threshold_percent = 90");
        assert!(refused_field(&text).contains("game.map.threshold_percent"));
    }

    #[test]
    fn game_enabled_with_no_mappings_is_refused() {
        let text = "[game]\nenabled = true\n[[game.source]]\nid = \"g\"\n";
        assert!(refused_field(text).contains("game.enabled"));
    }

    #[test]
    fn shipped_game_profiles_all_parse_and_enable() {
        let dir =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples/game-profiles");
        let mut seen = 0;
        for entry in std::fs::read_dir(&dir).expect("examples/game-profiles exists") {
            let path = entry.unwrap().path();
            if path.extension().is_some_and(|ext| ext == "toml") {
                let text = std::fs::read_to_string(&path).unwrap();
                let config = Config::from_toml_str(&text)
                    .unwrap_or_else(|error| panic!("{}: {}", path.display(), error.message));
                assert!(config.game.enabled, "{} must enable [game]", path.display());
                assert!(
                    !config.game.mappings.is_empty(),
                    "{} must declare mappings",
                    path.display()
                );
                seen += 1;
            }
        }
        assert_eq!(seen, 5, "five adapter profiles ship");
    }
}

#[cfg(test)]
mod joy_config_tests {
    use super::*;

    #[test]
    fn joy_defaults_are_the_measured_contract() {
        let config = Config::default();
        assert!(!config.joy.enabled, "joy is off by default");
        assert_eq!(config.joy.device_name, crate::provider_joy::DEVICE_NAME);
        assert_eq!(config.joy.service_uuid, crate::provider_joy::SERVICE_UUID);
        assert_eq!(config.joy.notify_uuid, crate::provider_joy::NOTIFY_UUID);
        assert_eq!(config.joy.write_uuid, crate::provider_joy::WRITE_UUID);
        assert_eq!(config.joy.mtu, crate::provider_joy::MTU);
        assert_eq!(config.joy.rssi_poll_ms, 2000);
    }

    #[test]
    fn joy_section_parses_and_unknown_keys_refuse() {
        let config = Config::from_toml_str("[joy]\nenabled = true\n").unwrap();
        assert!(config.joy.enabled);
        assert_eq!(config.joy.device_name, "JoyAndAccelerometer");
        // Unknown keys refuse the whole config (a credential-shaped
        // key above all: this contract has no credentials).
        assert!(Config::from_toml_str("[joy]\nenabled = true\ntoken = \"x\"\n").is_err());
        assert!(Config::from_toml_str("[joy]\nmtu = 9999\n").is_err());
        assert!(Config::from_toml_str("[joy]\nservice_uuid = \"nope\"\n").is_err());
    }
}

#[cfg(test)]
mod xdg_path_tests {
    use super::*;

    #[test]
    fn xdg_path_prefers_xdg_config_home() {
        let p = xdg_config_path_from(
            Some("/tmp/xdg".into()),
            Some("/home/op".into()),
        );
        assert_eq!(p, Some(PathBuf::from("/tmp/xdg/ache/ache.toml")));
    }

    #[test]
    fn xdg_path_falls_back_to_home_config() {
        let p = xdg_config_path_from(None, Some("/home/op".into()));
        assert_eq!(
            p,
            Some(PathBuf::from("/home/op/.config/ache/ache.toml"))
        );
    }

    #[test]
    fn xdg_path_empty_xdg_falls_back() {
        let p = xdg_config_path_from(Some("".into()), Some("/home/op".into()));
        assert_eq!(
            p,
            Some(PathBuf::from("/home/op/.config/ache/ache.toml"))
        );
    }

    #[test]
    fn xdg_path_no_home_is_none() {
        assert_eq!(xdg_config_path_from(None, None), None);
        assert_eq!(
            xdg_config_path_from(Some("/tmp/xdg".into()), None),
            Some(PathBuf::from("/tmp/xdg/ache/ache.toml"))
        );
    }
}
