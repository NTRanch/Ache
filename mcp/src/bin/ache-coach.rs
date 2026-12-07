//! `ache-coach` — the operator surface of the coach session
//! generator (`ache.coach/v1`, `mcp/src/coach.rs`).
//!
//! Client-side tooling, not part of the server. It analyses a
//! local WAV file into a beat grid, and turns a coach request into
//! a bundle of frozen program specs (patterns, depth specs, one
//! session) plus a breathing cue track. It produces specs, never
//! output: the bundle's `loads` are presented to a stock ache
//! server's `ache_program_load` in order by whatever the operator
//! uses for that, and everything a run later emits passes the
//! server's `decide()` gate as usual. This tool arms nothing,
//! connects to nothing, and starts no server.
//!
//! ```text
//! ache-coach analyse <file.wav>
//! ache-coach generate <request.json> [--out <bundle.json>]
//! ```
//!
//! A generate request is an `ache.coach/v1` JSON object. As a
//! bin-level convenience it may name `"audio_wav": "<path>"`
//! instead of `"beats_ms"`: the file is analysed and the grid is
//! filled in before generation (naming both is refused). The
//! `audio_wav` field is this tool's, not part of `ache.coach/v1`.
//!
//! On success the result JSON prints to stdout (or the `--out`
//! file). A refusal prints one JSON `{"error": {"code", "class",
//! "message"}}` line to stderr. Exit codes: 0 done; 1 a named
//! refusal; 2 usage.

use std::process::ExitCode;

use ache::coach::{ANALYSIS_FORMAT, CoachError, analyse_wav, generate};
use serde_json::{Value, json};

const USAGE: &str = "usage: ache-coach analyse <file.wav>\n       ache-coach generate <request.json> [--out <bundle.json>]";

fn refuse(error: CoachError) -> ExitCode {
    eprintln!(
        "{}",
        json!({"error": {"code": error.code, "class": error.class, "message": error.message}})
    );
    ExitCode::from(1)
}

fn usage() -> ExitCode {
    eprintln!("{USAGE}");
    ExitCode::from(2)
}

fn read_file(path: &str) -> Result<Vec<u8>, CoachError> {
    std::fs::read(path).map_err(|e| CoachError {
        code: "request_invalid".to_string(),
        class: "request".to_string(),
        message: format!("cannot read {path}: {e}"),
    })
}

fn analyse_command(path: &str) -> Result<Value, CoachError> {
    let bytes = read_file(path)?;
    let analysis = analyse_wav(&bytes)?;
    Ok(json!({
        "format": ANALYSIS_FORMAT,
        "beats_ms": analysis.beats_ms,
        "duration_ms": analysis.duration_ms,
        "sample_rate": analysis.sample_rate,
    }))
}

fn generate_command(request_path: &str) -> Result<Value, CoachError> {
    let bytes = read_file(request_path)?;
    let mut request: Value = serde_json::from_slice(&bytes).map_err(|e| CoachError {
        code: "request_invalid".to_string(),
        class: "request".to_string(),
        message: format!("{request_path} is not a JSON document: {e}"),
    })?;
    if let Some(audio) = request.get("audio_wav").cloned() {
        let Some(path) = audio.as_str() else {
            return Err(CoachError {
                code: "request_invalid".to_string(),
                class: "request".to_string(),
                message: "audio_wav must be a file path string".to_string(),
            });
        };
        if request.get("beats_ms").is_some() {
            return Err(CoachError {
                code: "request_invalid".to_string(),
                class: "request".to_string(),
                message: "name either beats_ms or audio_wav, not both".to_string(),
            });
        }
        let analysis = analyse_wav(&read_file(path)?)?;
        let object = request.as_object_mut().expect("a request is an object");
        object.remove("audio_wav");
        object.insert("beats_ms".to_string(), json!(analysis.beats_ms));
    }
    generate(&request)
}

fn emit(value: &Value, out: Option<&str>) -> Result<(), CoachError> {
    let text = serde_json::to_string_pretty(value).expect("a JSON value serializes");
    match out {
        Some(path) => std::fs::write(path, format!("{text}\n")).map_err(|e| CoachError {
            code: "request_invalid".to_string(),
            class: "request".to_string(),
            message: format!("cannot write {path}: {e}"),
        }),
        None => {
            println!("{text}");
            Ok(())
        }
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {
        Some("analyse") if args.len() == 2 => analyse_command(&args[1]).and_then(|v| emit(&v, None)),
        Some("generate") if args.len() == 2 => {
            generate_command(&args[1]).and_then(|v| emit(&v, None))
        }
        Some("generate") if args.len() == 4 && args[2] == "--out" => {
            generate_command(&args[1]).and_then(|v| emit(&v, Some(&args[3])))
        }
        _ => return usage(),
    };
    match result {
        Ok(()) => ExitCode::from(0),
        Err(error) => refuse(error),
    }
}
