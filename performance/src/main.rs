//! `ache-performance` — CLI satellite for the companion performance
//! surface (P3).
//!
//! Computes a clip's envelope **once** (the T1 conditioner, via
//! `ache-performance`'s `FanOut`) and writes both consumers'
//! artefacts from that one computation:
//!
//! ```text
//! ache-performance --wav clip.wav [--source riko-voice] \
//!     --mouth-out mouth.csv --rumble-out stream.jsonl
//! ```
//!
//! - `--mouth-out FILE` — the mouth-channel series: one
//!   `t_ms,value` row per envelope tick (the series the companion
//!   surface samples for its mouth channel).
//! - `--rumble-out FILE` — the `ache.rumble/v1` event stream for
//!   the same envelope, byte-identical to the T1 bridge's stream
//!   for the same WAV + source + rate (it is the conditioner's own
//!   renderer; the fan-out gate diffs the two).
//!
//! The printed summary names the clip duration and the bounded
//! timeout (duration + the handshake margin) the companion will
//! apply. This CLI is the inspectable/replayable surface; the
//! companion binary uses the same library in-process.

use std::io::Write;

use ache_performance::{FanOut, TIMEOUT_MARGIN_MS};

fn main() {
    let mut wav: Option<String> = None;
    let mut source = "riko-voice".to_string();
    let mut mouth_out: Option<String> = None;
    let mut rumble_out: Option<String> = None;
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        let mut take = |name: &str| {
            it.next()
                .ok_or_else(|| format!("missing value for {name}"))
        };
        let r: Result<(), String> = (|| {
            match arg.as_str() {
                "--wav" => wav = Some(take("--wav")?),
                "--source" => source = take("--source")?,
                "--mouth-out" => mouth_out = Some(take("--mouth-out")?),
                "--rumble-out" => rumble_out = Some(take("--rumble-out")?),
                "--help" | "-h" => {
                    println!(
                        "usage: ache-performance --wav CLIP.wav [--source ID] --mouth-out FILE --rumble-out FILE"
                    );
                    std::process::exit(0);
                }
                other => return Err(format!("unknown argument {other:?}")),
            }
            Ok(())
        })();
        if let Err(e) = r {
            eprintln!("ache-performance: {e}");
            std::process::exit(2);
        }
    }
    let (Some(wav), Some(mouth_out), Some(rumble_out)) = (wav, mouth_out, rumble_out) else {
        eprintln!("ache-performance: --wav, --mouth-out and --rumble-out are required");
        std::process::exit(2);
    };
    let bytes = match std::fs::read(&wav) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("ache-performance: cannot read {wav}: {e}");
            std::process::exit(2);
        }
    };
    let fan = match FanOut::from_wav(&bytes, &source) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("ache-performance: {e}");
            std::process::exit(2);
        }
    };
    let mut mouth_csv = String::from("t_ms,value\n");
    for (tick, v) in fan.mouth.iter().enumerate() {
        let t_ms = (tick as f64 * 1000.0 / f64::from(fan.rate_hz)).round() as u64;
        mouth_csv.push_str(&format!("{t_ms},{v:.6}\n"));
    }
    for (path, body) in [(&mouth_out, &mouth_csv), (&rumble_out, &fan.rumble_stream)] {
        if let Err(e) = std::fs::File::create(path).and_then(|mut f| f.write_all(body.as_bytes())) {
            eprintln!("ache-performance: cannot write {path}: {e}");
            std::process::exit(2);
        }
    }
    println!(
        "duration_ms={} timeout_bound_ms={} ticks={} rate_hz={}",
        fan.duration_ms,
        fan.duration_ms + TIMEOUT_MARGIN_MS,
        fan.mouth.len(),
        fan.rate_hz
    );
}
