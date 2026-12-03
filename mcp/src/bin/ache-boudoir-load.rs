//! ache-boudoir-load — the boudoir → ache loader bridge
//! (openble-ache alignment tranche G5).
//!
//! Client-side tooling, not part of either server. It fetches
//! one enrolled `haptic-template/1` character-profile from a
//! boudoir catalogue — a freeze-verified read through
//! boudoir's own `catalogue_get` (boudoir's store refuses
//! `BDR-FREEZE` when the stored bytes have drifted from the
//! manifest) — checks the served freeze against the caller's
//! pinned, reviewed freeze, and presents every pattern in
//! the profile verbatim to a stock ache server's
//! `ache_program_load` (kind `pattern`). Loading validates
//! and hashes inside ache and causes no output; the ache
//! session runs under ache's default config, disarmed, and
//! ends when this tool exits. Nothing persists.
//!
//! The freeze hash is the hand-off identity end to end:
//! what was reviewed in boudoir is byte-identical to what
//! ache loaded, or the load refuses by name —
//!
//! - a boudoir or ache refusal is surfaced verbatim, with
//!   its own code (`BDR-*`, or ache's error code);
//! - `BRIDGE-FREEZE` — the served freeze differs from the
//!   pinned freeze (review drift);
//! - `BRIDGE-ID` — the served payload names another entry;
//! - `BRIDGE-PROVENANCE` — the profile carries no
//!   manifest-grade provenance, or no canon source
//!   (canon-or-nothing travels with the profile);
//! - `BRIDGE-KIND` / `BRIDGE-FORMAT` — the entry is not a
//!   `haptic-template/1` character-profile (game-profile
//!   and scene-composition loads land with their own
//!   tranches, G3 and later);
//! - `BRIDGE-PEER` / `BRIDGE-ERA` / `BRIDGE-TRANSPORT` —
//!   the server at the other end is not the expected
//!   modern-era estate server, or the session broke.
//!
//! Usage:
//!
//! ```text
//! ache-boudoir-load --id <entry-id> --freeze <sha256>
//!     [--catalogue <dir>] [--boudoir-bin <path>]
//!     [--ache-bin <path>]
//! ```
//!
//! On success, one JSON load report is printed to stdout;
//! its per-pattern ache content hashes are the receipt
//! (they equal the hashes ache computes for the same
//! patterns loaded from ache's own `examples/characters/`).
//! A refusal prints one JSON `{"error": {"code", "message"}}`
//! line to stderr. Exit codes: 0 loaded; 1 a named refusal;
//! 2 usage.

#![forbid(unsafe_code)]

use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::Duration;

use serde_json::{Value, json};

/// The one protocol version both estate servers speak.
const MODERN_VERSION: &str = "2026-07-28";
/// Bound on waiting for one server response.
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(60);

const USAGE: &str = "\
ache-boudoir-load — load a boudoir-enrolled character profile into ache

USAGE:
    ache-boudoir-load --id <entry-id> --freeze <sha256> [options]

ARGUMENTS:
    --id <entry-id>          Enrolled haptic-template/1 character-profile
                             id in the boudoir catalogue. REQUIRED.
    --freeze <sha256>        The reviewed freeze hash of that entry; the
                             load refuses (BRIDGE-FREEZE) if boudoir
                             serves any other bytes. REQUIRED.
    --catalogue <dir>        Boudoir catalogue directory, passed to the
                             boudoir server. Default: boudoir's own
                             resolution order.
    --boudoir-bin <path>     The boudoir server binary. Default: a
                             `boudoir` beside this binary, else PATH.
    --ache-bin <path>        The ache server binary. Default: an `ache`
                             beside this binary, else PATH.

Exit codes: 0 loaded (JSON report on stdout); 1 a named refusal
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
            "name": "ache-boudoir-load",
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

/// A verified character-profile: the fields the load needs,
/// checked against the caller's pin.
#[derive(Debug)]
struct Profile {
    character: String,
    patterns: Vec<Value>,
}

fn non_empty_str(value: Option<&Value>) -> Option<&str> {
    value
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
}

