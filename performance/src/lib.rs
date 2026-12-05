//! Half-duplex performance handshake + shared envelope fan-out (P3).
//!
//! The handshake discipline is adapted from Project Riko
//! (rayenfeng/riko_project, MIT, © 2025 Rayen Feng), credited as the
//! *behaviour specification*, and pinned by the T0 census
//! (`riko-ache-adaptation-20261205/T0-REPORT.md`, fixtures F2):
//!
//! - queue → poll → play → done: a clip is queued, the surface plays
//!   it, the surface acknowledges completion, and only then is the
//!   turn released;
//! - no new conversational input is taken while a clip is
//!   outstanding (in Riko, push-to-talk cannot start; here, the
//!   companion's turn-taking input is held, visibly);
//! - if the surface never acknowledges, a **bounded** timeout
//!   releases the turn — never an indefinite wait.
//!
//! Estate numbers, restated against the F2 measurements (T0 §3):
//!
//! - Riko's timeout is clip duration + 10 s. That margin had to
//!   cover a browser page, an HTTP poll loop, and autoplay
//!   unknowns. The estate surface is in-process: the companion's
//!   own 33 ms tick starts playback (no 250 ms poll — F2's U2
//!   queue-to-sound latency, mean 140 ms / worst 270 ms, is a
//!   poll artefact this design does not have), the envelope tick
//!   is 8.33 ms at 120 Hz, and the completion acknowledgement is
//!   delivered by the same tick loop that plays the clip
//!   (≤ 33 ms). Worst-case estate latency budget ≈ 75 ms.
//!   [`TIMEOUT_MARGIN_MS`] = 1 000 ms is > 13× that budget and
//!   > 3.7× F2's worst measured latency, while releasing a stuck
//!   turn 10× sooner than the original's +10 s.
//! - Riko's 2 s page-liveness window governed a *remote* page's
//!   speaker fallback. The estate surface is the companion itself;
//!   there is no remote page and no speaker fallback to govern, so
//!   the window has no analogue here and none is invented: if the
//!   surface's tick loop stalls, the same bounded timeout above is
//!   the release, checked by [`Performance::poll`] on whatever
//!   clock the caller still has.
//!
//! STOP exception (companion law outranks the handshake): the
//! companion's STOP is never routed through the input hold — it is
//! sent on the click, before any animation, as the companion
//! already does, and it cancels any outstanding performance. The
//! hold in this crate governs *conversational* input only.
//!
//! Fan-out: the envelope is computed **once**, companion-side, from
//! the clip's WAV by the T1 conditioner (`ache-voice-envelope`,
//! consumed, not reimplemented), and the one [`FanOut`] artefact
//! feeds both consumers — the companion surface's mouth channel and
//! the P1 `ache.rumble/v1` source stream (rendered by the
//! conditioner's own `render_stream`, so the rumble side is the T1
//! bridge's stream for the same WAV by construction). What the
//! user sees and what the device does are driven by the same
//! signal.
//!
//! This crate is pure over an injected millisecond clock: no I/O,
//! no threads, no device path. It never calls ache; the companion
//! reaches devices only through ache's MCP tool surface and its
//! `decide()` gate, exactly as before.

use ache_voice_envelope::{envelope, read_wav, render_stream, BridgeError, DEFAULT_RATE_HZ};

/// Bounded-timeout margin past clip end, milliseconds. See the
/// crate docs for the F2 basis of this number.
pub const TIMEOUT_MARGIN_MS: u64 = 1_000;

/// Envelope stream rate: the T1 conditioner's default (120 Hz, a
/// T0-passing rate with headroom inside ache's 500 ms silence law).
pub const STREAM_RATE_HZ: u32 = DEFAULT_RATE_HZ;

/// Why a performance request was refused, by name.
#[derive(Debug, Clone, PartialEq)]
pub enum PerfError {
    /// A clip is already outstanding; the queue holds one clip.
    ClipOutstanding,
    /// The WAV could not be conditioned (from the T1 conditioner).
    Envelope(String),
    /// A zero-length clip has no performance to handshake.
    EmptyClip,
}

