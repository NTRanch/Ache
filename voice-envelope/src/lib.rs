//! Voice-envelope conditioner for `ache.rumble/v1` (P1).
//!
//! Mechanism adapted from Project Riko (rayenfeng/riko_project, MIT,
//! © 2025 Rayen Feng), credited as the *behaviour specification*: a
//! windowed-RMS speech level, an auto-normalizing decaying peak
//! tracker, and exponential smoothing produce one continuous 0..=1
//! envelope channel. This implementation is estate-authored Rust,
//! written against the T0 behaviour census
//! (`riko-ache-adaptation-20261205/T0-REPORT.md`), not translated
//! from Riko's source.
//!
//! Per-second restatement (T0 §5, binding): the original constants
//! are per-frame at a 60 fps reference, so at a stream tick of `dt`
//! seconds they are evaluated as
//!
//! - peak decay: `decay(dt) = 0.995^(60·dt)`  (τ = 3.325 s)
//! - smoothing:  `alpha(dt) = 1 − 0.5^(60·dt)` (τ = 24.0 ms)
//! - analysis window: a fixed **duration** of 42.67 ms
//!   (2048 samples at 48 kHz), carried unchanged across rates —
//!   the window is *not* the tick's own block (T0 restatement A
//!   fails at every rate).
//!
//! T0's restatement passes at dt = 1/120 s and 1/60 s and fails at
//! 1/30 s and slower, so this bridge refuses to stream below
//! [`MIN_RATE_HZ`]. The stream rate is the bridge's own choice; it
//! is not the ache session tick (100..=1000 ms), which only governs
//! emission inside the server. The rumble ingest path accepts
//! events at any rate (its only rate refusal, `tick_too_fast`,
//! binds the server's tick, not source ingest — verified against
//! `mcp/src/rumble.rs` at ache main 2e3cd27e).
//!
//! The conditioner is pure: same WAV + same stream rate →
//! byte-identical event stream.

/// Lowest stream rate the T0 restatement passes at. Enforced.
pub const MIN_RATE_HZ: u32 = 60;
/// Default stream rate: 120 Hz, the other T0-passing rate, chosen
/// for headroom inside ache's 500 ms silence-decay law.
pub const DEFAULT_RATE_HZ: u32 = 120;
/// Analysis-window duration, milliseconds (2048 samples @ 48 kHz).
pub const WINDOW_MS: f64 = 2048.0 / 48.0; // 42.666…
/// Peak-tracker floor from the behaviour specification.
pub const PEAK_FLOOR: f64 = 0.05;
/// The spec tag every emitted event carries.
pub const SPEC: &str = "ache.rumble/v1";

/// Errors the conditioner / WAV reader refuse with, by name.
#[derive(Debug)]
pub enum BridgeError {
    RateBelowFloor(u32),
    UnsupportedWav(String),
    Io(std::io::Error),
}

impl std::fmt::Display for BridgeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BridgeError::RateBelowFloor(rate) => write!(
                f,
                "rate_below_floor: stream rate {rate} Hz is below the T0 floor of {MIN_RATE_HZ} Hz"
            ),
            BridgeError::UnsupportedWav(why) => write!(f, "unsupported_wav: {why}"),
            BridgeError::Io(error) => write!(f, "io_error: {error}"),
        }
    }
}

impl From<std::io::Error> for BridgeError {
    fn from(error: std::io::Error) -> Self {
        BridgeError::Io(error)
    }
}

/// A decoded WAV: mono samples normalized to -1..=1, plus its rate.
pub struct Wav {
    pub sample_rate: u32,
    pub samples: Vec<f64>,
}

