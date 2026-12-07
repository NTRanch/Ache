//! `ache.coach/v1` — the coach session generator (operator tooling).
//!
//! A clean-room adaptation of a beat-guided coaching shape into
//! ache's own vocabulary. The generator is a *producer of frozen
//! specs*, never of output: it takes a beat grid (from
//! [`analyse_wav`], a deterministic onset analysis over a local WAV
//! file, or supplied directly), a difficulty tier, and a total
//! duration, and emits a bundle of ordinary program specs —
//! `ache.pattern/v1` lanes, `ache.depth/v1` lanes where a target
//! declares its calibration, and one `ache.session/v1` composing
//! them — plus a breathing cue track carried as bundle data for
//! companion/GUI display. The bundle is presented to
//! `ache_program_load` in order, exactly like any other spec:
//! loading validates and hashes, and every value a run later emits
//! still passes `decide()` at emission time. Nothing here arms,
//! connects, or touches a device.
//!
//! The generated shape, in ache's words:
//!
//! - A beat becomes a *note*: a level (1, 2, or 3) set at the beat
//!   and held until the next note. On an intensity lane a level is a
//!   percent of the function's own scale; on a position lane it is
//!   a percent of the device's travel window; on a depth lane it is
//!   a fraction of the calibration's game length, carried as the
//!   depth spec's target with engagement 1.
//! - A four-phase arc (warm-up, build, climax, cool-down, in the
//!   proportions 15 / 40 / 25 / 20 of the total duration) shapes
//!   which levels the generator may draw in each phase.
//! - Difficulty tiers (1, 2, 3) shape note density and the level
//!   distribution per phase, and the default rest cadence. The
//!   tier definitions are this module's own.
//! - Rest intervals are scheduled zero segments: inside a rest
//!   window every lane reads 0 (a depth lane's engagement is 0).
//!   A rest also resets the level ramp: the first note after a
//!   rest steps from 0 again.
//! - Level steps between consecutive notes are at most one level,
//!   except the first note of the climax phase, which may rise by
//!   two. This is an authoring rule of the generator, not a gate
//!   behaviour.
//! - The breathing track tiles the session with inhale / exhale
//!   segments. It is bundle data, not a program spec: the session
//!   vocabulary binds lanes to devices only, and a display cue has
//!   no device. It is validated here (segments tile the duration
//!   exactly, kinds alternate) and never loaded into the server.
//!
//! Bounds follow the vocabulary the generator emits into: the
//! session duration is capped by the pattern bound
//! (`PATTERN_DURATION_MS_MAX`, 30 min), because one lane is one
//! pattern and a pattern may not exceed it; a depth lane's samples
//! ride the depth spec's own 20 ms grid and count bound. Longer
//! coach sessions are refused by name rather than emitted in a
//! shape the library would refuse.
//!
//! Determinism: the same request yields the same bundle, byte for
//! byte. Note drawing uses a SplitMix64 stream seeded by the
//! request's `seed`; the analysis is fixed-constant signal
//! processing with no randomness and no clock.

use serde::Deserialize;
use serde_json::{Value, json};

use crate::error::{AcheError, ErrorCode, Result};
use crate::pattern::{
    Block, BlockKind, Function, LoopPolicy, PATTERN_DURATION_MS_MAX, Pattern, PatternSpec,
    Provenance, Section, valid_id,
};
use crate::provider_tcode::{
    DEPTH_FORMAT, DepthCalibration, depth_pattern,
};
use crate::session::{SESSION_FORMAT, SessionSpec};

pub const COACH_FORMAT: &str = "ache.coach/v1";
pub const BUNDLE_FORMAT: &str = "ache.coach-bundle/v1";
pub const BREATH_FORMAT: &str = "ache.coach-breath/v1";
pub const ANALYSIS_FORMAT: &str = "ache.coach-analysis/v1";

/// Shortest coach session: the four-phase arc needs room to exist.
pub const COACH_DURATION_MS_MIN: u64 = 30_000;
/// Longest coach session: the pattern bound (see module docs).
pub const COACH_DURATION_MS_MAX: u64 = PATTERN_DURATION_MS_MAX;
/// Most beats one request may carry (a note is at most one pattern
/// block; the pattern block bound is 100 000).
pub const BEATS_MAX: usize = 50_000;
/// Most lanes one coach session may generate.
pub const LANES_MAX: usize = 8;
/// Longest coach id: derived spec ids (`<id>-lane8`) must still fit
/// the spec id bound of 64 bytes.
pub const COACH_ID_BYTES_MAX: usize = 52;

/// Level → percent of a lane's own scale (intensity and position
/// lanes). Level 3 is the full scale; what that means at a device
/// is the gate's business at emission time, as for any pattern.
const LEVEL_PERCENTS: [u8; 3] = [35, 65, 100];
/// Level → fraction of the calibration's game length (depth lanes).
const LEVEL_DEPTH_FRACTIONS: [f64; 3] = [0.35, 0.65, 1.0];
/// Cumulative phase ends, percent of the total duration: warm-up
/// ends at 15, build at 55, climax at 80, cool-down at 100.
const PHASE_END_PERCENTS: [u64; 3] = [15, 55, 80];
/// The breathing cycle: inhale, then exhale, repeating from t = 0.
const BREATH_INHALE_MS: u64 = 4_000;
const BREATH_EXHALE_MS: u64 = 6_000;

// ------------------------------------------------------------ errors

/// The generator's public error: a stable code, a class, and a
/// bounded message — the same shape ache's wire errors carry, so
/// the operator tooling prints one vocabulary.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CoachError {
    pub code: String,
    pub class: String,
    pub message: String,
}

impl From<AcheError> for CoachError {
    fn from(error: AcheError) -> CoachError {
        CoachError {
            code: error.code.as_str().to_string(),
            class: error.code.class().to_string(),
            message: error.message,
        }
    }
}

impl std::fmt::Display for CoachError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for CoachError {}

fn coach_invalid<T>(message: impl Into<String>) -> Result<T> {
    Err(AcheError::new(ErrorCode::RequestInvalid, message))
}

// ------------------------------------------------------- wav analysis

/// Longest audio the analysis accepts (2 h): a sanity bound on an
/// operator-supplied file, far above the 30 min coach bound.
const AUDIO_DURATION_MS_MAX: u64 = 2 * 60 * 60 * 1000;
/// Energy frames: 20 ms frames on a 10 ms hop.
const FRAME_MS: u64 = 20;
const HOP_MS: u64 = 10;
/// Two onsets closer than this are one onset (a beat grid has no
/// use for sub-200 ms doubles, and real percussion flams would
/// otherwise double-count).
const ONSET_GAP_MS_MIN: u64 = 200;
/// A frame-energy flux peak must exceed this fraction of the
/// loudest flux in the file to count as an onset.
const ONSET_FLUX_FRACTION: f64 = 0.3;

/// The result of [`analyse_wav`]: the beat grid and the audio's
/// own duration, in milliseconds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Analysis {
    pub beats_ms: Vec<u64>,
    pub duration_ms: u64,
    pub sample_rate: u32,
}

struct WavShape {
    channels: u32,
    sample_rate: u32,
    bits_per_sample: u32,
    data: std::ops::Range<usize>,
}

