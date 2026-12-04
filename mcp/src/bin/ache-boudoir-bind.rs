//! ache-boudoir-bind — the boudoir → ache device-profile
//! bind consumer (generic-BLE tranche T5).
//!
//! Client-side tooling, not part of either server. It is
//! the consumption half of the `ble-device-profile/1`
//! format: where the G5 bridge (`ache-boudoir-load`)
//! consumes a character-profile as a *program* (its
//! patterns, presented to `ache_program_load`), a device
//! profile has no patterns — its consumption is
//! **verify-then-bind**. This tool fetches one enrolled
//! device-profile from a boudoir catalogue (a
//! freeze-verified read through boudoir's own
//! `catalogue_get`), checks the served freeze against the
//! caller's pinned, reviewed freeze, takes the concrete
//! anchor from the operator (`--anchor` — the binding,
//! which lives on ache's side and never in boudoir),
//! completes the frozen wizard document with that anchor,
//! and verifies the completed bytes through ache's
//! `ble-device-profile/1` loader
//! ([`ache::provider_ble::BleProfile`]), the one
//! verification core. On success it prints the binding
//! record: the data an ache `[[ble.device]]` config entry
//! carries (the config section itself is the T4 named
//! remainder; this tool produces its verified content).
//!
//! The freeze is the bind's identity end to end, twice
//! over: boudoir's entry freeze pins the class document
//! the operator reviewed, and the wizard's profile freeze
//! — which covers the concrete anchor — is recomputed
//! over the completed document, so only the anchor the
//! profile was frozen against reconstructs it. Any other
//! anchor refuses as a freeze mismatch; a profile with no
//! stop-verified channel refuses enrolment by name. A
//! refusal is surfaced with its own code:
//!
//! - a boudoir refusal is surfaced verbatim (`BDR-*`);
//! - a loader refusal is surfaced verbatim
//!   (`profile_freeze_mismatch`, `profile_invalid`,
//!   `enrolment_refused_no_verified_stop`, ...);
//! - `BRIDGE-FREEZE` — the served entry freeze differs
//!   from the pinned freeze (review drift), or the
//!   completed document's recomputed freeze differs from
//!   the recorded profile freeze (the supplied anchor does
//!   not belong to this profile);
//! - `BRIDGE-ID` — the served payload names another entry;
//! - `BRIDGE-PROVENANCE` — the entry or the document
//!   carries no manifest-grade provenance;
//! - `BRIDGE-KIND` / `BRIDGE-FORMAT` — the entry is not a
//!   `ble-device-profile/1` device-profile;
//! - `BRIDGE-ANCHOR` — the supplied anchor is malformed,
//!   or its kind is not the kind the profile's identity
//!   names;
//! - `BRIDGE-PEER` / `BRIDGE-ERA` / `BRIDGE-TRANSPORT` —
//!   the server at the other end is not the expected
//!   modern-era estate server, or the session broke.
//!
//! Tranche T6 extends the consumer to the format's
//! revision (`ble-device-profile/2`): the payload check
//! accepts either revision (the entry and the document
//! must name the same one), completion and verification
//! are unchanged — the loader is the
//! `ble-device-profile/1` loader under both — and the
//! binding record reports the revision's shapes as
//! what they are: a channel's stop `via` kind is
//! reported per channel, and a derived channel is
//! reported carried and unmapped (`offered: false`,
//! `derived: true`), never laundered into an
//! executable channel — the runtime refuses it at
//! execution by name
//! (`derived_channel_runtime_unmodelled`).
//!
//! Usage:
//!
//! ```text
//! ache-boudoir-bind --id <entry-id> --freeze <sha256>
//!     --anchor <concrete-anchor>
//!     [--catalogue <dir>] [--boudoir-bin <path>]
//! ```
//!
//! On success, one JSON binding record is printed to
//! stdout. A refusal prints one JSON
//! `{"error": {"code", "message"}}` line to stderr. Exit
//! codes: 0 bound; 1 a named refusal; 2 usage. Binding
//! causes no output on any device: it is configuration-
//! time verification, and nothing here opens a BLE
//! connection.

#![forbid(unsafe_code)]

use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::Duration;

use serde_json::{Value, json};

use ache::provider_ble::{BleProfile, freeze_hash};

/// The one protocol version both estate servers speak.
const MODERN_VERSION: &str = "2026-07-28";
/// Bound on waiting for one server response.
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(60);

const USAGE: &str = "\
ache-boudoir-bind — verify and bind a boudoir-enrolled device profile

USAGE:
    ache-boudoir-bind --id <entry-id> --freeze <sha256> --anchor <anchor> [options]