impl std::fmt::Display for PerfError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PerfError::ClipOutstanding => write!(f, "clip_outstanding"),
            PerfError::Envelope(why) => write!(f, "envelope_error: {why}"),
            PerfError::EmptyClip => write!(f, "empty_clip"),
        }
    }
}

impl From<BridgeError> for PerfError {
    fn from(e: BridgeError) -> Self {
        PerfError::Envelope(e.to_string())
    }
}

/// How an outstanding clip's turn was released.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Release {
    /// The surface acknowledged completion (its playback ended).
    Completed { at_ms: u64 },
    /// No acknowledgement arrived by the bound; the turn was
    /// released by the timeout, at the bound.
    Timeout { at_ms: u64, bound_ms: u64 },
}

/// The verdict on conversational input at a moment in time.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum InputVerdict {
    /// No clip is outstanding: input is taken.
    Accepted,
    /// A clip is outstanding: input is held until release.
    Held,
}

/// The shared envelope artefact: one computation, both consumers.
///
/// `mouth` is the envelope series the companion surface's mouth
/// channel displays; `rumble_stream` is the `ache.rumble/v1` event
/// stream for the same series, rendered by the T1 conditioner's own
/// renderer — the two are the same values by construction, which
/// the fan-out gate verifies mechanically.
pub struct FanOut {
    /// Envelope values, one per stream tick, 0..=1.
    pub mouth: Vec<f64>,
    /// The rumble event stream (one JSON object per line).
    pub rumble_stream: String,
    /// Clip duration in milliseconds (WAV samples / sample rate).
    pub duration_ms: u64,
    /// Stream rate the envelope was computed at.
    pub rate_hz: u32,
}

impl FanOut {
    /// Compute the envelope once from a clip's WAV bytes and fan it
    /// out to the mouth series and the rumble stream.
    pub fn from_wav(wav_bytes: &[u8], source_id: &str) -> Result<FanOut, PerfError> {
        let wav = read_wav(wav_bytes)?;
        if wav.samples.is_empty() {
            return Err(PerfError::EmptyClip);
        }
        let duration_ms =
            (wav.samples.len() as f64 * 1000.0 / f64::from(wav.sample_rate)).round() as u64;
        let mouth = envelope(&wav.samples, wav.sample_rate, STREAM_RATE_HZ)?;
        let rumble_stream = render_stream(source_id, &mouth, STREAM_RATE_HZ);
        Ok(FanOut {
            mouth,
            rumble_stream,
            duration_ms,
            rate_hz: STREAM_RATE_HZ,
        })
    }

    /// The mouth-channel value at performance time `t_ms`: the
    /// envelope tick nearest that instant (what a 33 ms UI tick
    /// sampling the 120 Hz series actually displays). Past the
    /// clip's end the mouth is at rest (0.0).
    pub fn mouth_at(&self, t_ms: u64) -> f64 {
        let tick = (t_ms as f64 * f64::from(self.rate_hz) / 1000.0).round() as usize;
        self.mouth.get(tick).copied().unwrap_or(0.0)
    }
}

/// The half-duplex performance state machine. One clip at a time;
/// the caller supplies a monotonic millisecond clock.
#[derive(Debug, Default)]
pub struct Performance {
    outstanding: Option<Outstanding>,
}

#[derive(Debug)]
struct Outstanding {
    started_ms: u64,
    deadline_ms: u64,
}

impl Performance {
    pub fn new() -> Performance {
        Performance { outstanding: None }
    }

    /// Whether a clip is currently outstanding (input held).
    pub fn is_performing(&self) -> bool {
        self.outstanding.is_some()
    }

    /// The bounded release instant for the outstanding clip, if any:
    /// start + clip duration + [`TIMEOUT_MARGIN_MS`].
    pub fn deadline_ms(&self) -> Option<u64> {
        self.outstanding.as_ref().map(|o| o.deadline_ms)
    }

    /// Queue a clip for performance at `now_ms`. Refused by name
    /// while another clip is outstanding — the queue is one deep,
    /// as in the behaviour specification.
    pub fn queue(&mut self, duration_ms: u64, now_ms: u64) -> Result<(), PerfError> {
        if duration_ms == 0 {
            return Err(PerfError::EmptyClip);
        }
        if self.outstanding.is_some() {
            return Err(PerfError::ClipOutstanding);
        }
        self.outstanding = Some(Outstanding {
            started_ms: now_ms,
            deadline_ms: now_ms + duration_ms + TIMEOUT_MARGIN_MS,
        });
        Ok(())
    }

