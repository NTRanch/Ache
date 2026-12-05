//! `ache-dialogue-source` — CLI satellite (P2).
//!
//! Reads a script of conversational turn-loop moments and emits
//! `ache.game/v1` events as one pre-registered source.
//!
//! ```text
//! ache-dialogue-source --script moments.jsonl --source lana-dialogue \
//!     (--out stream.jsonl | --socket /run/user/1000/ache-game.sock)
//! ```
//!
//! - `--out FILE` renders the whole event stream to a file
//!   (inspectable, diffable, replayable; `-` = stdout). `t_ms` is
//!   each moment's scripted `at_ms`.
//! - `--socket PATH` connects to ache's live game socket and runs
//!   the script in real time: moments fire at their `at_ms` on the
//!   stream clock, and the held stage channel is refreshed every
//!   250 ms (inside ache's 500 ms silence window) so the stage
//!   holds for exactly as long as this source is running. When the
//!   script ends the satellite disconnects — silence decay after
//!   that is ache's law, not the satellite's; it sends no zeros.
//!
//! Gain and ceiling are NOT satellite options: they live in ache's
//! config (the `[[game.source]]` entry). Stage state lives here:
//! the script's stage transitions move the character, and every
//! event carries the current stage's level — nothing else.

use std::io::Write;
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

use ache_dialogue_source::{
    parse_script, render_stream, DialogueSource, ScriptedMoment, DEFAULT_SOURCE, REFRESH_MS,
};

struct Args {
    script: String,
    source: String,
    out: Option<String>,
    socket: Option<String>,
}

fn parse_args() -> Result<Args, String> {
    let mut args = Args {
        script: String::new(),
        source: DEFAULT_SOURCE.to_string(),
        out: None,
        socket: None,
    };
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        let mut take = |name: &str| it.next().ok_or_else(|| format!("missing value for {name}"));
        match arg.as_str() {
            "--script" => args.script = take("--script")?,
            "--source" => args.source = take("--source")?,
            "--out" => args.out = Some(take("--out")?),
            "--socket" => args.socket = Some(take("--socket")?),
            "--help" | "-h" => {
                println!(
                    "usage: ache-dialogue-source --script MOMENTS.jsonl --source ID (--out FILE | --socket PATH)"
                );
                std::process::exit(0);
            }
            other => return Err(format!("unknown argument {other:?}")),
        }
    }
    if args.script.is_empty() {
        return Err("--script is required".to_string());
    }
    if args.out.is_none() == args.socket.is_none() {
        return Err("exactly one of --out / --socket is required".to_string());
    }
    if args.source.is_empty() || args.source.len() > 64 {
        return Err("source id must be 1..=64 bytes".to_string());
    }
    Ok(args)
}

fn run_socket(socket: &str, source: &str, moments: &[ScriptedMoment]) -> Result<(), String> {
    let mut conn = UnixStream::connect(socket).map_err(|e| format!("io_error: {e}"))?;
    let mut dialogue = DialogueSource::new(source);
    let start = Instant::now();
    let mut last_t_ms: Option<u64> = None;
    let mut next_moment = 0usize;
    let mut next_refresh = Duration::ZERO;
    let end_at = Duration::from_millis(moments.last().unwrap().at_ms) + Duration::from_millis(REFRESH_MS);
    loop {
        let elapsed = start.elapsed();
        if elapsed >= end_at && next_moment >= moments.len() {
            break;
        }
        // Fire every moment whose time has come.
        while next_moment < moments.len()
            && Duration::from_millis(moments[next_moment].at_ms) <= elapsed
        {
            let m = moments[next_moment];
            next_moment += 1;
            for line in dialogue.apply(m.moment, wire_t_ms(start, &mut last_t_ms)) {
                conn.write_all(line.as_bytes())
                    .and_then(|()| conn.write_all(b"\n"))
                    .map_err(|e| format!("io_error: {e}"))?;
            }
        }
        // Refresh the held stage channel inside the silence window.
        if elapsed >= next_refresh {
            next_refresh = elapsed + Duration::from_millis(REFRESH_MS);
            let t = wire_t_ms(start, &mut last_t_ms);
            let line = dialogue.stage_set_line(t);
            conn.write_all(line.as_bytes())
                .and_then(|()| conn.write_all(b"\n"))
                .map_err(|e| format!("io_error: {e}"))?;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    // End of script: disconnect. Silence-decay is ache's law.
    drop(conn);
    Ok(())
}

/// The next wire `t_ms`: elapsed wall time, strictly increasing.
fn wire_t_ms(start: Instant, last: &mut Option<u64>) -> u64 {
    let elapsed = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
    let t = match last {
        Some(prev) if elapsed <= *prev => *prev + 1,
        _ => elapsed,
    };
    *last = Some(t);
    t
}

fn run() -> Result<(), String> {
    let args = parse_args()?;
    let text = std::fs::read_to_string(&args.script).map_err(|e| format!("io_error: {e}"))?;
    let moments = parse_script(&text).map_err(|e| e.to_string())?;
    if let Some(out) = &args.out {
        let stream = render_stream(&args.source, &moments);
        if out == "-" {
            print!("{stream}");
        } else {
            std::fs::write(out, &stream).map_err(|e| format!("io_error: {e}"))?;
        }
        return Ok(());
    }
    run_socket(args.socket.as_deref().unwrap(), &args.source, &moments)
}

fn main() {
    if let Err(error) = run() {
        eprintln!("ache-dialogue-source: {error}");
        std::process::exit(2);
    }
}