ARGUMENTS:
    --id <entry-id>          Enrolled ble-device-profile/1 device-profile
                             id in the boudoir catalogue. REQUIRED.
    --freeze <sha256>        The reviewed freeze hash of that boudoir
                             entry; the bind refuses (BRIDGE-FREEZE) if
                             boudoir serves any other bytes. REQUIRED.
    --anchor <anchor>        The concrete anchor of one physical unit:
                             a static address (AA:BB:CC:DD:EE:FF) for a
                             static-address profile, or the session
                             fingerprint (fp:...) for a session profile.
                             The anchor is the binding: it lives here, on
                             ache's side, and never in boudoir. REQUIRED.
    --catalogue <dir>        Boudoir catalogue directory, passed to the
                             boudoir server. Default: boudoir's own
                             resolution order.
    --boudoir-bin <path>     The boudoir server binary. Default: a
                             `boudoir` beside this binary, else PATH.

Exit codes: 0 bound (JSON record on stdout); 1 a named refusal
(JSON on stderr); 2 usage.";

/// A named refusal: a stable code and a human message, printed
/// as one JSON line and carried in the exit code.
#[derive(Debug)]
struct Refusal {
    code: String,
    message: String,
}

impl Refusal {
    fn new(code: &str, message: impl Into<String>) -> Refusal {
        Refusal {
            code: code.to_string(),
            message: message.into(),
        }
    }

    fn bridge(code: &str, message: impl Into<String>) -> Refusal {
        Refusal::new(code, message)
    }

    fn to_json_line(&self) -> String {
        json!({"error": {"code": self.code, "message": self.message}}).to_string()
    }
}

/// The era `_meta` every request carries (fleet dialect,
/// proven by ache's `scripts/stdio-smoke.sh`).
fn meta() -> Value {
    json!({
        "io.modelcontextprotocol/protocolVersion": MODERN_VERSION,
        "io.modelcontextprotocol/clientInfo": {
            "name": "ache-boudoir-bind",
            "version": env!("CARGO_PKG_VERSION"),
        },
        "io.modelcontextprotocol/clientCapabilities": {},
    })
}

/// One spawned MCP stdio server, spoken to in the modern era:
/// line-delimited JSON-RPC, one response per request, in
/// order (both estate guards guarantee the ordering).
struct Session {
    label: &'static str,
    child: Child,
    stdin: ChildStdin,
    lines: Receiver<String>,
    next_id: i64,
}