    /// Conversational input attempted at `now_ms`: held while a
    /// clip is outstanding, taken otherwise. (STOP is never routed
    /// through here — see the crate docs.)
    pub fn try_input(&self, now_ms: u64) -> InputVerdict {
        match &self.outstanding {
            None => InputVerdict::Accepted,
            Some(o) if now_ms >= o.deadline_ms => InputVerdict::Accepted,
            Some(_) => InputVerdict::Held,
        }
    }

    /// The surface acknowledges that playback ended at `now_ms`:
    /// the turn releases immediately. Acknowledging with nothing
    /// outstanding is refused by name (`clip_outstanding` is the
    /// queue's refusal; a stray ack is `PerfError::Envelope`-free —
    /// it returns `None` and changes nothing, because a late ack
    /// after a timeout release is a normal race, not an error).
    pub fn acknowledge(&mut self, now_ms: u64) -> Option<Release> {
        self.outstanding
            .take()
            .map(|_| Release::Completed { at_ms: now_ms })
    }

    /// Check the bounded timeout at `now_ms`: if the deadline has
    /// passed with no acknowledgement, release the turn by timeout
    /// and report the bound it fired at. This is the only release
    /// path when the surface never answers — the wait is bounded
    /// by construction, never indefinite.
    pub fn poll(&mut self, now_ms: u64) -> Option<Release> {
        let o = self.outstanding.as_ref()?;
        if now_ms >= o.deadline_ms {
            let bound = o.deadline_ms;
            self.outstanding = None;
            Some(Release::Timeout {
                at_ms: now_ms,
                bound_ms: bound,
            })
        } else {
            None
        }
    }

    /// Cancel any outstanding performance (the companion's STOP
    /// path): the clip is dropped, input is released, and no
    /// release is reported — a cancel is not a completion and not
    /// a timeout. Returns whether a clip was outstanding.
    pub fn cancel(&mut self) -> bool {
        self.outstanding.take().is_some()
    }