fn wav_shape(bytes: &[u8]) -> Result<WavShape> {
    let refuse = |m: &str| coach_invalid(format!("wav: {m}"));
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return refuse("not a RIFF/WAVE file");
    }
    let mut fmt: Option<(u32, u32, u32, u32)> = None;
    let mut data: Option<std::ops::Range<usize>> = None;
    let mut offset = 12usize;
    while offset + 8 <= bytes.len() {
        let id = &bytes[offset..offset + 4];
        let size = u32::from_le_bytes(bytes[offset + 4..offset + 8].try_into().unwrap()) as usize;
        let start = offset + 8;
        let end = start.saturating_add(size);
        if end > bytes.len() {
            return refuse("a chunk's declared size runs past the end of the file");
        }
        match id {
            b"fmt " => {
                if size < 16 {
                    return refuse("the fmt chunk is too small");
                }
                let format = u16::from_le_bytes(bytes[start..start + 2].try_into().unwrap());
                let channels =
                    u16::from_le_bytes(bytes[start + 2..start + 4].try_into().unwrap()) as u32;
                let sample_rate =
                    u32::from_le_bytes(bytes[start + 4..start + 8].try_into().unwrap());
                let block_align =
                    u16::from_le_bytes(bytes[start + 12..start + 14].try_into().unwrap()) as u32;
                let bits =
                    u16::from_le_bytes(bytes[start + 14..start + 16].try_into().unwrap()) as u32;
                if format != 1 {
                    return refuse("only PCM (format 1) is analysed; compressed WAV is refused");
                }
                if !(1..=8).contains(&channels) {
                    return refuse("channel count must be 1..=8");
                }
                if bits != 8 && bits != 16 {
                    return refuse("only 8-bit and 16-bit PCM samples are analysed");
                }
                if block_align != channels * (bits / 8) {
                    return refuse("the fmt chunk's block align disagrees with its format");
                }
                if !(8_000..=192_000).contains(&sample_rate) {
                    return refuse("sample rate must be 8000..=192000");
                }
                fmt = Some((channels, sample_rate, bits, block_align));
            }
            b"data" => {
                data = Some(start..end);
            }
            _ => {}
        }
        offset = end + (size & 1);
    }
    let (channels, sample_rate, bits, _) = fmt.ok_or_else(|| {
        AcheError::new(ErrorCode::RequestInvalid, "wav: no fmt chunk".to_string())
    })?;
    let data = data.ok_or_else(|| {
        AcheError::new(ErrorCode::RequestInvalid, "wav: no data chunk".to_string())
    })?;
    Ok(WavShape {
        channels,
        sample_rate,
        bits_per_sample: bits,
        data,
    })
}

/// Deterministic onset analysis over a PCM WAV file: short-time
/// energy flux with fixed constants, peak-picked with a minimum
/// onset gap. The grid it returns is onsets, in milliseconds,
/// strictly increasing — a beat grid the generator accepts as-is.
pub fn analyse_wav(bytes: &[u8]) -> std::result::Result<Analysis, CoachError> {
    Ok(analyse(bytes)?)
}

fn analyse(bytes: &[u8]) -> Result<Analysis> {
    let shape = wav_shape(bytes)?;
    let bytes_per_sample = (shape.bits_per_sample / 8) as usize;
    let frame_bytes = shape.channels as usize * bytes_per_sample;
    let payload = &bytes[shape.data.clone()];
    let total_frames = payload.len() / frame_bytes;
    let duration_ms = (total_frames as u128 * 1000 / u128::from(shape.sample_rate)) as u64;
    if duration_ms > AUDIO_DURATION_MS_MAX {
        return coach_invalid(format!(
            "wav: duration {duration_ms} ms exceeds the analysis bound of {AUDIO_DURATION_MS_MAX} ms"
        ));
    }
    let sample_at = |frame: usize| -> f64 {
        let base = frame * frame_bytes;
        let mut sum = 0.0f64;
        for channel in 0..shape.channels as usize {
            let at = base + channel * bytes_per_sample;
            let value = match shape.bits_per_sample {
                8 => (f64::from(payload[at]) - 128.0) / 128.0,
                _ => f64::from(i16::from_le_bytes(payload[at..at + 2].try_into().unwrap())) / 32768.0,
            };
            sum += value;
        }
        sum / f64::from(shape.channels)
    };
    let frame_len = ((u64::from(shape.sample_rate) * FRAME_MS) / 1000).max(1) as usize;
    let hop = ((u64::from(shape.sample_rate) * HOP_MS) / 1000).max(1) as usize;
    // Frame energies, computed in one pass over the payload.
    let mut energies: Vec<f64> = Vec::new();
    if total_frames >= frame_len {
        let mut start = 0usize;
        while start + frame_len <= total_frames {
            let mut energy = 0.0f64;
            for frame in start..start + frame_len {
                let v = sample_at(frame);
                energy += v * v;
            }
            energies.push(energy / frame_len as f64);
            start += hop;
        }
    }
    // Positive energy flux, then fixed-fraction peak picking.
    let flux: Vec<f64> = energies
        .iter()
        .enumerate()
        .map(|(k, e)| {
            let previous = if k == 0 { 0.0 } else { energies[k - 1] };
            (e - previous).max(0.0)
        })
        .collect();
    let max_flux = flux.iter().copied().fold(0.0f64, f64::max);
    let mut beats_ms = Vec::new();
    if max_flux > 1e-9 {
        let threshold = ONSET_FLUX_FRACTION * max_flux;
        for k in 0..flux.len() {
            let left = if k == 0 { 0.0 } else { flux[k - 1] };
            let right = if k + 1 < flux.len() { flux[k + 1] } else { 0.0 };
            if flux[k] <= threshold || flux[k] < left || flux[k] < right {
                continue;
            }
            let at_ms = (((k * hop + frame_len / 2) as u128 * 1000)
                / u128::from(shape.sample_rate)) as u64;
            if let Some(&last) = beats_ms.last()
                && at_ms < last + ONSET_GAP_MS_MIN
            {
                continue;
            }
            beats_ms.push(at_ms);
        }
    }
    Ok(Analysis {
        beats_ms,
        duration_ms,
        sample_rate: shape.sample_rate,
    })
}

// ------------------------------------------------------------- request

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    WarmUp,
    Build,
    Climax,
    CoolDown,
}

/// The four phase end times of a session of `duration_ms`
/// (warm-up, build, climax ends; cool-down ends at the duration).
/// The phases partition `[0, duration_ms)` exactly, by
/// construction: each boundary is a floor of a cumulative percent,
/// and cool-down absorbs the rounding remainder.
fn phase_ends(duration_ms: u64) -> [u64; 4] {
    let end = |percent: u64| ((u128::from(duration_ms) * u128::from(percent)) / 100) as u64;
    [
        end(PHASE_END_PERCENTS[0]),
        end(PHASE_END_PERCENTS[1]),
        end(PHASE_END_PERCENTS[2]),
        duration_ms,
    ]
}