impl Session {
    fn spawn(label: &'static str, command: &mut Command) -> Result<Session, Refusal> {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|e| {
                Refusal::bridge(
                    "BRIDGE-TRANSPORT",
                    format!("cannot spawn the {label} server: {e}"),
                )
            })?;
        let stdin = child.stdin.take().expect("stdin is piped");
        let stdout = child.stdout.take().expect("stdout is piped");
        let (tx, rx) = std::sync::mpsc::channel::<String>();
        std::thread::spawn(move || {
            let reader = BufReader::new(stdout);
            for line in reader.lines() {
                match line {
                    Ok(line) => {
                        if tx.send(line).is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
        });
        Ok(Session {
            label,
            child,
            stdin,
            lines: rx,
            next_id: 1,
        })
    }

    /// Send one request and return its `result` value.
    /// Protocol-level errors become refusals carrying the
    /// server's numeric code as `rpc-<code>`.
    fn request(&mut self, method: &str, params: Value) -> Result<Value, Refusal> {
        let id = self.next_id;
        self.next_id += 1;
        let frame = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        let mut text = frame.to_string();
        text.push('\n');
        self.stdin
            .write_all(text.as_bytes())
            .and_then(|()| self.stdin.flush())
            .map_err(|e| {
                Refusal::bridge(
                    "BRIDGE-TRANSPORT",
                    format!("cannot write to the {} server: {e}", self.label),
                )
            })?;
        loop {
            let line = match self.lines.recv_timeout(RESPONSE_TIMEOUT) {
                Ok(line) => line,
                Err(RecvTimeoutError::Timeout) => {
                    return Err(Refusal::bridge(
                        "BRIDGE-TRANSPORT",
                        format!(
                            "the {} server did not answer `{method}` in time",
                            self.label
                        ),
                    ));
                }
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(Refusal::bridge(
                        "BRIDGE-TRANSPORT",
                        format!(
                            "the {} server closed the session during `{method}`",
                            self.label
                        ),
                    ));
                }
            };
            let message: Value = match serde_json::from_str(&line) {
                Ok(message) => message,
                Err(_) => continue, // not a JSON line; not ours to judge
            };
            if message.get("id").and_then(Value::as_i64) != Some(id) {
                continue; // a notification or another request's response
            }
            if let Some(error) = message.get("error") {
                let code = error.get("code").and_then(Value::as_i64).unwrap_or(0);
                let text = error
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("protocol error")
                    .to_string();
                return Err(Refusal::new(
                    &format!("rpc{code}"),
                    format!("{} server, `{method}`: {text}", self.label),
                ));
            }
            return Ok(message.get("result").cloned().unwrap_or(Value::Null));
        }
    }

    /// Open the session: `server/discover` must advertise the
    /// modern era, and `tools/list` must carry `tool`.
    fn open(&mut self, tool: &str) -> Result<(), Refusal> {
        let discovered = self.request("server/discover", json!({"_meta": meta()}))?;
        let versions = discovered
            .get("supportedVersions")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        if !versions.iter().any(|v| v.as_str() == Some(MODERN_VERSION)) {
            return Err(Refusal::bridge(
                "BRIDGE-ERA",
                format!(
                    "the {} server does not advertise protocol {MODERN_VERSION}",
                    self.label
                ),
            ));
        }
        let listed = self.request("tools/list", json!({"_meta": meta()}))?;
        let tools = listed
            .get("tools")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        if !tools
            .iter()
            .any(|t| t.get("name").and_then(Value::as_str) == Some(tool))
        {
            return Err(Refusal::bridge(
                "BRIDGE-PEER",
                format!("the {} server does not offer the `{tool}` tool", self.label),
            ));
        }
        Ok(())
    }

    /// Call one tool and return its JSON payload. A domain
    /// refusal (`isError` content carrying
    /// `{"error": {"code", "message"}}`) is surfaced verbatim.
    fn tool_call(&mut self, name: &str, arguments: Value) -> Result<Value, Refusal> {
        let result = self.request(
            "tools/call",
            json!({"name": name, "arguments": arguments, "_meta": meta()}),
        )?;
        tool_payload(&result).map_err(|mut refusal| {
            if refusal.code.starts_with("BRIDGE-") {
                refusal.message = format!("{} server, `{name}`: {}", self.label, refusal.message);
            }
            refusal
        })
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Extract a tool call's JSON payload from its result value,
/// mapping an `isError` result to the refusal it carries.
fn tool_payload(result: &Value) -> Result<Value, Refusal> {
    let text = result
        .get("content")
        .and_then(Value::as_array)
        .and_then(|blocks| blocks.first())
        .and_then(|block| block.get("text"))
        .and_then(Value::as_str)
        .ok_or_else(|| {
            Refusal::bridge(
                "BRIDGE-PROTOCOL",
                "tool result carries no text content".to_string(),
            )
        })?;
    let payload: Value = serde_json::from_str(text).map_err(|e| {
        Refusal::bridge("BRIDGE-PROTOCOL", format!("tool payload is not JSON: {e}"))
    })?;
    if result.get("isError").and_then(Value::as_bool) == Some(true) {
        let error = payload.get("error").cloned().unwrap_or(Value::Null);
        let code = error
            .get("code")
            .and_then(Value::as_str)
            .unwrap_or("unknown")
            .to_string();
        let message = error
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("tool refusal")
            .to_string();
        return Err(Refusal::new(&code, message));
    }
    Ok(payload)
}

/// A verified device-profile document: the class data the
/// bind needs, checked against the caller's pin.
#[derive(Debug)]
struct DeviceDoc {
    /// The enrolled profile body (the wizard document minus
    /// its freeze field, identity reduced to anchor_kind).
    profile: Value,
    /// The wizard's freeze over the complete document.
    profile_freeze: String,
}

fn non_empty_str(value: Option<&Value>) -> Option<&str> {
    value
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
}

/// Check a `catalogue_get` payload against the pin and the
/// device-profile law. Pure: the gate battery's planted
/// controls exercise this function directly.
fn verify_payload(payload: &Value, want_id: &str, want_freeze: &str) -> Result<DeviceDoc, Refusal> {
    let served_id = payload
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if served_id != want_id {
        return Err(Refusal::bridge(
            "BRIDGE-ID",
            format!("asked boudoir for `{want_id}` and was served `{served_id}`"),
        ));
    }
    let served_freeze = payload
        .get("sha256")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if served_freeze != want_freeze {
        return Err(Refusal::bridge(
            "BRIDGE-FREEZE",
            format!(
                "served freeze {served_freeze} does not match the pinned reviewed \
                 freeze {want_freeze}; refusing to bind drifted bytes"
            ),
        ));
    }
    if payload.get("provenance").is_none_or(Value::is_null) {
        return Err(Refusal::bridge(
            "BRIDGE-PROVENANCE",
            "the catalogue entry carries no provenance record".to_string(),
        ));
    }
    let document = payload
        .get("document")
        .filter(|d| d.is_object())
        .ok_or_else(|| {
            Refusal::bridge(
                "BRIDGE-FORMAT",
                "the served payload carries no document".to_string(),
            )
        })?;
    // Either revision of the format binds: the entry
    // and the document it serves must name the same
    // one. The embedded wizard document — the bytes
    // the loader verifies — names
    // `ble-device-profile/1` under both revisions.
    let served_format = payload
        .get("format")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if !matches!(
        served_format,
        "ble-device-profile/1" | "ble-device-profile/2"
    ) || document.get("format").and_then(Value::as_str) != Some(served_format)
    {
        return Err(Refusal::bridge(
            "BRIDGE-FORMAT",
            format!(
                "the entry is format `{served_format}`; this consumer binds \
                 ble-device-profile documents (revisions /1 and /2), with the \
                 entry and the document naming the same revision"
            ),
        ));
    }
    let kind = document
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if kind != "device-profile" {
        return Err(Refusal::bridge(
            "BRIDGE-KIND",
            format!(
                "entry `{want_id}` is kind `{kind}`; this consumer binds \
                 device-profile instances only"
            ),
        ));
    }
    let provenance = document
        .get("provenance")
        .filter(|p| p.is_object())
        .ok_or_else(|| {
            Refusal::bridge(
                "BRIDGE-PROVENANCE",
                "the profile document carries no manifest-grade provenance".to_string(),
            )
        })?;
    for field in ["source_workflow", "record", "date"] {
        if non_empty_str(provenance.get(field)).is_none() {
            return Err(Refusal::bridge(
                "BRIDGE-PROVENANCE",
                format!("the profile's provenance has no `{field}`"),
            ));
        }
    }
    let profile_freeze = document
        .get("profile_freeze_sha256")
        .and_then(Value::as_str)
        .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(|| {
            Refusal::bridge(
                "BRIDGE-FORMAT",
                "the document records no well-formed profile freeze".to_string(),
            )
        })?;
    let profile = document
        .get("profile")
        .filter(|p| p.is_object())
        .ok_or_else(|| {
            Refusal::bridge(
                "BRIDGE-FORMAT",
                "the document carries no profile body".to_string(),
            )
        })?;
    Ok(DeviceDoc {
        profile: profile.clone(),
        profile_freeze: profile_freeze.to_string(),
    })
}

/// The kind of a concrete anchor, from its shape: a session
/// fingerprint (`fp:...`) or a static address (six hex byte
/// pairs). Anything else is not an anchor the wizard
/// produces.
fn anchor_kind_of(anchor: &str) -> Option<&'static str> {
    if anchor.starts_with("fp:") && anchor.len() > 3 {
        return Some("session");
    }
    let parts: Vec<&str> = anchor.split(':').collect();
    if parts.len() == 6
        && parts
            .iter()
            .all(|p| p.len() == 2 && p.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return Some("static-address");
    }
    None
}

/// Complete the frozen wizard document with the operator's
/// anchor and verify it through the loader: the recorded
/// profile freeze must recompute over the completed bytes
/// (only the anchor the profile was frozen against does),
/// the loader's channel law must hold, and the profile must
/// be enrolable (at least one stop-verified channel). Pure:
/// the gate battery's planted controls exercise this
/// function directly.
fn complete_and_verify(doc: &DeviceDoc, anchor: &str) -> Result<BleProfile, Refusal> {
    let identity = doc
        .profile
        .get("identity")
        .and_then(Value::as_object)
        .ok_or_else(|| {
            Refusal::bridge(
                "BRIDGE-FORMAT",
                "the profile body carries no identity".to_string(),
            )
        })?;
    let want_kind = identity
        .get("anchor_kind")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let got_kind = anchor_kind_of(anchor).ok_or_else(|| {
        Refusal::bridge(
            "BRIDGE-ANCHOR",
            format!(
                "anchor `{anchor}` is neither a static address \
                 (AA:BB:CC:DD:EE:FF) nor a session fingerprint (fp:...)"
            ),
        )
    })?;
    if got_kind != want_kind {
        return Err(Refusal::bridge(
            "BRIDGE-ANCHOR",
            format!(
                "anchor `{anchor}` is a {got_kind} anchor; this profile's \
                 identity names `{want_kind}`"
            ),
        ));
    }
    let mut wizard = doc.profile.clone();
    let obj = wizard.as_object_mut().expect("profile body is an object");
    obj.insert(
        "identity".to_string(),
        json!({"anchor": anchor, "anchor_kind": want_kind}),
    );
    obj.insert(
        "freeze_sha256".to_string(),
        Value::String(doc.profile_freeze.clone()),
    );
    // The freeze check, stated here before the loader runs
    // it again: the completed bytes must hash to the
    // recorded profile freeze. A mismatch means the anchor
    // does not belong to this profile (or the class data
    // drifted) — either way, nothing binds.
    let recomputed = freeze_hash(&wizard);
    if recomputed != doc.profile_freeze {
        return Err(Refusal::bridge(
            "BRIDGE-FREEZE",
            format!(
                "the completed document hashes {recomputed}, not the recorded \
                 profile freeze {}; the supplied anchor does not complete \
                 this profile",
                doc.profile_freeze
            ),
        ));
    }
    let text = serde_json::to_string(&wizard).expect("a Value serialises");
    let profile = BleProfile::load(&text).map_err(|e| Refusal::new(e.code, e.message.clone()))?;
    profile
        .require_enrolable()
        .map_err(|e| Refusal::new(e.code, e.message.clone()))?;
    Ok(profile)
}

/// Build the binding record. Deterministic in its inputs,
/// so twin runs over the same catalogue and anchor print
/// identical bytes. The `binding` object is the verified
/// content an ache `[[ble.device]]` config entry carries:
/// the profile's identity, its freeze, and the concrete
/// anchor — the binding itself, which lives on ache's side.
fn build_report(id: &str, entry_freeze: &str, profile: &BleProfile) -> Value {
    let channels: Vec<Value> = profile
        .channels
        .iter()
        .map(|ch| {
            json!({
                "name": ch.name,
                "capability": ch.capability,
                // A derived channel is carried unmapped,
                // never offered — the provider's
                // discovery rule restated in the report,
                // so the binding record cannot launder
                // it into an executable channel.
                "offered": ch.offered() && ch.derived.is_none(),
                "derived": ch.derived.is_some(),
                "stop_via": ch.stop_via.as_ref().map(|via| via.kind.clone()),
            })
        })
        .collect();
    json!({
        "bridge": "ache-boudoir-bind",
        "version": env!("CARGO_PKG_VERSION"),
        "id": id,
        "freeze": entry_freeze,
        "kind": "device-profile",
        "profile_id": profile.profile_id,
        "profile_freeze": profile.freeze_sha256,
        "device_name": profile.device_name,
        "anchor_kind": profile.anchor_kind,
        "channels": channels,
        "enrolable": true,
        "binding": {
            "profile_id": profile.profile_id,
            "profile_freeze_sha256": profile.freeze_sha256,
            "anchor_kind": profile.anchor_kind,
            "anchor": profile.anchor,
        },
    })
}

struct Args {
    id: String,
    freeze: String,
    anchor: String,
    catalogue: Option<PathBuf>,
    boudoir_bin: PathBuf,
}

/// A sibling binary beside this one, else the bare name on
/// PATH.
fn sibling_or_path(name: &str) -> PathBuf {
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return candidate;
        }
    }
    PathBuf::from(name)
}

