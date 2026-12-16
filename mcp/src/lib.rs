//! ache — the unified haptics MCP server. One server, five
//! providers behind a seam: Lovense toys over the Standard API local
//! Game Mode route, Buttplug devices over an embedded in-process
//! Buttplug server, the opt-in Lovense Server API cloud route
//! (step 4, D-1451; off by default, its developer token referenced
//! by password-store path only), the TCode multi-axis provider, and
//! the opt-in XToys webhook cloud route (DESIGN §5.2; off by
//! default, its webhook id referenced by password-store path only).
//! Every output on every provider passes the pure `decide()` gate
//! in `decide.rs` before it can reach a device.
//!
//! The protocol layer is rmcp, modern era only (2026-07-28), behind
//! the byte-level era guard in `guard.rs`, which owns the
//! line-framing contract the pre-migration hand-rolled server
//! defined. Configuration still fails closed before anything serves.
//!
//! Library shape (Android lane, 2026-11-28): every module is private.
//! The public surface is exactly two session runners over the same
//! code path — [`run_stdio`] (the stdio server binary) and
//! [`embedded::serve_lines`] (an in-process session whose client
//! speaks the same JSON-RPC lines over channels). No provider, gate
//! or state type is reachable from outside the crate, so a caller can
//! only ever act through `tools/call`.
//!
//! One named exception (generic-BLE tranche T5, 2026-12-03):
//! [`provider_ble`] is public. It began as a pure document core —
//! parsing, freeze verification, and channel encodings over frozen
//! `ble-device-profile/1` documents — exposed so the
//! `ache-boudoir-bind` consumer shares the one verification core
//! instead of growing a second. The Rust landing tranche
//! (2026-12-03) extended the public BLE surface for the
//! programme's own operator tooling: `ble_enrol` (the enrolment
//! wizard and gate), `ble_transport` (the transport seam),
//! `ble_sim` (the simulator fleet), and `ble_pyjson` (the freeze
//! writers), and the runtime provider joined [`provider_ble`].
//! The serving surface is unchanged: everything that can act on
//! a session still goes through `tools/call` and the one gate.

#![forbid(unsafe_code)]

mod app;
mod automation;
pub mod ble_enrol;
pub mod ble_pyjson;
pub mod ble_sim;
pub mod ble_transport;
mod config;
mod decide;
mod error;
mod expr;
mod funscript;
mod game;
mod guard;
mod pattern;
mod provider;
// The ble-device-profile/1 module (generic-BLE programme T4),
// public since T5: the ache-boudoir-bind consumer builds its
// verify-then-bind on this verification core. The Rust landing
// tranche (2026-12-03) landed the config section and
// provider-set wiring the T4 record named as the remainder;
// the runtime provider lives in this module too.
pub mod provider_ble;
mod provider_buttplug;
mod provider_intiface;
pub mod provider_joy;
mod provider_server_api;
mod provider_tcode;
mod provider_xtoys;
mod receipt;
#[cfg(test)]
mod replay_tests;
mod rumble;
mod server;
mod service;
mod session;
mod state;
mod tasks;
#[cfg(test)]
mod test_stub;
mod transport;

use std::process::ExitCode;
use std::sync::{Arc, Mutex};

use config::{CONFIG_ENV, Config, TransportKind};
use provider::{DeviceProvider, FakeButtplug, InertProvider, ProviderId};
use provider_server_api::PairingProvider;
use rmcp::ServiceExt;
use server::Server;
use service::AcheService;
use tokio::io::AsyncRead;

/// Exit status for a refused configuration.
const EXIT_CONFIG_INVALID: u8 = 2;
/// Exit status when stdio itself fails.
const EXIT_IO_FAILED: u8 = 1;