fn phase_at(ends: &[u64; 4], t_ms: u64) -> Phase {
    if t_ms < ends[0] {
        Phase::WarmUp
    } else if t_ms < ends[1] {
        Phase::Build
    } else if t_ms < ends[2] {
        Phase::Climax
    } else {
        Phase::CoolDown
    }
}

fn phase_name(phase: Phase) -> &'static str {
    match phase {
        Phase::WarmUp => "warm_up",
        Phase::Build => "build",
        Phase::Climax => "climax",
        Phase::CoolDown => "cool_down",
    }
}

/// Level draw weights (levels 1, 2, 3) per tier and phase. These
/// tables are the tier definitions; the structural facts a reader
/// may rely on: warm-up never draws level 3 at any tier, and
/// tier 1 draws level 3 only in the climax phase.
fn level_weights(tier: u8, phase: Phase) -> [u32; 3] {
    match (tier, phase) {
        (1, Phase::WarmUp) => [100, 0, 0],
        (1, Phase::Build) => [70, 30, 0],
        (1, Phase::Climax) => [40, 45, 15],
        (1, Phase::CoolDown) => [80, 20, 0],
        (2, Phase::WarmUp) => [85, 15, 0],
        (2, Phase::Build) => [40, 50, 10],
        (2, Phase::Climax) => [15, 45, 40],
        (2, Phase::CoolDown) => [60, 35, 5],
        (_, Phase::WarmUp) => [55, 45, 0],
        (_, Phase::Build) => [20, 45, 35],
        (_, Phase::Climax) => [5, 35, 60],
        (_, Phase::CoolDown) => [35, 45, 20],
    }
}

/// Percent of beats that carry a note, per tier and phase; a beat
/// that carries no note leaves the current level holding.
fn note_density(tier: u8, phase: Phase) -> u32 {
    match (tier, phase) {
        (1, Phase::WarmUp) => 50,
        (1, Phase::Build) => 60,
        (1, Phase::Climax) => 75,
        (1, Phase::CoolDown) => 50,
        (2, Phase::WarmUp) => 65,
        (2, Phase::Build) => 80,
        (2, Phase::Climax) => 90,
        (2, Phase::CoolDown) => 65,
        (_, Phase::WarmUp) => 85,
        (_, Phase::Build) => 95,
        (_, Phase::Climax) => 100,
        (_, Phase::CoolDown) => 85,
    }
}