    /// Performance elapsed time at `now_ms`, if a clip is outstanding.
    pub fn elapsed_ms(&self, now_ms: u64) -> Option<u64> {
        self.outstanding
            .as_ref()
            .map(|o| now_ms.saturating_sub(o.started_ms))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // ---- F2 handshake controls, replayed against this surface ----

    #[test]
    fn input_attempted_mid_clip_is_held_until_completion() {
        // Planted control: a 2 s clip; input at +500 ms and at
        // +1 999 ms must be held; the surface's completion ack
        // releases input immediately.
        let mut p = Performance::new();
        p.queue(2_000, 10_000).unwrap();
        assert_eq!(p.try_input(10_500), InputVerdict::Held);
        assert_eq!(p.try_input(11_999), InputVerdict::Held);
        assert_eq!(
            p.acknowledge(12_000),
            Some(Release::Completed { at_ms: 12_000 })
        );
        assert_eq!(p.try_input(12_000), InputVerdict::Accepted);
        assert!(!p.is_performing());
    }

    #[test]
    fn withheld_acknowledgement_fires_the_bounded_timeout() {
        // Planted control: ack never arrives. The release must fire
        // at exactly duration + TIMEOUT_MARGIN_MS past queueing —
        // measured against the stated bound, never indefinite.
        let mut p = Performance::new();
        p.queue(2_000, 0).unwrap();
        assert_eq!(p.deadline_ms(), Some(2_000 + TIMEOUT_MARGIN_MS));
        // One millisecond before the bound: still held, no release.
        assert_eq!(p.poll(2_999), None);
        assert_eq!(p.try_input(2_999), InputVerdict::Held);
        // At the bound: timeout release, naming the bound.
        assert_eq!(
            p.poll(3_000),
            Some(Release::Timeout {
                at_ms: 3_000,
                bound_ms: 3_000
            })
        );
        assert_eq!(p.try_input(3_000), InputVerdict::Accepted);
        // A late ack after the timeout is a no-op, not an error.
        assert_eq!(p.acknowledge(3_500), None);
    }

    #[test]
    fn a_second_clip_cannot_queue_while_one_is_outstanding() {
        let mut p = Performance::new();
        p.queue(1_000, 0).unwrap();
        assert_eq!(p.queue(1_000, 100), Err(PerfError::ClipOutstanding));
        p.acknowledge(1_000);
        p.queue(1_000, 1_000).unwrap();
    }

    #[test]
    fn stop_cancels_an_outstanding_performance() {
        // Companion STOP law: sent on the click, never held by the
        // handshake; it drops the clip and releases input at once.
        let mut p = Performance::new();
        p.queue(5_000, 0).unwrap();
        assert_eq!(p.try_input(100), InputVerdict::Held);
        assert!(p.cancel());
        assert_eq!(p.try_input(100), InputVerdict::Accepted);
        assert!(!p.cancel(), "second cancel: nothing outstanding");
        assert_eq!(p.poll(60_000), None, "a cancel is not a timeout");
    }

    #[test]
    fn empty_clip_is_refused_by_name() {
        let mut p = Performance::new();
        assert_eq!(p.queue(0, 0), Err(PerfError::EmptyClip));
    }

    // ---- Fan-out consistency ----

    /// A 0.5 s 440 Hz sine WAV at 48 kHz, built in-memory (estate
    /// fixture shape, same construction as the T0 synthetic WAVs).
    fn fixture_wav() -> Vec<u8> {
        let rate = 48_000u32;
        let n = rate as usize / 2;
        let mut data = Vec::with_capacity(44 + 2 * n);
        data.extend_from_slice(b"RIFF");
        data.extend_from_slice(&(36 + 2 * n as u32).to_le_bytes());
        data.extend_from_slice(b"WAVEfmt ");
        data.extend_from_slice(&16u32.to_le_bytes());
        data.extend_from_slice(&1u16.to_le_bytes()); // PCM
        data.extend_from_slice(&1u16.to_le_bytes()); // mono
        data.extend_from_slice(&rate.to_le_bytes());
        data.extend_from_slice(&(rate * 2).to_le_bytes());
        data.extend_from_slice(&2u16.to_le_bytes());
        data.extend_from_slice(&16u16.to_le_bytes());
        data.extend_from_slice(b"data");
        data.extend_from_slice(&(2 * n as u32).to_le_bytes());
        for i in 0..n {
            let s = 0.8 * (2.0 * std::f64::consts::PI * 440.0 * i as f64 / f64::from(rate)).sin();
            data.extend_from_slice(&((s * 32767.0) as i16).to_le_bytes());
        }
        data
    }

    #[test]
    fn fan_out_mouth_series_and_rumble_stream_are_one_envelope() {
        // Mechanical consistency: every rumble line's heavy/light
        // value must equal the mouth series at the same tick — the
        // two consumers are fed by the one computed envelope.
        let fan = FanOut::from_wav(&fixture_wav(), "riko-voice").unwrap();
        assert_eq!(fan.duration_ms, 500);
        assert_eq!(fan.mouth.len(), fan.rumble_stream.lines().count());
        for (tick, line) in fan.rumble_stream.lines().enumerate() {
            let heavy: f64 = line
                .split("\"heavy\":")
                .nth(1)
                .unwrap()
                .split(',')
                .next()
                .unwrap()
                .parse()
                .unwrap();
            assert!(
                (heavy - fan.mouth[tick]).abs() < 5.1e-7,
                "tick {tick}: rumble {heavy} != mouth {}",
                fan.mouth[tick]
            );
        }
        // The mouth channel actually moves for a loud sine (T0's
        // pinned normalisation: final envelope ≈ 0.9988).
        let last = *fan.mouth.last().unwrap();
        assert!((last - 0.9988).abs() < 1e-3, "final mouth {last}");
        // mouth_at samples the same series; past the end it rests.
        assert_eq!(fan.mouth_at(10_000), 0.0);
    }

    #[test]
    fn fan_out_is_deterministic() {
        let a = FanOut::from_wav(&fixture_wav(), "riko-voice").unwrap();
        let b = FanOut::from_wav(&fixture_wav(), "riko-voice").unwrap();
        assert_eq!(a.rumble_stream, b.rumble_stream);
        assert_eq!(a.mouth, b.mouth);
    }
}