/// The stdio server: load the config named by `ACHE_MCP_CONFIG`,
/// else the XDG config file (`$XDG_CONFIG_HOME/ache/ache.toml`)
/// when one exists, else the defaults; then serve one session
/// over real stdin/stdout.
pub fn run_stdio() -> ExitCode {
    // Fail closed: refuse to serve under a config that does not validate.
    let config = match std::env::var_os(CONFIG_ENV) {
        // No explicit file: fall back to the XDG config file when
        // one exists, else the compiled defaults. A present XDG
        // file that fails validation refuses, exactly like an
        // explicitly named one — fail closed either way.
        None => match crate::config::xdg_config_path() {
            Some(path) if path.is_file() => match Config::load(&path) {
                Ok(config) => config,
                Err(error) => {
                    eprintln!("{}", error.to_json());
                    return ExitCode::from(EXIT_CONFIG_INVALID);
                }
            },
            _ => Config::default(),
        },
        Some(path) => match Config::load(std::path::Path::new(&path)) {
            Ok(config) => config,
            Err(error) => {
                eprintln!("{}", error.to_json());
                return ExitCode::from(EXIT_CONFIG_INVALID);
            }
        },
    };
    let stdout: guard::SharedStdout = Arc::new(Mutex::new(std::io::stdout()));
    ExitCode::from(serve_session(config, tokio::io::stdin(), stdout))
}

/// Serve one session under a validated config: wire the providers,
/// run the guard over `client` → rmcp → `Server::dispatch_call`, and
/// zero any active output at end of input. Returns the process exit
/// status the stdio binary uses (0 clean, 1 io failure, 2 refused).
fn serve_session(
    config: Config,
    client: impl AsyncRead + Unpin + Send + 'static,
    stdout: guard::SharedStdout,
) -> u8 {
    eprintln!(
        "ache {}: lovense transport {}, buttplug {}, server api {}, xtoys {}, ble {}, unified output core (decide()-gated)",
        server::SERVER_VERSION,
        config.transport.as_str(),
        if config.buttplug_enabled {
            "embedded"
        } else {
            "disabled"
        },
        if config.server_api_enabled {
            "enabled"
        } else {
            "disabled"
        },
        if config.xtoys.enabled {
            "enabled"
        } else {
            "disabled"
        },
        if config.ble.enabled {
            "enabled"
        } else {
            "disabled"
        },
    );
    eprintln!(
        "ache: intiface client {}",
        if config.intiface.enabled {
            "enabled"
        } else {
            "disabled"
        },
    );
    let transport = transport::from_config(&config);
    let buttplug = buttplug_provider(&config);
    let (server_api, pairing) = server_api_provider(&config);
    let rumble = config.rumble.clone();
    let game = config.game.clone();
    let joy_config = config.joy.clone();
    let config_for_tcode = config.clone();
    let xtoys = xtoys_provider(&config);
    // The generic-BLE provider: a binding that does not resolve
    // against its frozen profiles refuses to serve rather than run
    // half-configured (the rumble precedent).
    let ble = match ble_provider(&config) {
        Ok(ble) => ble,
        Err(error) => {
            eprintln!("ache: ble provider refused to start: {error}");
            return EXIT_CONFIG_INVALID;
        }
    };
    let intiface = intiface_provider(&config);
    // The receipt signer: built only when the operator named a key
    // file in the environment. A named-but-broken key file refuses
    // to serve (exit 2, like a bad config) — a configured signer
    // never silently disables.
    let receipt_issuer = match std::env::var_os(receipt::KEY_FILE_ENV) {
        None => None,
        Some(path) => match receipt::ReceiptIssuer::from_key_file(std::path::Path::new(&path)) {
            Ok(issuer) => {
                eprintln!(
                    "ache: receipt signer configured ({} revision {})",
                    receipt::EXTENSION_ID,
                    receipt::EXTENSION_REVISION
                );
                Some(issuer)
            }
            Err(error) => {
                eprintln!("ache: {error}");
                return EXIT_CONFIG_INVALID;
            }
        },
    };
    let mut server = Server::new(config, transport)
        .with_intiface(intiface)
        .with_buttplug(buttplug)
        .with_server_api(server_api)
        .with_pairing(pairing)
        .with_tcode(tcode_provider(&config_for_tcode))
        .with_xtoys(xtoys);
    if let Some(ble) = ble {
        server = server.with_ble(ble);
    }
    // The custom-BLE JoyAndAccelerometer provider (#257): opt-in,
    // off by default; the real-BLE backend posture is the existing
    // transport seam's UnavailableTransport (HELD-UNTESTED over
    // the air — see provider_joy).
    if joy_config.enabled {
        let joy = crate::provider_joy::JoyProvider::new(
            joy_config.clone(),
            std::sync::Arc::new(crate::ble_transport::UnavailableTransport),
        );
        server = server.with_joy(Box::new(joy));
    }
    if let Some(issuer) = receipt_issuer {
        server = server.with_receipt_issuer(issuer);
    }
    let server = Arc::new(server);
    // The ache.rumble/v1 live input: only when the operator turned it
    // on AND named a socket. Off is the default; a socket that cannot
    // be bound refuses to serve rather than run half-configured.
    if let (true, Some(socket)) = (rumble.enabled, rumble.socket.as_deref()) {
        if let Err(error) = rumble::live::spawn(Arc::clone(&server), socket, rumble.tick_ms) {
            eprintln!("ache: rumble input failed: {error}");
            return EXIT_CONFIG_INVALID;
        }
        eprintln!(
            "ache: rumble input ({}) listening on {socket}",
            rumble::SPEC
        );
    }
    // The ache.game/v1 live input: same discipline as rumble — only
    // when the operator turned it on AND named a socket.
    if let (true, Some(socket)) = (game.enabled, game.socket.as_deref()) {
        if let Err(error) = game::live::spawn(Arc::clone(&server), socket, game.tick_ms) {
            eprintln!("ache: game input failed: {error}");
            return EXIT_CONFIG_INVALID;
        }
        eprintln!("ache: game input ({}) listening on {socket}", game::SPEC);
    }
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("ache: stdio failed: {error}");
            return EXIT_IO_FAILED;
        }
    };
    let outcome = runtime.block_on(run(Arc::clone(&server), client, stdout));
    // End of input (or a dead transport): the explicit shutdown path
    // zeroes any active output before the process goes, exactly as
    // the pre-migration serve loop did on EOF.
    if server.zero_on_shutdown() {
        eprintln!("ache: input closed with output active; stop sent, output zeroed");
    }
    match outcome {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("ache: stdio failed: {error}");
            EXIT_IO_FAILED
        }
    }
}