/// The value after the flag at `argv[i]`; advances `i`.
fn value_after(argv: &[String], i: &mut usize, flag: &str) -> Result<String, i32> {
    *i += 1;
    match argv.get(*i) {
        Some(value) => Ok(value.clone()),
        None => {
            eprintln!("ache-boudoir-bind: `{flag}` needs a value\n\n{USAGE}");
            Err(2)
        }
    }
}

fn parse_args() -> Result<Args, i32> {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let mut id: Option<String> = None;
    let mut freeze: Option<String> = None;
    let mut anchor: Option<String> = None;
    let mut catalogue: Option<PathBuf> = None;
    let mut boudoir_bin: Option<PathBuf> = None;
    let mut i = 0;
    while i < argv.len() {
        let flag = argv[i].as_str();
        match flag {
            "--id" => id = Some(value_after(&argv, &mut i, flag)?),
            "--freeze" => freeze = Some(value_after(&argv, &mut i, flag)?),
            "--anchor" => anchor = Some(value_after(&argv, &mut i, flag)?),
            "--catalogue" => catalogue = Some(PathBuf::from(value_after(&argv, &mut i, flag)?)),
            "--boudoir-bin" => {
                boudoir_bin = Some(PathBuf::from(value_after(&argv, &mut i, flag)?));
            }
            "--help" | "-h" => {
                println!("{USAGE}");
                return Err(0);
            }
            other => {
                eprintln!("ache-boudoir-bind: unknown argument `{other}`\n\n{USAGE}");
                return Err(2);
            }
        }
        i += 1;
    }
    let (Some(id), Some(freeze), Some(anchor)) = (id, freeze, anchor) else {
        eprintln!("ache-boudoir-bind: --id, --freeze and --anchor are required\n\n{USAGE}");
        return Err(2);
    };
    if freeze.len() != 64 || !freeze.bytes().all(|b| b.is_ascii_hexdigit()) {
        eprintln!("ache-boudoir-bind: --freeze must be a sha256 hex digest\n\n{USAGE}");
        return Err(2);
    }
    Ok(Args {
        id,
        freeze: freeze.to_ascii_lowercase(),
        anchor,
        catalogue,
        boudoir_bin: boudoir_bin.unwrap_or_else(|| sibling_or_path("boudoir")),
    })
}