/// Minimal RIFF/WAVE reader (std only): PCM 8/16-bit and IEEE
/// float32, any channel count (downmixed by averaging). Anything
/// else is refused by name, never guessed at.
pub fn read_wav(bytes: &[u8]) -> Result<Wav, BridgeError> {
    let bad = |why: &str| BridgeError::UnsupportedWav(why.to_string());
    if bytes.len() < 44 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err(bad("not a RIFF/WAVE file"));
    }
    let mut fmt: Option<(u16, u16, u32, u16)> = None; // (tag, channels, rate, bits)
    let mut data: Option<&[u8]> = None;
    let mut pos = 12usize;
    while pos + 8 <= bytes.len() {
        let id = &bytes[pos..pos + 4];
        let size = u32::from_le_bytes(bytes[pos + 4..pos + 8].try_into().unwrap()) as usize;
        let body = &bytes[pos + 8..(pos + 8 + size).min(bytes.len())];
        match id {
            b"fmt " => {
                if body.len() < 16 {
                    return Err(bad("fmt chunk too short"));
                }
                fmt = Some((
                    u16::from_le_bytes(body[0..2].try_into().unwrap()),
                    u16::from_le_bytes(body[2..4].try_into().unwrap()),
                    u32::from_le_bytes(body[4..8].try_into().unwrap()),
                    u16::from_le_bytes(body[14..16].try_into().unwrap()),
                ));
            }
            b"data" => data = Some(body),
            _ => {}
        }
        pos += 8 + size + (size % 2);
    }
    let (tag, channels, sample_rate, bits) = fmt.ok_or_else(|| bad("no fmt chunk"))?;
    let data = data.ok_or_else(|| bad("no data chunk"))?;
    if channels == 0 {
        return Err(bad("zero channels"));
    }
    let ch = channels as usize;
    let mut samples = Vec::new();
    match (tag, bits) {
        (1, 16) => {
            for frame in data.chunks_exact(2 * ch) {
                let mut sum = 0.0;
                for c in 0..ch {
                    sum += f64::from(i16::from_le_bytes(
                        frame[2 * c..2 * c + 2].try_into().unwrap(),
                    )) / 32768.0;
                }
                samples.push(sum / ch as f64);
            }
        }
        (1, 8) => {
            for frame in data.chunks_exact(ch) {
                let mut sum = 0.0;
                for c in 0..ch {
                    sum += (f64::from(frame[c]) - 128.0) / 128.0;
                }
                samples.push(sum / ch as f64);
            }
        }
        (3, 32) => {
            for frame in data.chunks_exact(4 * ch) {
                let mut sum = 0.0;
                for c in 0..ch {
                    sum += f64::from(f32::from_le_bytes(
                        frame[4 * c..4 * c + 4].try_into().unwrap(),
                    ));
                }
                samples.push(sum / ch as f64);
            }
        }
        _ => return Err(bad("only PCM 8/16-bit and float32 WAV are supported")),
    }
    Ok(Wav {
        sample_rate,
        samples,
    })
}

/// Per-tick peak decay for a tick of `dt` seconds (T0 §5).
pub fn decay(dt: f64) -> f64 {
    0.995_f64.powf(60.0 * dt)
}

/// Per-tick smoothing factor for a tick of `dt` seconds (T0 §5).
pub fn alpha(dt: f64) -> f64 {
    1.0 - 0.5_f64.powf(60.0 * dt)
}

/// One envelope value per stream tick, in tick order. Tick `i`
/// covers the analysis window ending at sample
/// `round(i · sample_rate / rate_hz)` — the same end-aligned,
/// zero-filled-before-start window definition as the T0 ground
/// truth (`harness/envelope_expected.py`).
pub fn envelope(samples: &[f64], sample_rate: u32, rate_hz: u32) -> Result<Vec<f64>, BridgeError> {
    if rate_hz < MIN_RATE_HZ {
        return Err(BridgeError::RateBelowFloor(rate_hz));
    }
    let dt = 1.0 / f64::from(rate_hz);
    let window = ((f64::from(sample_rate) * WINDOW_MS / 1000.0).round() as usize).max(1);
    // Prefix sums of squares: window RMS in O(1) per tick.
    let mut sq = Vec::with_capacity(samples.len() + 1);
    sq.push(0.0);
    for s in samples {
        sq.push(sq[sq.len() - 1] + s * s);
    }
    let n_ticks = (samples.len() as f64 / f64::from(sample_rate) * f64::from(rate_hz)) as usize;
    let (decay, alpha) = (decay(dt), alpha(dt));
    let mut loudest = PEAK_FLOOR;
    let mut mouth: f64 = 0.0;
    let mut out = Vec::with_capacity(n_ticks);
    for tick in 0..n_ticks {
        let end = ((tick as f64 * f64::from(sample_rate) / f64::from(rate_hz)).round() as usize)
            .min(samples.len());
        let lo = end.saturating_sub(window);
        let level = ((sq[end] - sq[lo]) / window as f64).sqrt();
        loudest = PEAK_FLOOR.max(loudest * decay).max(level);
        mouth += (level / loudest - mouth) * alpha;
        out.push(mouth);
    }
    Ok(out)
}