/// Serve one session: the era guard reads the client stream and pumps
/// SDK responses to the shared output; the rmcp service lives on the
/// other end of an in-process duplex and only ever sees the frames the
/// guard forwards. A closed transport (the guard shut the duplex at
/// EOF) is a clean end of session, not an error.
async fn run(
    server: Arc<Server>,
    client: impl AsyncRead + Unpin + Send + 'static,
    stdout: guard::SharedStdout,
) -> Result<(), Box<dyn std::error::Error>> {
    let (client_side, service_side) = tokio::io::duplex(64 * 1024);
    let (service_read, service_write) = tokio::io::split(service_side);
    let (pump_read, guard_write) = tokio::io::split(client_side);
    let (eof_tx, eof_rx) = tokio::sync::oneshot::channel::<()>();
    let guard_task = tokio::spawn(guard::run(client, stdout, guard_write, pump_read, eof_tx));
    let watchdog = service::spawn_watchdog(Arc::clone(&server));
    let service = AcheService::new(server);
    let running = match service.serve((service_read, service_write)).await {
        Ok(running) => running,
        // The transport closed before the discover bootstrap
        // completed (a client that connects and goes away): that is
        // end of input, the clean EOF path, not a failure.
        Err(rmcp::service::ServerInitializeError::ConnectionClosed(_)) => {
            watchdog.abort();
            guard_task.abort();
            return Ok(());
        }
        Err(error) => {
            watchdog.abort();
            guard_task.abort();
            return Err(Box::new(error));
        }
    };
    // The session ends when the guard reports end of input: the
    // guard shut the duplex, the service's transport closed, and its
    // task settles. A closed transport is a clean end of session;
    // only a failed service task is an error.
    let _ = eof_rx.await;
    let outcome = match running.waiting().await {
        Ok(_) => Ok(()),
        Err(error) => Err(Box::new(error) as Box<dyn std::error::Error>),
    };
    watchdog.abort();
    guard_task.abort();
    outcome
}