fn run(args: &Args) -> Result<Value, Refusal> {
    // Fetch: boudoir serves, freeze-verified on its side.
    let mut boudoir_cmd = Command::new(&args.boudoir_bin);
    if let Some(catalogue) = &args.catalogue {
        boudoir_cmd.arg("--catalogue").arg(catalogue);
    }
    let mut boudoir = Session::spawn("boudoir", &mut boudoir_cmd)?;
    boudoir.open("catalogue_get")?;
    let payload = boudoir.tool_call("catalogue_get", json!({"id": args.id}))?;
    drop(boudoir);

    // Verify, then bind: the class document against the
    // pin, the completed document against the profile
    // freeze, through the loader.
    let doc = verify_payload(&payload, &args.id, &args.freeze)?;
    let profile = complete_and_verify(&doc, &args.anchor)?;
    Ok(build_report(&args.id, &args.freeze, &profile))
}

fn main() -> std::process::ExitCode {
    let args = match parse_args() {
        Ok(args) => args,
        Err(code) => return std::process::ExitCode::from(code as u8),
    };
    match run(&args) {
        Ok(report) => {
            println!("{report}");
            std::process::ExitCode::SUCCESS
        }
        Err(refusal) => {
            eprintln!("{}", refusal.to_json_line());
            std::process::ExitCode::from(1)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A boudoir-served payload for the enrolled UART
    /// profile, byte-shaped as `catalogue_get` serves it
    /// (the T5 enrolment; entry freeze as recorded in the
    /// catalogue manifest).
    const UART_PAYLOAD: &str = include_str!("ache-boudoir-bind.uart.json");
    const UART_ENTRY_FREEZE: &str =
        "eb807a5e6b4712d0988fef4739f09f934f1278a66ac2e09b71f947e6de6d549d";
    const UART_ANCHOR: &str = "C0:00:00:00:00:11";

    /// Wizard fixtures frozen by the reference enrolment
    /// wizard (the loader's known-answer set): the payload
    /// builder below splits one the way the T5 enrolment
    /// did — identity reduced to anchor_kind, the freeze
    /// moved to the envelope.
    const TWIN_WIZARD: &str = include_str!("../../ble-fixtures/twin-session.json");
    const NO_STOP_WIZARD: &str = include_str!("../../ble-fixtures/no-stop.json");

    /// A1 wizard fixtures (the T6 enrolment set): the
    /// combined-stop class and the derived-channel
    /// class, frozen by the same wizard.
    const COMBINED_WIZARD: &str =
        include_str!("../../tests/fixtures/ble/a1/achesimcombinedstop-59640403.json");
    const DERIVED_WIZARD: &str =
        include_str!("../../tests/fixtures/ble/a1/achesimmulti-eced48fe.json");

    fn payload_from_wizard(wizard_json: &str) -> (Value, String) {
        payload_from_wizard_rev(wizard_json, 1)
    }

    /// The same split under the format's revision
    /// (tranche T6): the envelope and the base
    /// reference name `ble-device-profile/2` and its
    /// structure; the embedded wizard document is
    /// unchanged.
    fn payload_from_wizard_rev(wizard_json: &str, rev: u8) -> (Value, String) {
        let wizard: Value = serde_json::from_str(wizard_json).expect("fixture parses");
        let format = if rev == 2 {
            "ble-device-profile/2"
        } else {
            "ble-device-profile/1"
        };
        let structure_id = if rev == 2 {
            "device-profile-structure-2"
        } else {
            "device-profile-structure"
        };
        let freeze = wizard["freeze_sha256"]
            .as_str()
            .expect("fixture is frozen")
            .to_string();
        let anchor = wizard["identity"]["anchor"]
            .as_str()
            .expect("fixture carries an anchor")
            .to_string();
        let mut profile = wizard.clone();
        let obj = profile.as_object_mut().expect("object");
        obj.remove("freeze_sha256");
        obj.insert(
            "identity".to_string(),
            json!({"anchor_kind": wizard["identity"]["anchor_kind"]}),
        );
        let payload = json!({
            "id": wizard["profile_id"],
            "family": "haptics",
            "format": format,
            "sha256": "0".repeat(64),
            "content_label": "nsfw",
            "provenance": {"source_workflow": "t", "record": "r", "date": "2026-12-03"},
            "document": {
                "format": format,
                "id": wizard["profile_id"],
                "version": 1,
                "provenance": {"source_workflow": "t", "record": "r", "date": "2026-12-03"},
                "base_template": {"format": format, "id": structure_id, "sha256": "0".repeat(64)},
                "kind": "device-profile",
                "device_name": wizard["device_name"],
                "profile": profile,
                "profile_freeze_sha256": freeze,
            },
        });
        (payload, anchor)
    }

    fn uart_payload() -> Value {
        serde_json::from_str(UART_PAYLOAD).expect("served payload parses")
    }

    #[test]
    fn meta_carries_the_modern_era() {
        let meta = meta();
        assert_eq!(
            meta["io.modelcontextprotocol/protocolVersion"],
            MODERN_VERSION
        );
        assert_eq!(
            meta["io.modelcontextprotocol/clientInfo"]["name"],
            "ache-boudoir-bind"
        );
    }

    #[test]
    fn bind_accepts_the_enrolled_uart_profile() {
        let doc = verify_payload(&uart_payload(), "achesimuart-5a47c423", UART_ENTRY_FREEZE)
            .expect("the enrolled shape verifies");
        let profile = complete_and_verify(&doc, UART_ANCHOR).expect("the true anchor binds");
        assert_eq!(profile.profile_id, "achesimuart-5a47c423");
        assert_eq!(profile.anchor_kind, "static-address");
        assert_eq!(profile.anchor, UART_ANCHOR);
        assert!(profile.enrolable());
        let ch = profile.channel("vibrate").expect("vibrate channel");
        assert_eq!(ch.encode_level(20).unwrap(), b"Vibrate:20;");
        assert_eq!(ch.encode_stop(), b"Vibrate:0;");
    }

    #[test]
    fn bind_accepts_a_session_profile() {
        let (payload, anchor) = payload_from_wizard(TWIN_WIZARD);
        let id = payload["id"].as_str().expect("id").to_string();
        let doc = verify_payload(&payload, &id, &"0".repeat(64)).expect("payload verifies");
        let profile = complete_and_verify(&doc, &anchor).expect("the session anchor binds");
        assert_eq!(profile.anchor_kind, "session");
        assert_eq!(profile.anchor, anchor);
    }

    #[test]
    fn bind_refuses_a_wrong_anchor_as_freeze_mismatch() {
        // CONTROL: an anchor that is not the one the
        // profile was frozen against cannot complete the
        // document — the recomputed freeze differs, and
        // the bind refuses by name before anything loads.
        let doc = verify_payload(&uart_payload(), "achesimuart-5a47c423", UART_ENTRY_FREEZE)
            .expect("the enrolled shape verifies");
        let refusal = complete_and_verify(&doc, "C0:00:00:00:00:12")
            .expect_err("a foreign anchor must refuse");
        assert_eq!(refusal.code, "BRIDGE-FREEZE");
    }

    #[test]
    fn bind_refuses_an_anchor_of_the_wrong_kind() {
        // CONTROL: a session fingerprint offered for a
        // static-address profile refuses by name — the
        // kind is class data, checked before the freeze.
        let doc = verify_payload(&uart_payload(), "achesimuart-5a47c423", UART_ENTRY_FREEZE)
            .expect("the enrolled shape verifies");
        let refusal = complete_and_verify(&doc, "fp:AcheSimTwin:0001")
            .expect_err("a wrong-kind anchor must refuse");
        assert_eq!(refusal.code, "BRIDGE-ANCHOR");
    }

    #[test]
    fn bind_refuses_a_malformed_anchor() {
        let doc = verify_payload(&uart_payload(), "achesimuart-5a47c423", UART_ENTRY_FREEZE)
            .expect("the enrolled shape verifies");
        let refusal =
            complete_and_verify(&doc, "not-an-anchor").expect_err("a malformed anchor must refuse");
        assert_eq!(refusal.code, "BRIDGE-ANCHOR");
    }

    #[test]
    fn bind_refuses_a_no_stop_profile_by_name() {
        // CONTROL: the wizard-frozen no-stop profile
        // completes and verifies — and then refuses
        // enrolment under the loader's own name, because
        // no channel's stop was ever verified.
        let (payload, anchor) = payload_from_wizard(NO_STOP_WIZARD);
        let id = payload["id"].as_str().expect("id").to_string();
        let doc = verify_payload(&payload, &id, &"0".repeat(64)).expect("payload verifies");
        let refusal = complete_and_verify(&doc, &anchor)
            .expect_err("a no-stop profile must refuse enrolment");
        assert_eq!(refusal.code, "enrolment_refused_no_verified_stop");
    }

    #[test]
    fn verify_refuses_freeze_drift_by_name() {
        let refusal = verify_payload(&uart_payload(), "achesimuart-5a47c423", &"0".repeat(64))
            .expect_err("a drifted pin must refuse");
        assert_eq!(refusal.code, "BRIDGE-FREEZE");
    }

    #[test]
    fn verify_refuses_an_unlanded_kind() {
        let mut payload = uart_payload();
        payload["document"]["kind"] = json!("character-profile");
        let refusal = verify_payload(&payload, "achesimuart-5a47c423", UART_ENTRY_FREEZE)
            .expect_err("a non-device-profile kind must refuse");
        assert_eq!(refusal.code, "BRIDGE-KIND");
    }

    #[test]
    fn verify_refuses_an_unprovenanced_document() {
        let mut payload = uart_payload();
        payload["document"]
            .as_object_mut()
            .unwrap()
            .remove("provenance");
        let refusal = verify_payload(&payload, "achesimuart-5a47c423", UART_ENTRY_FREEZE)
            .expect_err("an unprovenanced profile must refuse");
        assert_eq!(refusal.code, "BRIDGE-PROVENANCE");
    }

    #[test]
    fn tool_payload_surfaces_a_domain_refusal_verbatim() {
        let result = json!({
            "isError": true,
            "content": [{"type": "text", "text": "{\"error\":{\"code\":\"BDR-FREEZE\",\"message\":\"freeze mismatch\"}}"}],
        });
        let refusal = tool_payload(&result).expect_err("a domain refusal must surface");
        assert_eq!(refusal.code, "BDR-FREEZE");
        assert_eq!(refusal.message, "freeze mismatch");
    }

    #[test]
    fn bind_accepts_a_combined_stop_profile_under_the_revision() {
        // The combined-stop class binds end to end
        // under the revision envelope: completion
        // reconstructs the frozen bytes with the true
        // anchor, and the report names each channel's
        // combined stop as a combined stop.
        let (payload, anchor) = payload_from_wizard_rev(COMBINED_WIZARD, 2);
        assert_eq!(anchor, "C0:00:00:00:00:43");
        let id = payload["id"].as_str().expect("id").to_string();
        let doc = verify_payload(&payload, &id, &"0".repeat(64)).expect("payload verifies");
        let profile = complete_and_verify(&doc, &anchor).expect("the true anchor binds");
        assert!(profile.enrolable());
        for name in ["rotate", "vibrate"] {
            let ch = profile.channel(name).expect("channel carried");
            let via = ch.stop_via.as_ref().expect("combined stop recorded");
            assert_eq!(via.kind, "combined");
            assert_eq!(via.char_uuid, "0000a042-0000-1000-8000-00805f9b34fb");
            assert_eq!(via.bytes, vec![0u8]);
        }
        let report = build_report(&id, "entry-freeze", &profile);
        let channels = report["channels"].as_array().expect("channels");
        assert_eq!(channels.len(), 2);
        for ch in channels {
            assert_eq!(ch["stop_via"], json!("combined"), "{}", ch["name"]);
            assert_eq!(ch["offered"], json!(true), "{}", ch["name"]);
            assert_eq!(ch["derived"], json!(false), "{}", ch["name"]);
        }
    }

    #[test]
    fn bind_carries_a_derived_channel_unmapped_under_the_revision() {
        // The derived-channel class binds end to end —
        // and the derived channel stays what it is:
        // carried in the bound profile with its
        // derivation intact, reported unmapped, never
        // laundered into an executable channel (the
        // runtime refuses it at execution by name;
        // that gate is the provider's, exercised in
        // its own battery).
        let (payload, anchor) = payload_from_wizard_rev(DERIVED_WIZARD, 2);
        assert_eq!(anchor, "C0:00:00:00:00:45");
        let id = payload["id"].as_str().expect("id").to_string();
        let doc = verify_payload(&payload, &id, &"0".repeat(64)).expect("payload verifies");
        let profile = complete_and_verify(&doc, &anchor).expect("the true anchor binds");
        assert!(profile.enrolable());
        let oscillate = profile
            .channel("oscillate")
            .expect("derived channel carried");
        let derived = oscillate.derived.as_ref().expect("derivation intact");
        assert_eq!(derived.from_channel, "vibrate");
        let report = build_report(&id, "entry-freeze", &profile);
        let channels = report["channels"].as_array().expect("channels");
        let osc = channels
            .iter()
            .find(|c| c["name"] == json!("oscillate"))
            .expect("oscillate reported");
        assert_eq!(osc["derived"], json!(true));
        assert_eq!(osc["offered"], json!(false));
        let vib = channels
            .iter()
            .find(|c| c["name"] == json!("vibrate"))
            .expect("base reported");
        assert_eq!(vib["offered"], json!(true));
        assert_eq!(vib["derived"], json!(false));
    }

    #[test]
    fn bind_refuses_a_combined_stop_profile_with_an_altered_stop_char() {
        // CONTROL: the enrolled document's combined-stop
        // characteristic altered after the freeze — the
        // completion no longer reconstructs the frozen
        // bytes, and the bind refuses by name
        // (BRIDGE-FREEZE) before anything loads.
        let (mut payload, anchor) = payload_from_wizard_rev(COMBINED_WIZARD, 2);
        payload["document"]["profile"]["channels"][0]["stop"]["via"]["char_uuid"] =
            json!("0000a099-0000-1000-8000-00805f9b34fb");
        let id = payload["id"].as_str().expect("id").to_string();
        let doc = verify_payload(&payload, &id, &"0".repeat(64)).expect("payload verifies");
        let refusal = complete_and_verify(&doc, &anchor)
            .expect_err("an altered stop characteristic must refuse");
        assert_eq!(refusal.code, "BRIDGE-FREEZE");
    }

    #[test]
    fn report_is_byte_deterministic() {
        let doc = verify_payload(&uart_payload(), "achesimuart-5a47c423", UART_ENTRY_FREEZE)
            .expect("the enrolled shape verifies");
        let profile = complete_and_verify(&doc, UART_ANCHOR).expect("the true anchor binds");
        let a = build_report("achesimuart-5a47c423", UART_ENTRY_FREEZE, &profile).to_string();
        let b = build_report("achesimuart-5a47c423", UART_ENTRY_FREEZE, &profile).to_string();
        assert_eq!(a, b);
        assert!(a.contains("\"enrolable\":true"));
        assert!(a.contains("\"anchor\":\"C0:00:00:00:00:11\""));
    }
}