/// Check a `catalogue_get` payload against the pin and the
/// character-profile law. Pure: the gate battery's planted
/// controls exercise this function directly.
fn verify_payload(payload: &Value, want_id: &str, want_freeze: &str) -> Result<Profile, Refusal> {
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
                 freeze {want_freeze}; refusing to load drifted bytes"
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
    if document.get("format").and_then(Value::as_str) != Some("haptic-template/1")
        || payload.get("format").and_then(Value::as_str) != Some("haptic-template/1")
    {
        return Err(Refusal::bridge(
            "BRIDGE-FORMAT",
            "the entry is not a haptic-template/1 document".to_string(),
        ));
    }
    let kind = document
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if kind != "character-profile" {
        return Err(Refusal::bridge(
            "BRIDGE-KIND",
            format!(
                "entry `{want_id}` is kind `{kind}`; this bridge loads \
                 character-profile instances only (other kinds land with \
                 their own tranches)"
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
    if non_empty_str(document.get("canon_source")).is_none() {
        return Err(Refusal::bridge(
            "BRIDGE-PROVENANCE",
            "the profile carries no canon_source (canon or nothing)".to_string(),
        ));
    }
    let character = non_empty_str(document.get("character")).ok_or_else(|| {
        Refusal::bridge(
            "BRIDGE-FORMAT",
            "the profile names no character".to_string(),
        )
    })?;
    let patterns = document
        .get("patterns")
        .and_then(Value::as_array)
        .filter(|p| !p.is_empty())
        .ok_or_else(|| {
            Refusal::bridge(
                "BRIDGE-FORMAT",
                "the profile carries no patterns".to_string(),
            )
        })?;
    for (index, pattern) in patterns.iter().enumerate() {
        if pattern.get("format").and_then(Value::as_str) != Some("ache.pattern/v1") {
            return Err(Refusal::bridge(
                "BRIDGE-FORMAT",
                format!("pattern {index} of the profile is not an ache.pattern/v1 spec"),
            ));
        }
    }
    Ok(Profile {
        character: character.to_string(),
        patterns: patterns.clone(),
    })
}

/// Build the load report. Deterministic in its inputs, so
/// twin runs over the same catalogue print identical bytes.
fn build_report(id: &str, freeze: &str, character: &str, receipts: &[Value]) -> Value {
    json!({
        "bridge": "ache-boudoir-load",
        "version": env!("CARGO_PKG_VERSION"),
        "id": id,
        "freeze": freeze,
        "character": character,
        "kind": "character-profile",
        "patterns": receipts,
        "loaded": receipts.len(),
    })
}

struct Args {
    id: String,
    freeze: String,
    catalogue: Option<PathBuf>,
    boudoir_bin: PathBuf,
    ache_bin: PathBuf,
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
            eprintln!("ache-boudoir-load: `{flag}` needs a value\n\n{USAGE}");
            Err(2)
        }
    }
}

fn parse_args() -> Result<Args, i32> {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let mut id: Option<String> = None;
    let mut freeze: Option<String> = None;
    let mut catalogue: Option<PathBuf> = None;
    let mut boudoir_bin: Option<PathBuf> = None;
    let mut ache_bin: Option<PathBuf> = None;
    let mut i = 0;
    while i < argv.len() {
        let flag = argv[i].as_str();
        match flag {
            "--id" => id = Some(value_after(&argv, &mut i, flag)?),
            "--freeze" => freeze = Some(value_after(&argv, &mut i, flag)?),
            "--catalogue" => catalogue = Some(PathBuf::from(value_after(&argv, &mut i, flag)?)),
            "--boudoir-bin" => {
                boudoir_bin = Some(PathBuf::from(value_after(&argv, &mut i, flag)?));
            }
            "--ache-bin" => ache_bin = Some(PathBuf::from(value_after(&argv, &mut i, flag)?)),
            "--help" | "-h" => {
                println!("{USAGE}");
                return Err(0);
            }
            other => {
                eprintln!("ache-boudoir-load: unknown argument `{other}`\n\n{USAGE}");
                return Err(2);
            }
        }
        i += 1;
    }
    let (Some(id), Some(freeze)) = (id, freeze) else {
        eprintln!("ache-boudoir-load: --id and --freeze are required\n\n{USAGE}");
        return Err(2);
    };
    if freeze.len() != 64 || !freeze.bytes().all(|b| b.is_ascii_hexdigit()) {
        eprintln!("ache-boudoir-load: --freeze must be a sha256 hex digest\n\n{USAGE}");
        return Err(2);
    }
    Ok(Args {
        id,
        freeze: freeze.to_ascii_lowercase(),
        catalogue,
        boudoir_bin: boudoir_bin.unwrap_or_else(|| sibling_or_path("boudoir")),
        ache_bin: ache_bin.unwrap_or_else(|| sibling_or_path("ache")),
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
    let profile = verify_payload(&payload, &args.id, &args.freeze)?;

    // Load: a stock ache, default config (disarmed; loading
    // causes no output), one `ache_program_load` per pattern,
    // the enrolled spec presented verbatim.
    let mut ache_cmd = Command::new(&args.ache_bin);
    ache_cmd.env_remove("ACHE_MCP_CONFIG");
    let mut ache = Session::spawn("ache", &mut ache_cmd)?;
    ache.open("ache_program_load")?;
    let mut receipts: Vec<Value> = Vec::with_capacity(profile.patterns.len());
    for pattern in &profile.patterns {
        let pattern_id = pattern
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("(unnamed)");
        let loaded = ache
            .tool_call(
                "ache_program_load",
                json!({"kind": "pattern", "spec": pattern}),
            )
            .map_err(|mut refusal| {
                refusal.message = format!("pattern `{pattern_id}`: {}", refusal.message);
                refusal
            })?;
        if loaded.get("kind").and_then(Value::as_str) != Some("pattern")
            || loaded.get("id").and_then(Value::as_str) != Some(pattern_id)
        {
            return Err(Refusal::bridge(
                "BRIDGE-LOAD",
                format!("ache's load receipt for pattern `{pattern_id}` does not name it"),
            ));
        }
        receipts.push(json!({
            "id": loaded.get("id").cloned().unwrap_or(Value::Null),
            "hash": loaded.get("hash").cloned().unwrap_or(Value::Null),
            "function": loaded.get("function").cloned().unwrap_or(Value::Null),
            "total_ms": loaded.get("total_ms").cloned().unwrap_or(Value::Null),
        }));
    }
    drop(ache);
    Ok(build_report(
        &args.id,
        &args.freeze,
        &profile.character,
        &receipts,
    ))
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

    fn enrolled_payload() -> Value {
        json!({
            "id": "prima-haptic-profile",
            "family": "haptics",
            "format": "haptic-template/1",
            "sha256": "b0c883a4aadc54f31b5ebe870bdd868af70798a4638edbf0936ebc19652ce179",
            "content_label": "nsfw-pure",
            "provenance": {"source_workflow": "g2", "record": "G2-RECORD.md", "date": "2026-12-03"},
            "document": {
                "format": "haptic-template/1",
                "id": "prima-haptic-profile",
                "version": 1,
                "provenance": {"source_workflow": "g2", "record": "G2-RECORD.md", "date": "2026-12-03"},
                "base_template": {"id": "haptic-structure", "format": "haptic-template/1", "sha256": "6e78da94"},
                "kind": "character-profile",
                "character": "Prima",
                "canon_source": "Kama PROFILES §11",
                "device_classes": ["Vibrate"],
                "patterns": [
                    {"format": "ache.pattern/v1", "id": "prima-roll-call", "function": "Vibrate",
                     "provenance": {"source": "s", "title": "t", "creator": "c"},
                     "sections": [{"blocks": [{"kind": "sine", "top": 40, "bottom": 10, "duration_ms": 4000}]}], "loop": "once"}
                ],
            },
        })
    }

    const FREEZE: &str = "b0c883a4aadc54f31b5ebe870bdd868af70798a4638edbf0936ebc19652ce179";

    #[test]
    fn meta_carries_the_modern_era() {
        let meta = meta();
        assert_eq!(
            meta["io.modelcontextprotocol/protocolVersion"],
            MODERN_VERSION
        );
        assert_eq!(
            meta["io.modelcontextprotocol/clientInfo"]["name"],
            "ache-boudoir-load"
        );
    }

    #[test]
    fn verify_accepts_the_enrolled_shape() {
        let profile = verify_payload(&enrolled_payload(), "prima-haptic-profile", FREEZE)
            .expect("the enrolled shape verifies");
        assert_eq!(profile.character, "Prima");
        assert_eq!(profile.patterns.len(), 1);
        assert_eq!(profile.patterns[0]["id"], "prima-roll-call");
    }

    #[test]
    fn verify_refuses_freeze_drift_by_name() {
        let refusal = verify_payload(&enrolled_payload(), "prima-haptic-profile", &"0".repeat(64))
            .expect_err("a drifted pin must refuse");
        assert_eq!(refusal.code, "BRIDGE-FREEZE");
    }

    #[test]
    fn verify_refuses_a_missing_canon_source() {
        let mut payload = enrolled_payload();
        payload["document"]
            .as_object_mut()
            .unwrap()
            .remove("canon_source");
        let refusal = verify_payload(&payload, "prima-haptic-profile", FREEZE)
            .expect_err("canon-or-nothing must refuse");
        assert_eq!(refusal.code, "BRIDGE-PROVENANCE");
    }

    #[test]
    fn verify_refuses_an_unprovenanced_document() {
        let mut payload = enrolled_payload();
        payload["document"]
            .as_object_mut()
            .unwrap()
            .remove("provenance");
        let refusal = verify_payload(&payload, "prima-haptic-profile", FREEZE)
            .expect_err("an unprovenanced profile must refuse");
        assert_eq!(refusal.code, "BRIDGE-PROVENANCE");
    }

    #[test]
    fn verify_refuses_an_unlanded_kind() {
        let mut payload = enrolled_payload();
        payload["document"]["kind"] = json!("game-profile");
        let refusal = verify_payload(&payload, "prima-haptic-profile", FREEZE)
            .expect_err("game-profile loads land with G3, not here");
        assert_eq!(refusal.code, "BRIDGE-KIND");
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
    fn report_is_byte_deterministic() {
        let receipts =
            vec![json!({"id": "p", "hash": "h", "function": "Vibrate", "total_ms": 4000})];
        let a = build_report("prima-haptic-profile", FREEZE, "Prima", &receipts).to_string();
        let b = build_report("prima-haptic-profile", FREEZE, "Prima", &receipts).to_string();
        assert_eq!(a, b);
        assert!(a.contains("\"loaded\":1"));
    }
}