/// The in-process session (standalone Android topology, Owner ruling
/// 2026-11-28): the same `serve_session` the stdio binary runs, with
/// the client stream and the output swapped for channels carrying one
/// JSON-RPC message per item. Nothing else differs — the era guard,
/// the sequencer, rmcp, `dispatch_call`, `decide()`, the watchdog and
/// the zero-at-end-of-input path are the stdio server's own.
pub mod embedded {
    use std::io::Write;
    use std::sync::mpsc::{Receiver, Sender};
    use std::sync::{Arc, Mutex};

    use tokio::io::AsyncWriteExt;

    use crate::config::Config;

    /// Serve one in-process session on the calling thread until the
    /// client hangs up (every `Sender` for `from_client` dropped),
    /// which is this session's end of input: active output is zeroed
    /// exactly as at stdio EOF. `config_toml` is ache's own config
    /// text (`None` = documented defaults); a config that does not
    /// validate refuses to serve and returns its structured error.
    /// A fresh call is a fresh server — disarmed, nothing carried over.
    pub fn serve_lines(
        config_toml: Option<&str>,
        from_client: Receiver<String>,
        to_client: Sender<String>,
    ) -> Result<(), String> {
        let config = match config_toml {
            None => Config::default(),
            Some(text) => {
                Config::from_toml_str(text).map_err(|error| error.to_json().to_string())?
            }
        };
        let (mut feed, client) = tokio::io::duplex(64 * 1024);
        std::thread::spawn(move || {
            for line in from_client {
                let sent = futures::executor::block_on(async {
                    feed.write_all(line.as_bytes()).await?;
                    feed.write_all(b"\n").await?;
                    feed.flush().await
                });
                if sent.is_err() {
                    break;
                }
            }
            // `feed` drops here: the guard reads end of input.
        });
        let sink: crate::guard::SharedStdout = Arc::new(Mutex::new(LineSink {
            pending: Vec::new(),
            to_client,
        }));
        match crate::serve_session(config, client, sink) {
            0 => Ok(()),
            status => Err(format!("ache session ended with status {status}")),
        }
    }

    /// The embedded session's stdout: bytes in, one complete line out
    /// per channel item (newline stripped). A gone client is a write
    /// error, which the guard already treats as nothing to answer.
    struct LineSink {
        pending: Vec<u8>,
        to_client: Sender<String>,
    }