/// The default rest cadence per tier, when the request does not
/// override it: (every_ms, duration_ms).
fn default_rest(tier: u8) -> (u64, u64) {
    match tier {
        1 => (150_000, 45_000),
        2 => (180_000, 30_000),
        _ => (240_000, 20_000),
    }
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RestSpec {
    every_ms: u64,
    duration_ms: u64,
}

/// The request's rest setting: tier default, disabled, or an
/// explicit cadence. Serde cannot distinguish an absent field
/// from an explicit `null` through `Option<Option<_>>`, so the
/// distinction is made by the deserializer below: absent → the
/// field default (`Default`), `null` → `Disabled`, an object →
/// `Plan`.
#[derive(Clone, Copy, Debug)]
enum RestChoice {
    Default,
    Disabled,
    Plan(RestSpec),
}

fn rest_choice_default() -> RestChoice {
    RestChoice::Default
}

fn rest_choice_deserialize<'de, D>(deserializer: D) -> std::result::Result<RestChoice, D::Error>
where
    D: serde::Deserializer<'de>,
{
    match Option::<RestSpec>::deserialize(deserializer)? {
        None => Ok(RestChoice::Disabled),
        Some(spec) => Ok(RestChoice::Plan(spec)),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum LaneKind {
    Intensity,
    Position,
    Depth,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct LaneSpec {
    device: String,
    kind: LaneKind,
    #[serde(default)]
    function: Option<String>,
    #[serde(default)]
    calibration: Option<Value>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CoachRequest {
    format: String,
    id: String,
    duration_ms: u64,
    difficulty: u8,
    #[serde(default)]
    seed: u64,
    beats_ms: Vec<u64>,
    #[serde(default = "rest_choice_default", deserialize_with = "rest_choice_deserialize")]
    rest: RestChoice,
    lanes: Vec<LaneSpec>,
}

/// SplitMix64: a small deterministic stream. The generator's only
/// randomness, seeded by the request, so a bundle is a pure
/// function of its request.
struct Rng(u64);

impl Rng {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below_100(&mut self) -> u32 {
        (self.next_u64() % 100) as u32
    }
}

// --------------------------------------------------------- note plan

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Note {
    at_ms: u64,
    level: u8,
}

/// Rest windows of a session: `[start, start + duration)` at every
/// multiple of `every_ms` that fits whole inside the session.
fn rest_windows(plan: Option<(u64, u64)>, duration_ms: u64) -> Vec<(u64, u64)> {
    let mut windows = Vec::new();
    if let Some((every, rest)) = plan {
        let mut start = every;
        while start + rest <= duration_ms {
            windows.push((start, start + rest));
            start += every;
        }
    }
    windows
}

fn rested(windows: &[(u64, u64)], t_ms: u64) -> bool {
    windows.iter().any(|&(s, e)| s <= t_ms && t_ms < e)
}

/// Draw the note sequence for a beat grid. Draw order is fixed —
/// for each beat that is not inside a rest: a density draw, then
/// (if the beat carries a note) a level draw — so the stream is a
/// pure function of (beats, duration, tier, seed, rests).
fn plan_notes(
    beats: &[u64],
    duration_ms: u64,
    tier: u8,
    seed: u64,
    windows: &[(u64, u64)],
) -> Vec<Note> {
    let ends = phase_ends(duration_ms);
    let mut rng = Rng(seed);
    let mut notes = Vec::new();
    let mut prev_level: u8 = 0;
    let mut prev_phase: Option<Phase> = None;
    for &beat in beats {
        let phase = phase_at(&ends, beat);
        if rested(windows, beat) {
            // A rest resets the ramp: the next note steps from 0.
            prev_level = 0;
            prev_phase = Some(phase);
            continue;
        }
        if rng.below_100() >= note_density(tier, phase) {
            prev_phase = Some(phase);
            continue;
        }
        let weights = level_weights(tier, phase);
        let draw = rng.below_100();
        let mut level: u8 = if draw < weights[0] {
            1
        } else if draw < weights[0] + weights[1] {
            2
        } else {
            3
        };
        // The step rule: at most one level between consecutive
        // notes, except the first note of the climax phase, which
        // may rise by two.
        let rise_cap = if phase == Phase::Climax && prev_phase != Some(Phase::Climax) {
            prev_level + 2
        } else {
            prev_level + 1
        };
        if level > rise_cap {
            level = rise_cap.min(3);
        }
        if level < prev_level.saturating_sub(1) {
            level = prev_level - 1;
        }
        notes.push(Note {
            at_ms: beat,
            level,
        });
        prev_level = level;
        prev_phase = Some(phase);
    }
    notes
}

/// Fill depth samples from value segments: sample `k` (at
/// `k * frame`) takes the level of the segment covering it.
fn samples_from_segments(
    segments_list: &[(u64, u64, u8)],
    game_length_m: f64,
    count: usize,
) -> Vec<[f64; 2]> {
    let frame = crate::provider_tcode::TCODE_FRAME_MS;
    let mut samples = Vec::with_capacity(count);
    let mut segment = 0usize;
    for k in 0..count {
        let t = k as u64 * frame;
        while segment + 1 < segments_list.len() && segments_list[segment + 1].0 <= t {
            segment += 1;
        }
        let level = segments_list[segment].2;
        samples.push(if level == 0 {
            [0.0, 0.0]
        } else {
            [LEVEL_DEPTH_FRACTIONS[(level - 1) as usize] * game_length_m, 1.0]
        });
    }
    samples
}

// -------------------------------------------------------- lane specs

/// The value segments of one lane over `[0, duration_ms)`:
/// `(start, end, level)` triples, merged, tiling the session.
fn segments(notes: &[Note], windows: &[(u64, u64)], duration_ms: u64) -> Vec<(u64, u64, u8)> {
    let mut points: Vec<u64> = vec![0, duration_ms];
    for note in notes {
        points.push(note.at_ms);
    }
    for &(start, end) in windows {
        points.push(start);
        if end < duration_ms {
            points.push(end);
        }
    }
    points.sort_unstable();
    points.dedup();
    // One sweep: notes are a subsequence of the sorted beats, so a
    // single pointer walk gives the level at every change point.
    let mut out: Vec<(u64, u64, u8)> = Vec::new();
    let mut next_note = 0usize;
    let mut current = 0u8;
    for pair in points.windows(2) {
        let (start, end) = (pair[0], pair[1]);
        while next_note < notes.len() && notes[next_note].at_ms <= start {
            current = notes[next_note].level;
            next_note += 1;
        }
        let level = if rested(windows, start) { 0 } else { current };
        match out.last_mut() {
            Some((_, last_end, last_level)) if *last_level == level && *last_end == start => {
                *last_end = end;
            }
            _ => out.push((start, end, level)),
        }
    }
    out
}

/// One pattern lane (intensity or position) as an `ache.pattern/v1`
/// JSON spec: Square blocks holding each segment's level percent.
fn lane_pattern(id: &str, function: Function, notes: &[Note], windows: &[(u64, u64)], duration_ms: u64) -> Value {
    let blocks: Vec<Block> = segments(notes, windows, duration_ms)
        .into_iter()
        .map(|(start, end, level)| Block {
            kind: BlockKind::Square,
            top: if level == 0 {
                0
            } else {
                LEVEL_PERCENTS[(level - 1) as usize]
            },
            bottom: 0,
            duration_ms: end - start,
            speed: 1.0,
            loops: 1,
            falling: false,
        })
        .collect();
    let spec = PatternSpec {
        format: crate::pattern::PATTERN_FORMAT.to_string(),
        id: id.to_string(),
        function,
        sections: Some(vec![Section { blocks }]),
        scripted: None,
        loop_policy: LoopPolicy::Once,
        provenance: Some(Provenance {
            source: Some(COACH_FORMAT.to_string()),
            title: None,
            creator: None,
        }),
    };
    serde_json::to_value(&spec).expect("a typed pattern spec always serializes")
}

/// One depth lane as an `ache.depth/v1` JSON spec: samples on the
/// 20 ms grid, engagement 1 at the note's target depth (a level
/// fraction of the calibration's game length), 0 elsewhere.
fn lane_depth(
    id: &str,
    calibration: &Value,
    game_length_m: f64,
    notes: &[Note],
    windows: &[(u64, u64)],
    duration_ms: u64,
) -> Value {
    let count = (duration_ms / crate::provider_tcode::TCODE_FRAME_MS) as usize;
    let samples = samples_from_segments(
        &segments(notes, windows, duration_ms),
        game_length_m,
        count,
    );
    json!({
        "format": DEPTH_FORMAT,
        "id": id,
        "calibration": calibration,
        "samples": samples,
    })
}

/// The breathing cue track: inhale / exhale segments tiling
/// `[0, duration_ms)` exactly, kinds alternating from an inhale.
fn breath_track(id: &str, duration_ms: u64) -> Value {
    let mut segments_json = Vec::new();
    let mut t = 0u64;
    let mut inhale = true;
    while t < duration_ms {
        let span = if inhale { BREATH_INHALE_MS } else { BREATH_EXHALE_MS };
        let len = span.min(duration_ms - t);
        segments_json.push(json!({
            "kind": if inhale { "inhale" } else { "exhale" },
            "start_ms": t,
            "duration_ms": len,
        }));
        t += len;
        inhale = !inhale;
    }
    json!({
        "format": BREATH_FORMAT,
        "id": id,
        "segments": segments_json,
    })
}

// ------------------------------------------------------------ generate

/// Generate a coach bundle from a request JSON value. The public
/// boundary of the generator (see [`generate`]).
fn build_bundle(request: &Value) -> Result<Value> {
    let request: CoachRequest = serde_json::from_value(request.clone()).map_err(|e| {
        AcheError::new(
            ErrorCode::RequestInvalid,
            format!("invalid coach request: {e}"),
        )
    })?;
    if request.format != COACH_FORMAT {
        return coach_invalid(format!(
            "coach request format {:?} must be {COACH_FORMAT:?}",
            request.format
        ));
    }
    valid_id("coach", &request.id)?;
    if request.id.len() > COACH_ID_BYTES_MAX {
        return coach_invalid(format!(
            "coach id {:?} exceeds {COACH_ID_BYTES_MAX} bytes (derived spec ids must fit the spec id bound)",
            request.id
        ));
    }
    if !(1..=3).contains(&request.difficulty) {
        return coach_invalid(format!(
            "difficulty {} must be 1, 2, or 3",
            request.difficulty
        ));
    }
    if !(COACH_DURATION_MS_MIN..=COACH_DURATION_MS_MAX).contains(&request.duration_ms) {
        return coach_invalid(format!(
            "duration_ms {} must be {COACH_DURATION_MS_MIN}..={COACH_DURATION_MS_MAX} (the upper bound is the pattern bound: one lane is one pattern)",
            request.duration_ms
        ));
    }
    if request.beats_ms.is_empty() {
        return coach_invalid("beats_ms must not be empty: a coach session is built on a beat grid");
    }
    if request.beats_ms.len() > BEATS_MAX {
        return coach_invalid(format!(
            "beats_ms carries {} beats, over the bound of {BEATS_MAX}",
            request.beats_ms.len()
        ));
    }
    for (i, beat) in request.beats_ms.iter().enumerate() {
        if *beat >= request.duration_ms {
            return coach_invalid(format!(
                "beat {i} at {beat} ms is not inside the session (duration {} ms)",
                request.duration_ms
            ));
        }
        if i > 0 && *beat <= request.beats_ms[i - 1] {
            return coach_invalid(format!(
                "beats_ms must increase strictly: beat {i} at {beat} ms follows {} ms",
                request.beats_ms[i - 1]
            ));
        }
    }
    if request.lanes.is_empty() || request.lanes.len() > LANES_MAX {
        return coach_invalid(format!(
            "a coach session needs 1..={LANES_MAX} lanes"
        ));
    }
    let rest_plan = match request.rest {
        RestChoice::Default => Some(default_rest(request.difficulty)),
        RestChoice::Disabled => None,
        RestChoice::Plan(spec) => {
            if spec.every_ms < 30_000 {
                return coach_invalid("rest every_ms must be at least 30000");
            }
            if spec.duration_ms < 5_000 {
                return coach_invalid("rest duration_ms must be at least 5000");
            }
            if spec.duration_ms >= spec.every_ms {
                return coach_invalid("rest duration_ms must be less than rest every_ms");
            }
            Some((spec.every_ms, spec.duration_ms))
        }
    };
    let windows = rest_windows(rest_plan, request.duration_ms);
    let notes = plan_notes(
        &request.beats_ms,
        request.duration_ms,
        request.difficulty,
        request.seed,
        &windows,
    );
    if notes.is_empty() {
        return coach_invalid(
            "the beat grid and rest cadence leave no notes: the session would be all silence",
        );
    }

    // Resolve and validate the lanes; build each lane's spec.
    let mut loads: Vec<Value> = Vec::new();
    let mut bindings: Vec<Value> = Vec::new();
    let mut targets: Vec<(String, Function)> = Vec::new();
    for (index, lane) in request.lanes.iter().enumerate() {
        let binding_id = format!("lane{}", index + 1);
        let spec_id = format!("{}-{binding_id}", request.id);
        if lane.device.is_empty()
            || lane.device.len() > 128
            || lane.device.chars().any(char::is_control)
        {
            return coach_invalid(format!(
                "lane {}: device id must be 1..=128 bytes without control characters",
                index + 1
            ));
        }
        let (function, load) = match lane.kind {
            LaneKind::Intensity => {
                let name = lane.function.as_deref().unwrap_or("Vibrate");
                let function = Function::parse(name)?;
                if function == Function::StrokePosition {
                    return coach_invalid(format!(
                        "lane {}: StrokePosition is a position function, not an intensity function",
                        index + 1
                    ));
                }
                if function.gate_feature().is_none() {
                    return coach_invalid(format!(
                        "lane {}: {} is not a gate-feature function; an intensity lane names one (Vibrate, Rotate, Oscillate, Suction, AirPulse, Inflate, Thrusting via StrokeSpeed, Pump via Inflate)",
                        index + 1,
                        function.as_str()
                    ));
                }
                if lane.calibration.is_some() {
                    return coach_invalid(format!(
                        "lane {}: calibration belongs to a depth lane",
                        index + 1
                    ));
                }
                let spec = lane_pattern(&spec_id, function, &notes, &windows, request.duration_ms);
                (function, json!({"kind": "pattern", "spec": spec}))
            }
            LaneKind::Position => {
                if let Some(name) = &lane.function
                    && Function::parse(name)? != Function::StrokePosition
                {
                    return coach_invalid(format!(
                        "lane {}: a position lane's function is StrokePosition",
                        index + 1
                    ));
                }
                if lane.calibration.is_some() {
                    return coach_invalid(format!(
                        "lane {}: calibration belongs to a depth lane (a position lane takes no calibration)",
                        index + 1
                    ));
                }
                let spec = lane_pattern(
                    &spec_id,
                    Function::StrokePosition,
                    &notes,
                    &windows,
                    request.duration_ms,
                );
                (Function::StrokePosition, json!({"kind": "pattern", "spec": spec}))
            }
            LaneKind::Depth => {
                if let Some(name) = &lane.function
                    && Function::parse(name)? != Function::StrokePosition
                {
                    return coach_invalid(format!(
                        "lane {}: a depth lane's function is StrokePosition",
                        index + 1
                    ));
                }
                let Some(calibration) = &lane.calibration else {
                    return coach_invalid(format!(
                        "lane {}: a depth lane needs its calibration (the ache.depth/v1 calibration object)",
                        index + 1
                    ));
                };
                if !request
                    .duration_ms
                    .is_multiple_of(crate::provider_tcode::TCODE_FRAME_MS)
                {
                    return coach_invalid(format!(
                        "lane {}: a depth lane samples on the {} ms grid; duration {} ms is not a whole number of frames",
                        index + 1,
                        crate::provider_tcode::TCODE_FRAME_MS,
                        request.duration_ms
                    ));
                }
                let parsed: DepthCalibration =
                    serde_json::from_value(calibration.clone()).map_err(|e| {
                        AcheError::new(
                            ErrorCode::RequestInvalid,
                            format!("lane {}: invalid calibration: {e}", index + 1),
                        )
                    })?;
                if parsed.game_m.is_some() == parsed.body_height_m.is_some() {
                    return coach_invalid(format!(
                        "lane {}: calibration needs exactly one of game_m, body_height_m",
                        index + 1
                    ));
                }
                let game_length = parsed.game_length();
                let spec = lane_depth(
                    &spec_id,
                    calibration,
                    game_length,
                    &notes,
                    &windows,
                    request.duration_ms,
                );
                (Function::StrokePosition, json!({"kind": "depth", "spec": spec}))
            }
        };
        let target = (lane.device.clone(), function);
        if targets.contains(&target) {
            return coach_invalid(format!(
                "two lanes drive {} on {}: one source per device function",
                function.as_str(),
                lane.device
            ));
        }
        targets.push(target);
        // Self-validation through the real validators: a bundle the
        // library would refuse is a generator bug, refused here.
        match load["kind"].as_str() {
            Some("pattern") => {
                let pattern = Pattern::from_json(&load["spec"])?;
                if pattern.total_ms() != request.duration_ms {
                    return coach_invalid(format!(
                        "lane {}: generated pattern totals {} ms, not the session's {} ms",
                        index + 1,
                        pattern.total_ms(),
                        request.duration_ms
                    ));
                }
            }
            Some("depth") => {
                let compiled = depth_pattern(&load["spec"])?;
                let expected = request.duration_ms - crate::provider_tcode::TCODE_FRAME_MS;
                if compiled.total_ms() != expected {
                    return coach_invalid(format!(
                        "lane {}: generated depth spec compiles to {} ms, not {expected} ms",
                        index + 1,
                        compiled.total_ms()
                    ));
                }
            }
            _ => unreachable!("the generator emits pattern and depth loads only"),
        }
        loads.push(load);
        bindings.push(json!({
            "id": binding_id,
            "device": lane.device,
            "function": function.as_str(),
            "source": {"pattern": spec_id},
        }));
    }

    let session = json!({
        "format": SESSION_FORMAT,
        "id": request.id,
        "duration_ms": request.duration_ms,
        "seed": request.seed,
        "bindings": bindings,
    });
    // Structural validation of the session spec (the full compile —
    // devices, capabilities, the freeze — is the server's, at load).
    let _: SessionSpec = serde_json::from_value(session.clone()).map_err(|e| {
        AcheError::new(
            ErrorCode::RequestInvalid,
            format!("generated session is structurally invalid: {e}"),
        )
    })?;
    loads.push(json!({"kind": "session", "spec": session}));

    let ends = phase_ends(request.duration_ms);
    let phases_json: Vec<Value> = [
        (Phase::WarmUp, 0, ends[0]),
        (Phase::Build, ends[0], ends[1]),
        (Phase::Climax, ends[1], ends[2]),
        (Phase::CoolDown, ends[2], ends[3]),
    ]
    .iter()
    .map(|(phase, start, end)| {
        json!({"kind": phase_name(*phase), "start_ms": start, "end_ms": end})
    })
    .collect();
    Ok(json!({
        "format": BUNDLE_FORMAT,
        "id": request.id,
        "duration_ms": request.duration_ms,
        "difficulty": request.difficulty,
        "seed": request.seed,
        "phases": phases_json,
        "rests": windows
            .iter()
            .map(|&(start, end)| json!({"start_ms": start, "duration_ms": end - start}))
            .collect::<Vec<_>>(),
        "notes": notes
            .iter()
            .map(|note| json!({"at_ms": note.at_ms, "level": note.level}))
            .collect::<Vec<_>>(),
        "loads": loads,
        "breath": breath_track(&format!("{}-breath", request.id), request.duration_ms),
    }))
}

/// Generate a coach bundle from an `ache.coach/v1` request JSON
/// value. The bundle's `loads` are ordinary `ache_program_load`
/// arguments, in order (patterns and depth specs first, the
/// session last); its `breath` is display data for a companion or
/// GUI, never a program spec.
pub fn generate(request: &Value) -> std::result::Result<Value, CoachError> {
    Ok(build_bundle(request)?)
}

// --------------------------------------------------------------- tests

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decide::AxisLimit;
    use crate::session::tests::{devices, replay};
    use crate::session::{CompiledSession, Library};

    fn beats_every(step: u64, duration: u64) -> Vec<u64> {
        (0..duration).step_by(step as usize).collect()
    }

    /// Two pattern lanes, rests at [45 s, 55 s) and [90 s, 100 s).
    fn base_request() -> Value {
        json!({
            "format": COACH_FORMAT,
            "id": "evening-coach",
            "duration_ms": 120_000,
            "difficulty": 2,
            "seed": 7,
            "beats_ms": beats_every(500, 120_000),
            "rest": {"every_ms": 45_000, "duration_ms": 10_000},
            "lanes": [
                {"device": "buttplug:0", "kind": "intensity", "function": "Vibrate"},
                {"device": "tcode:0", "kind": "position"}
            ]
        })
    }

    fn depth_request() -> Value {
        json!({
            "format": COACH_FORMAT,
            "id": "depth-coach",
            "duration_ms": 120_000,
            "difficulty": 3,
            "seed": 11,
            "beats_ms": beats_every(500, 120_000),
            "rest": {"every_ms": 45_000, "duration_ms": 10_000},
            "lanes": [{
                "device": "tcode:0",
                "kind": "depth",
                "calibration": {
                    "model_m": 0.13, "player_m": 0.13, "game_m": 0.13,
                    "stroke_m": 0.13, "mode": "absolute"
                }
            }]
        })
    }

    fn notes_of(bundle: &Value) -> Vec<(u64, u8)> {
        bundle["notes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| (n["at_ms"].as_u64().unwrap(), n["level"].as_u64().unwrap() as u8))
            .collect()
    }

    fn library_from(bundle: &Value) -> Library {
        let mut lib = Library::default();
        for load in bundle["loads"].as_array().unwrap() {
            match load["kind"].as_str().unwrap() {
                "pattern" => {
                    let p = Pattern::from_json(&load["spec"]).unwrap();
                    lib.patterns.insert(p.id().to_string(), p);
                }
                "depth" => {
                    let p = depth_pattern(&load["spec"]).unwrap();
                    lib.patterns.insert(p.id().to_string(), p);
                }
                _ => {}
            }
        }
        lib
    }

    fn session_spec_of(bundle: &Value) -> &Value {
        let loads = bundle["loads"].as_array().unwrap();
        let last = loads.last().unwrap();
        assert_eq!(last["kind"], "session");
        &last["spec"]
    }

    fn axis_limits() -> [AxisLimit; 6] {
        [AxisLimit {
            min: 0,
            max: 100,
            max_step: 100,
        }; 6]
    }

    // --- validation -------------------------------------------------

    #[test]
    fn bundle_loads_and_compiles_against_fixture_devices() {
        let bundle = generate(&base_request()).unwrap();
        assert_eq!(bundle["format"], BUNDLE_FORMAT);
        let loads = bundle["loads"].as_array().unwrap();
        assert_eq!(loads.len(), 3);
        assert_eq!(loads[0]["kind"], "pattern");
        assert_eq!(loads[1]["kind"], "pattern");
        for load in &loads[..2] {
            let pattern = Pattern::from_json(&load["spec"]).unwrap();
            assert_eq!(pattern.total_ms(), 120_000);
        }
        let lib = library_from(&bundle);
        let compiled = CompiledSession::compile(session_spec_of(&bundle), &lib, &devices()).unwrap();
        assert_eq!(compiled.duration_ms, 120_000);
        assert_eq!(compiled.lanes.len(), 2);
    }

    #[test]
    fn notes_obey_the_arc_law() {
        let bundle = generate(&base_request()).unwrap();
        let notes = notes_of(&bundle);
        assert!(!notes.is_empty());
        let beats: std::collections::BTreeSet<u64> =
            beats_every(500, 120_000).into_iter().collect();
        let ends = phase_ends(120_000);
        let windows = [(45_000, 55_000), (90_000, 100_000)];
        for &(at, level) in &notes {
            assert!(beats.contains(&at), "note at {at} is not on a beat");
            assert!((1..=3).contains(&level), "note level {level}");
            if at < ends[0] {
                assert!(level <= 2, "warm-up note at {at} drew level {level}");
            }
            assert!(!rested(&windows, at), "note at {at} inside a rest window");
        }
        for pair in notes.windows(2) {
            let (a, la) = pair[0];
            let (b, lb) = pair[1];
            let step = i32::from(lb) - i32::from(la);
            let climax_entry =
                phase_at(&ends, b) == Phase::Climax && phase_at(&ends, a) != Phase::Climax;
            assert!(
                step.abs() <= 1 || (climax_entry && step == 2),
                "notes {a} (level {la}) -> {b} (level {lb}) step by {step}"
            );
        }
    }

    #[test]
    fn tier_one_draws_level_three_only_in_the_climax() {
        let mut request = base_request();
        request["difficulty"] = json!(1);
        let bundle = generate(&request).unwrap();
        let ends = phase_ends(120_000);
        for (at, level) in notes_of(&bundle) {
            if level == 3 {
                assert!(
                    (ends[1]..ends[2]).contains(&at),
                    "tier-1 level-3 note at {at}, outside the climax"
                );
            }
        }
    }

    #[test]
    fn phases_partition_the_session_and_sum_to_the_whole() {
        for duration in [30_000u64, 90_001, 123_457, 1_800_000] {
            let mut request = base_request();
            request["duration_ms"] = json!(duration);
            request["beats_ms"] = json!(beats_every(1_000, duration));
            request["rest"] = Value::Null;
            let bundle = generate(&request).unwrap();
            let phases = bundle["phases"].as_array().unwrap();
            assert_eq!(phases.len(), 4);
            let mut expect_start = 0u64;
            for (i, phase) in phases.iter().enumerate() {
                assert_eq!(phase["start_ms"].as_u64().unwrap(), expect_start);
                let end = phase["end_ms"].as_u64().unwrap();
                let nominal = [15i128, 40, 25, 20][i];
                let len = i128::from(end) - i128::from(expect_start);
                assert!(
                    (len * 100 - nominal * i128::from(duration)).abs() <= 200,
                    "phase {i} of {duration} ms runs {len} ms, nominal {nominal}%"
                );
                expect_start = end;
            }
            assert_eq!(expect_start, duration, "the phases must sum to the session");
        }
    }

    #[test]
    fn generation_is_deterministic() {
        let a = generate(&base_request()).unwrap();
        let b = generate(&base_request()).unwrap();
        assert_eq!(a, b);
        assert_eq!(a.to_string(), b.to_string());
    }

    #[test]
    fn rest_segments_are_zero_in_the_generated_pattern() {
        let bundle = generate(&base_request()).unwrap();
        let pattern = Pattern::from_json(&bundle["loads"][0]["spec"]).unwrap();
        let samples = pattern.sample(250, 0);
        for (k, value) in samples.iter().enumerate() {
            let t = k as u64 * 250;
            if (45_000..55_000).contains(&t) || (90_000..100_000).contains(&t) {
                assert_eq!(*value, 0, "sample at {t} ms inside a rest reads {value}");
            }
        }
        assert!(
            samples.iter().any(|v| *v > 0),
            "the lane is not all zero outside the rests"
        );
    }

    #[test]
    fn breath_track_tiles_the_session() {
        let bundle = generate(&base_request()).unwrap();
        let breath = &bundle["breath"];
        assert_eq!(breath["format"], BREATH_FORMAT);
        let segments = breath["segments"].as_array().unwrap();
        let mut t = 0u64;
        let mut inhale = true;
        for segment in segments {
            assert_eq!(segment["start_ms"].as_u64().unwrap(), t);
            assert_eq!(
                segment["kind"].as_str().unwrap(),
                if inhale { "inhale" } else { "exhale" }
            );
            let len = segment["duration_ms"].as_u64().unwrap();
            assert!(len >= 1 && len <= if inhale { 4_000 } else { 6_000 });
            t += len;
            inhale = !inhale;
        }
        assert_eq!(t, 120_000);
    }

    #[test]
    fn depth_lane_compiles_to_the_calibrated_curve() {
        let bundle = generate(&depth_request()).unwrap();
        assert_eq!(bundle["loads"][0]["kind"], "depth");
        let compiled = depth_pattern(&bundle["loads"][0]["spec"]).unwrap();
        assert_eq!(compiled.total_ms(), 120_000 - 20);
        let samples = compiled.sample(20, 0);
        // Deep inside the first rest window the depth is disengaged.
        for (offset, value) in samples.iter().skip(2_500).take(200).enumerate() {
            assert_eq!(*value, 0, "sample {} inside the rest", 2_500 + offset);
        }
        // A note's plateau reads its level percent of the travel.
        let notes = notes_of(&bundle);
        let &(at, level) = notes
            .iter()
            .find(|(_, level)| *level >= 2)
            .expect("a tier-3 grid draws a level >= 2 note");
        let expect = LEVEL_PERCENTS[(level - 1) as usize];
        assert_eq!(samples[((at + 40) / 20) as usize], expect);
        // And the bundle's session compiles against the fixture SR6.
        let lib = library_from(&bundle);
        let session = CompiledSession::compile(session_spec_of(&bundle), &lib, &devices()).unwrap();
        assert_eq!(session.lanes.len(), 1);
        assert_eq!(session.lanes[0].function, Function::StrokePosition);
    }

    #[test]
    fn replay_runs_the_generated_program_to_completion() {
        let bundle = generate(&base_request()).unwrap();
        let lib = library_from(&bundle);
        let compiled =
            CompiledSession::compile(session_spec_of(&bundle), &lib, &devices()).unwrap();
        let report = replay(&compiled, 20, &[], axis_limits());
        // A coach program is authored to fill its session exactly,
        // so the run ends at the duration bound (a program shorter
        // than its session would end "complete" instead).
        assert_eq!(report.stop_reason, "session_duration");
        assert!(
            report
                .lines
                .iter()
                .any(|l| l.contains("buttplug:0") && !l.ends_with("Vibrate:0")),
            "the intensity lane drove non-zero output"
        );
        for line in &report.lines {
            let mut parts = line.splitn(3, ' ');
            let t: u64 = parts.next().unwrap().parse().unwrap();
            let device = parts.next().unwrap();
            let wire = parts.next().unwrap_or("");
            if (45_000..55_000).contains(&t) {
                if device == "buttplug:0" {
                    assert_eq!(wire, "Vibrate:0", "rest line {line}");
                }
                if device == "tcode:0" {
                    assert!(wire.starts_with("L00000"), "rest line {line}");
                }
            }
        }
        assert!(
            report
                .lines
                .iter()
                .any(|l| l.starts_with("45000 buttplug:0 Vibrate:0")),
            "the intensity lane is zeroed at the rest transition"
        );
    }

    // --- adversarial --------------------------------------------------

    #[test]
    fn replay_refuses_an_over_ceiling_generated_level_whole() {
        let mut request = base_request();
        request["difficulty"] = json!(3);
        let bundle = generate(&request).unwrap();
        let lib = library_from(&bundle);
        let compiled =
            CompiledSession::compile(session_spec_of(&bundle), &lib, &devices()).unwrap();
        // Ceiling 10: level 1 (35% of 20 = 7) passes; level 2
        // (65% of 20 = 13) is over — the gate refuses it whole and
        // the run halts at that emission, emitting nothing after.
        let report = replay(&compiled, 10, &[], axis_limits());
        assert!(
            report.stop_reason.starts_with("gate_denied"),
            "{}",
            report.stop_reason
        );
        assert!(
            report.stop_reason.contains("over_ceiling"),
            "{}",
            report.stop_reason
        );
        let mut saw_level_one = false;
        for line in &report.lines {
            if let Some((_, strength)) = line.split_once("Vibrate:") {
                let strength: i64 = strength.trim().parse().unwrap();
                assert!(strength <= 10, "emitted line {line} is over the ceiling");
                saw_level_one |= strength == 7;
            }
        }
        assert!(saw_level_one, "level-1 output ran before the refusal");
    }

    #[test]
    fn bad_requests_are_refused_by_name() {
        let cases: Vec<(&str, Value)> = vec![
            ("wrong format", {
                let mut r = base_request();
                r["format"] = json!("ache.coach/v2");
                r
            }),
            ("id with a space", {
                let mut r = base_request();
                r["id"] = json!("bad id");
                r
            }),
            ("id too long for derived spec ids", {
                let mut r = base_request();
                r["id"] = json!("a".repeat(60));
                r
            }),
            ("difficulty 0", {
                let mut r = base_request();
                r["difficulty"] = json!(0);
                r
            }),
            ("difficulty 4", {
                let mut r = base_request();
                r["difficulty"] = json!(4);
                r
            }),
            ("duration under the minimum", {
                let mut r = base_request();
                r["duration_ms"] = json!(29_999);
                r
            }),
            ("duration over the pattern bound", {
                let mut r = base_request();
                r["duration_ms"] = json!(1_800_001);
                r
            }),
            ("empty beat grid", {
                let mut r = base_request();
                r["beats_ms"] = json!([]);
                r
            }),
            ("out-of-order beats", {
                let mut r = base_request();
                r["beats_ms"][10] = json!(0);
                r
            }),
            ("duplicate beats", {
                let mut r = base_request();
                let dup = r["beats_ms"][10].clone();
                r["beats_ms"][11] = dup;
                r
            }),
            ("beat at the session end", {
                let mut r = base_request();
                let n = r["beats_ms"].as_array().unwrap().len();
                r["beats_ms"][n - 1] = json!(120_000);
                r
            }),
            ("unknown field", {
                let mut r = base_request();
                r["surprise"] = json!(true);
                r
            }),
            ("no lanes", {
                let mut r = base_request();
                r["lanes"] = json!([]);
                r
            }),
            ("two lanes on one device function", {
                let mut r = base_request();
                r["lanes"] = json!([
                    {"device": "buttplug:0", "kind": "intensity", "function": "Vibrate"},
                    {"device": "buttplug:0", "kind": "intensity", "function": "Vibrate"}
                ]);
                r
            }),
            ("intensity lane on a tcode-only axis", {
                let mut r = base_request();
                r["lanes"][0]["function"] = json!("Twist");
                r
            }),
            ("intensity lane on the position function", {
                let mut r = base_request();
                r["lanes"][0]["function"] = json!("StrokePosition");
                r
            }),
            ("position lane naming another function", {
                let mut r = base_request();
                r["lanes"][1]["function"] = json!("Vibrate");
                r
            }),
            ("intensity lane carrying a calibration", {
                let mut r = base_request();
                r["lanes"][0]["calibration"] = json!({"model_m": 0.13});
                r
            }),
            ("rest as long as its cadence", {
                let mut r = base_request();
                r["rest"] = json!({"every_ms": 45_000, "duration_ms": 45_000});
                r
            }),
            ("rest cadence too tight", {
                let mut r = base_request();
                r["rest"] = json!({"every_ms": 10_000, "duration_ms": 5_000});
                r
            }),
            ("depth lane without calibration", {
                let mut r = depth_request();
                r["lanes"][0].as_object_mut().unwrap().remove("calibration");
                r
            }),
            ("depth lane off the 20 ms grid", {
                let mut r = depth_request();
                r["duration_ms"] = json!(30_010);
                r["beats_ms"] = json!(beats_every(500, 30_010));
                r
            }),
            ("depth calibration with both length sources", {
                let mut r = depth_request();
                r["lanes"][0]["calibration"]["body_height_m"] = json!(1.7);
                r
            }),
        ];
        for (name, request) in cases {
            let error = generate(&request).unwrap_err();
            assert_eq!(error.code, "request_invalid", "case {name}: {error:?}");
        }
    }

    // --- wav analysis -------------------------------------------------

    fn wav_pcm16(sample_rate: u32, channels: u16, samples: &[i16]) -> Vec<u8> {
        let data_len = (samples.len() * 2) as u32;
        let mut out = Vec::new();
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&(36 + data_len).to_le_bytes());
        out.extend_from_slice(b"WAVE");
        out.extend_from_slice(b"fmt ");
        out.extend_from_slice(&16u32.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&channels.to_le_bytes());
        out.extend_from_slice(&sample_rate.to_le_bytes());
        out.extend_from_slice(&(sample_rate * 2 * u32::from(channels)).to_le_bytes());
        out.extend_from_slice(&(2 * channels).to_le_bytes());
        out.extend_from_slice(&16u16.to_le_bytes());
        out.extend_from_slice(b"data");
        out.extend_from_slice(&data_len.to_le_bytes());
        for sample in samples {
            out.extend_from_slice(&sample.to_le_bytes());
        }
        out
    }

    fn click_train() -> Vec<u8> {
        let mut samples = vec![0i16; 8_000 * 4];
        for burst_start_ms in [500usize, 1_500, 2_500, 3_500] {
            let start = burst_start_ms * 8;
            for i in 0..320 {
                samples[start + i] = if i.is_multiple_of(2) { 20_000 } else { -20_000 };
            }
        }
        wav_pcm16(8_000, 1, &samples)
    }

    #[test]
    fn wav_analysis_finds_a_click_train() {
        let analysis = analyse_wav(&click_train()).unwrap();
        assert_eq!(analysis.duration_ms, 4_000);
        assert_eq!(analysis.sample_rate, 8_000);
        assert_eq!(analysis.beats_ms.len(), 4, "{:?}", analysis.beats_ms);
        for (got, want) in analysis.beats_ms.iter().zip([500, 1_500, 2_500, 3_500]) {
            assert!(
                (*got as i64 - want).abs() <= 60,
                "onset at {got}, expected near {want}"
            );
        }
    }

    #[test]
    fn wav_analysis_of_silence_and_of_a_steady_tone() {
        let silence = analyse_wav(&wav_pcm16(8_000, 1, &vec![0i16; 32_000])).unwrap();
        assert!(silence.beats_ms.is_empty());
        assert_eq!(silence.duration_ms, 4_000);
        let tone: Vec<i16> = (0..16_000)
            .map(|i| {
                (0.5 * 32_767.0 * (2.0 * std::f64::consts::PI * 440.0 * i as f64 / 8_000.0).sin())
                    as i16
            })
            .collect();
        let tone = analyse_wav(&wav_pcm16(8_000, 1, &tone)).unwrap();
        assert_eq!(tone.beats_ms.len(), 1, "{:?}", tone.beats_ms);
        assert!(tone.beats_ms[0] < 100, "the tone's start is its only onset");
    }

    #[test]
    fn wav_refusals() {
        assert_eq!(
            analyse_wav(b"this is not a wav file at all").unwrap_err().code,
            "request_invalid"
        );
        let mut float_wav = click_train();
        float_wav[20] = 3; // fmt audio_format: IEEE float
        assert!(analyse_wav(&float_wav).is_err());
        let mut wide_wav = click_train();
        wide_wav[32] = 3; // block align 3
        wide_wav[34] = 24; // bits per sample 24
        assert!(analyse_wav(&wide_wav).is_err());
        let mut truncated = click_train();
        let keep = truncated.len() - 1_000;
        truncated.truncate(keep);
        assert!(analyse_wav(&truncated).is_err());
    }

    #[test]
    fn an_analysed_grid_feeds_the_generator() {
        let analysis = analyse_wav(&click_train()).unwrap();
        let request = json!({
            "format": COACH_FORMAT,
            "id": "from-audio",
            "duration_ms": 60_000,
            "difficulty": 1,
            "seed": 3,
            "beats_ms": analysis.beats_ms,
            "lanes": [{"device": "buttplug:0", "kind": "intensity", "function": "Vibrate"}]
        });
        let bundle = generate(&request).unwrap();
        let notes = notes_of(&bundle);
        assert!(!notes.is_empty());
        for (at, _) in &notes {
            assert!(analysis.beats_ms.contains(at));
        }
    }
}