/// Format one envelope value deterministically (6 decimals, the
/// T0 trace precision). Values are in 0..=1 by construction.
fn fmt_value(v: f64) -> String {
    format!("{:.6}", v.clamp(0.0, 1.0))
}

/// Render the full `ache.rumble/v1` event stream for an envelope:
/// one JSON object per line, `t_ms` the bridge's own monotonic
/// stream clock (`round(tick · 1000 / rate_hz)`, strictly
/// increasing at any rate ≥ 60 Hz). Both motors carry the
/// envelope; the operator's `[[rumble.map]]` entries decide which
/// motor drives which device — the bridge declares no routing.
pub fn render_stream(source_id: &str, envelope: &[f64], rate_hz: u32) -> String {
    let mut out = String::new();
    for (tick, value) in envelope.iter().enumerate() {
        let t_ms = (tick as f64 * 1000.0 / f64::from(rate_hz)).round() as u64;
        let v = fmt_value(*value);
        out.push_str(&format!(
            "{{\"spec\":\"{SPEC}\",\"source\":\"{source_id}\",\"heavy\":{v},\"light\":{v},\"t_ms\":{t_ms}}}\n"
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constants_match_the_t0_restatement() {
        // At the 60 fps reference the restatement is the identity.
        assert!((decay(1.0 / 60.0) - 0.995).abs() < 1e-12);
        assert!((alpha(1.0 / 60.0) - 0.5).abs() < 1e-12);
        // T0 §5 table values at 120 Hz.
        assert!((decay(1.0 / 120.0) - 0.997497).abs() < 1e-6);
        assert!((alpha(1.0 / 120.0) - 0.292893).abs() < 1e-6);
    }

    #[test]
    fn rate_below_the_t0_floor_is_refused_by_name() {
        let err = envelope(&[0.0; 4800], 48_000, 30).unwrap_err();
        assert!(format!("{err}").starts_with("rate_below_floor"));
    }

    #[test]
    fn silence_envelope_is_zero() {
        let env = envelope(&vec![0.0; 96_000], 48_000, 120).unwrap();
        assert!(env.iter().all(|v| *v == 0.0));
    }

    #[test]
    fn quiet_and_loud_sines_normalize_to_the_same_envelope() {
        // The T0-pinned behavioural fact: a 10x level difference is
        // erased by the peak tracker.
        let sine = |a: f64| -> Vec<f64> {
            (0..96_000)
                .map(|i| a * (2.0 * std::f64::consts::PI * 440.0 * i as f64 / 48_000.0).sin())
                .collect()
        };
        let loud = envelope(&sine(0.8), 48_000, 60).unwrap();
        let quiet = envelope(&sine(0.08), 48_000, 60).unwrap();
        assert!((loud[loud.len() - 1] - quiet[quiet.len() - 1]).abs() < 1e-9);
        assert!((loud[loud.len() - 1] - 0.99880).abs() < 1e-4);
    }

    #[test]
    fn stream_timestamps_strictly_increase() {
        let env = envelope(&vec![0.5; 96_000], 48_000, 120).unwrap();
        let stream = render_stream("riko-voice", &env, 120);
        let mut last: Option<u64> = None;
        for line in stream.lines() {
            let t: u64 = line
                .rsplit("\"t_ms\":")
                .next()
                .unwrap()
                .trim_end_matches('}')
                .parse()
                .unwrap();
            if let Some(prev) = last {
                assert!(t > prev, "t_ms must strictly increase");
            }
            last = Some(t);
        }
    }
}