    impl Write for LineSink {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.pending.extend_from_slice(bytes);
            while let Some(end) = self.pending.iter().position(|&b| b == b'\n') {
                let line: Vec<u8> = self.pending.drain(..=end).collect();
                let text = String::from_utf8_lossy(&line[..end]).into_owned();
                self.to_client
                    .send(text)
                    .map_err(|_| std::io::Error::from(std::io::ErrorKind::BrokenPipe))?;
            }
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
}

/// Wire the Buttplug provider for a config, mirroring how
/// `transport::from_config` wires the Lovense one: mock mode gets the
/// fixture provider (labelled fixture everywhere its data appears);
/// real mode gets the embedded in-process server; a disabled provider
/// is inert and says so. A failed embedded start is an unavailable
/// provider, never a dead server: the Lovense side keeps serving.
fn buttplug_provider(config: &Config) -> Box<dyn DeviceProvider> {
    if !config.buttplug_enabled {
        return Box::new(InertProvider::disabled(
            ProviderId::Buttplug,
            "buttplug provider is disabled by configuration ([buttplug] enabled = false)",
        ));
    }
    match config.transport {
        TransportKind::Mock => Box::new(FakeButtplug::new()),
        TransportKind::Real => Box::new(provider_buttplug::EmbeddedButtplug::start(
            config.buttplug_scan_ms,
        )),
    }
}

/// Wire the Intiface client provider for a config (#251
/// landing), mirroring `server_api_provider`: disabled (the
/// default) wires the inert provider; mock mode gets the fixture
/// peer (no Intiface instance contacted, labelled fixture); real
/// mode gets the websocket peer to the configured external
/// Intiface instance, which connects lazily on first use and
/// never blocks serving.
fn intiface_provider(config: &Config) -> Box<dyn DeviceProvider> {
    if !config.intiface.enabled {
        return Box::new(InertProvider::disabled(
            ProviderId::Intiface,
            "intiface client provider is disabled by configuration \
             ([intiface] enabled = false); the embedded buttplug provider \
             remains the default buttplug route",
        ));
    }
    match config.transport {
        TransportKind::Mock => {
            let (provider, _fake) = provider_intiface::IntifaceProvider::fixture(&config.intiface);
            Box::new(provider)
        }
        TransportKind::Real => Box::new(provider_intiface::IntifaceProvider::new(
            config.intiface.clone(),
            Arc::new(provider_intiface::WsIntifacePeer::new(&config.intiface)),
            false,
        )),
    }
}

/// Wire the TCode provider (KoiSync landing), mirroring the others:
/// disabled by default; mock mode gets the fixture (a recording link,
/// labelled fixture); real mode opens the configured serial or UDP link.
/// A link that will not open is an unavailable provider, never a dead
/// server.
fn tcode_provider(config: &Config) -> provider_tcode::TcodeProvider {
    use config::TcodeLinkKind;
    use provider_tcode::{DeviceKind, RecordingLink, SerialLink, TcodeProvider, UdpLink};
    let section = &config.tcode;
    if !section.enabled {
        return TcodeProvider::disabled();
    }
    let kind = DeviceKind::parse(&section.device).expect("config validated the device kind");
    let mut limits = [decide::AxisLimit {
        min: 0,
        max: 0,
        max_step: 0,
    }; 6];
    for (axis, limit) in limits.iter_mut().enumerate() {
        *limit = decide::AxisLimit {
            min: section.axis_min[axis],
            max: section.axis_max[axis],
            max_step: section.max_step,
        };
    }
    if config.transport == TransportKind::Mock {
        return TcodeProvider::new("mock", kind, limits, Box::new(RecordingLink::new()));
    }
    let link: Result<Box<dyn provider_tcode::TcodeLink>, error::AcheError> = match &section.link {
        TcodeLinkKind::Udp { host, port } => UdpLink::open(host, *port).map(|l| Box::new(l) as _),
        TcodeLinkKind::Serial { path, baud } => {
            SerialLink::open(path, *baud).map(|l| Box::new(l) as _)
        }
    };
    match link {
        Ok(link) => TcodeProvider::new("ready", kind, limits, link),
        Err(error) => TcodeProvider::unavailable(format!("tcode link failed to open: {error}")),
    }
}

/// Wire the Server API provider for a config (D-1451), mirroring
/// `buttplug_provider`: the device provider and the pairing surface
/// travel together. Disabled (the default) wires the inert provider
/// and the refusing pairing surface — the bare `Server::new`
/// posture, made explicit here. Mock mode gets the fixture (no
/// network, no credential store). Real mode gets the cloud
/// provider; its credentials load lazily from the password store on
/// first use, never at startup, and never block serving.
fn server_api_provider(config: &Config) -> (Box<dyn DeviceProvider>, Box<dyn PairingProvider>) {
    if !config.server_api_enabled {
        return (
            Box::new(InertProvider::disabled(
                ProviderId::ServerApi,
                "server api provider is disabled by configuration \
                 ([server_api] enabled = false); local routes remain the default",
            )),
            Box::new(provider_server_api::NoPairing::disabled(
                "server api provider is disabled by configuration \
                 ([server_api] enabled = false); local routes remain the default",
            )),
        );
    }
    match config.transport {
        TransportKind::Mock => {
            let fixture = provider_server_api::FakeServerApi::new();
            (Box::new(fixture.clone()), Box::new(fixture))
        }
        TransportKind::Real => {
            let provider = Arc::new(provider_server_api::ServerApiProvider::new(
                config,
                Box::new(provider_server_api::RealServerApiTransport::new()),
                Box::new(provider_server_api::PassSecretSource),
            ));
            (Box::new(provider.clone()), Box::new(provider))
        }
    }
}

/// Wire the XToys webhook provider for a config (DESIGN §5.2),
/// mirroring `server_api_provider`. Disabled (the default) wires
/// the inert provider. Mock mode gets the provider over the fixture
/// transport (no relay, no credential store): the script peer
/// reports the declared devices as connected — or, with no devices
/// declared, two built-in fixture declarations — all labelled
/// fixture. Real mode gets the relay transport; the webhook id
/// loads lazily from the password store on first use, never at
/// startup, and never blocks serving.
fn xtoys_provider(config: &Config) -> Box<dyn DeviceProvider> {
    use provider_xtoys::{FakeXtoysTransport, ProbeBlock, WsTransport, XtoysProvider};
    if !config.xtoys.enabled {
        return Box::new(InertProvider::disabled(
            ProviderId::Xtoys,
            "xtoys provider is disabled by configuration \
             ([xtoys] enabled = false); local routes remain the default",
        ));
    }
    match config.transport {
        TransportKind::Mock => {
            let mut section = config.xtoys.clone();
            if section.devices.is_empty() {
                section.devices = vec![
                    config::XtoysDeviceDecl {
                        slug: "fixture-vibe".to_string(),
                        name: "Fixture Vibe (xtoys)".to_string(),
                        kind: Some("Vibrator".to_string()),
                        class_e: false,
                        waveform_documented: false,
                        capabilities: vec![config::XtoysCapabilityDecl {
                            feature: "Vibrate".to_string(),
                            max: Some(20),
                        }],
                    },
                    config::XtoysDeviceDecl {
                        slug: "fixture-multi".to_string(),
                        name: "Fixture Multi (xtoys)".to_string(),
                        kind: Some("Vibrator".to_string()),
                        class_e: false,
                        waveform_documented: false,
                        capabilities: vec![
                            config::XtoysCapabilityDecl {
                                feature: "Vibrate".to_string(),
                                max: Some(20),
                            },
                            config::XtoysCapabilityDecl {
                                feature: "Rotate".to_string(),
                                max: Some(20),
                            },
                        ],
                    },
                ];
            }
            let fake = FakeXtoysTransport::new();
            fake.set_blocks(
                section
                    .devices
                    .iter()
                    .map(|decl| ProbeBlock {
                        slug: decl.slug.clone(),
                        block: decl.kind.clone(),
                        connected: true,
                    })
                    .collect(),
            );
            Box::new(XtoysProvider::new(
                &section,
                Arc::new(fake),
                config.watchdog_secs,
                true,
            ))
        }
        TransportKind::Real => Box::new(XtoysProvider::new(
            &config.xtoys,
            Arc::new(WsTransport::new(
                &config.xtoys,
                Box::new(provider_server_api::PassSecretSource),
            )),
            config.watchdog_secs,
            false,
        )),
    }
}

/// The generic-BLE provider, when the operator enabled it:
/// `Ok(None)` keeps the server's inert default (its probe reports
/// the disabled-by-configuration state); `Ok(Some)` is the live
/// provider over the transport the build offers — the loopback
/// simulator's empty radio under Mock (it scans nothing: an
/// honest mock), the not-compiled-in backend under Real (every
/// operation refuses by name until the T6 hardware tranche lands
/// a real BLE backend; HELD-UNTESTED). A binding that does not
/// resolve against its frozen profiles is `Err` — the caller
/// refuses to serve.
fn ble_provider(config: &Config) -> std::result::Result<Option<Box<dyn DeviceProvider>>, String> {
    if !config.ble.enabled {
        return Ok(None);
    }
    let transport: std::sync::Arc<dyn crate::ble_transport::BleTransport> = match config.transport {
        TransportKind::Mock => std::sync::Arc::new(crate::ble_sim::LoopbackTransport::new(
            std::sync::Arc::new(std::sync::Mutex::new(crate::ble_sim::Radio::new())),
        )),
        TransportKind::Real => std::sync::Arc::new(crate::ble_transport::UnavailableTransport),
    };
    let provider = crate::provider_ble::BleProvider::from_config(config, transport)
        .map_err(|error| error.message)?;
    Ok(Some(Box::new(provider)))
}
