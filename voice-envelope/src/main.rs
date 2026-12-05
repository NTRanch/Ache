//! `ache-voice-envelope` — CLI satellite bridge (P1).
//!
//! Reads a TTS WAV, computes the speech-amplitude envelope
//! pre-playback (sample-exact against the audio the user hears),
//! and streams it as a pre-registered `ache.rumble/v1` source.
//!
//! Surfaces (dual-usability: code-exact and by-hand):
//!
//! ```text
//! ache-voice-envelope --wav clip.wav --source riko-voice \
//!     [--rate 120] (--out stream.jsonl | --socket /run/user/1000/ache-rumble.sock)
//! ```
//!
//! - `--out FILE` writes the whole event stream to a file
//!   (inspectable, diffable, replayable; `-` = stdout).
//! - `--socket PATH` connects to ache's live rumble socket and
//!   streams in real time at the stream rate, then disconnects —
//!   silence after the clip is ache's law (500 ms decay), not the
//!   bridge's; the bridge sends no trailing zeros.
//!
//! Gain and ceiling are NOT bridge options: they live in ache's
//! config (the `[[rumble.source]]` entry), per the design of
//! record. The bridge's only law of its own is the T0 rate floor:
//! `--rate` below 60 Hz is refused by name (`rate_below_floor`).

use std::io::Write;
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

use ache_voice_envelope::{envelope, read_wav, render_stream, DEFAULT_RATE_HZ};

struct Args {
    wav: String,
    source: String,
    rate: u32,
    out: Option<String>,
    socket: Option<String>,
}

fn parse_args() -> Result<Args, String> {
    let mut args = Args {
        wav: String::new(),
        source: "riko-voice".to_string(),
        rate: DEFAULT_RATE_HZ,
        out: None,
        socket: None,
    };
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        let mut take = |name: &str| {
            it.next()
                .ok_or_else(|| format!("missing value for {name}"))
        };
        match arg.as_str() {
            "--wav" => args.wav = take("--wav")?,
            "--source" => args.source = take("--source")?,
            "--rate" => {
                args.rate = take("--rate")?
                    .parse()
                    .map_err(|_| "invalid --rate".to_string())?
            }
            "--out" => args.out = Some(take("--out")?),
            "--socket" => args.socket = Some(take("--socket")?),
            "--help" | "-h" => {
                println!(
                    "usage: ache-voice-envelope --wav CLIP.wav --source ID [--rate 120] (--out FILE | --socket PATH)"
                );
                std::process::exit(0);
            }
            other => return Err(format!("unknown argument {other:?}")),
        }
    }
    if args.wav.is_empty() {
        return Err("--wav is required".to_string());
    }
    if args.out.is_none() == args.socket.is_none() {
        return Err("exactly one of --out / --socket is required".to_string());
    }
    if args.source.is_empty() || args.source.len() > 64 {
        return Err("source id must be 1..=64 bytes".to_string());
    }
    Ok(args)
}

fn run() -> Result<(), String> {
    let args = parse_args()?;
    let bytes = std::fs::read(&args.wav).map_err(|e| format!("io_error: {e}"))?;
    let wav = read_wav(&bytes).map_err(|e| e.to_string())?;
    let env = envelope(&wav.samples, wav.sample_rate, args.rate).map_err(|e| e.to_string())?;
    let stream = render_stream(&args.source, &env, args.rate);
    if let Some(out) = &args.out {
        if out == "-" {
            print!("{stream}");
        } else {
            std::fs::write(out, &stream).map_err(|e| format!("io_error: {e}"))?;
        }
        return Ok(());
    }
    let socket = args.socket.as_deref().unwrap();
    let mut conn = UnixStream::connect(socket).map_err(|e| format!("io_error: {e}"))?;
    // Real-time pacing on the stream clock: tick i is sent at
    // i · dt. The envelope was computed pre-playback from the same
    // WAV the user hears, so the stream stays sample-aligned with
    // playback started at connect time.
    let start = Instant::now();
    let dt = Duration::from_secs_f64(1.0 / f64::from(args.rate));
    for (i, line) in stream.lines().enumerate() {
        let at = start + dt * (i as u32);
        let now = Instant::now();
        if at > now {
            std::thread::sleep(at - now);
        }
        conn.write_all(line.as_bytes())
            .and_then(|()| conn.write_all(b"\n"))
            .map_err(|e| format!("io_error: {e}"))?;
    }
    // End of clip: disconnect. Silence-decay is ache's law.
    drop(conn);
    Ok(())
}

fn main() {
    if let Err(error) = run() {
        eprintln!("ache-voice-envelope: {error}");
        std::process::exit(2);
    }
}
