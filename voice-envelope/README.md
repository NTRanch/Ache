# ache-voice-envelope — the P1 voice-envelope rumble bridge

A satellite bridge beside `companion/` in the ache repo (never
inside the server; the server is unchanged by this tranche). It
reads a TTS WAV, computes Riko's speech-amplitude envelope
pre-playback — windowed RMS over a fixed 42.67 ms window, an
auto-normalizing decaying peak tracker, and smoothing, with the
per-second constants of the T0 census evaluated at the stream
tick — and streams heavy/light motor values to ache's rumble
socket as a pre-registered `ache.rumble/v1` source.

## Provenance

The envelope mechanism is adapted from **Project Riko**
(rayenfeng/riko_project), **MIT, © 2025 Rayen Feng**, credited as
the *behaviour specification* of record. The estate code here is
estate-authored Rust, gated against the independently computed
ground-truth curves of the T0 behaviour census
(`riko-ache-adaptation-20261205/T0-REPORT.md`, fixtures F1) —
never against Riko's own output alone and never against this
bridge's self-report. Riko's sample avatar and sample voice are
fixture-inputs only and are never shipped.

## Use

By hand, the whole surface is: declare the source in ache config
(see `examples/ache-voice-envelope.toml` in the ache repo), start
ache, then

```sh
cargo run --release -p ache-voice-envelope -- \
  --wav clip.wav --source riko-voice \
  --socket /run/user/1000/ache-rumble.sock
```

For inspection or replay, `--out stream.jsonl` writes the exact
event stream to a file instead of a socket.

## Law the bridge carries

- **Stream rate ≥ 60 Hz** (default 120 Hz). T0's per-second
  restatement — `decay(dt) = 0.995^(60·dt)` (τ = 3.325 s),
  `alpha(dt) = 1 − 0.5^(60·dt)` (τ = 24.0 ms), fixed 42.67 ms
  analysis window — passes at 120 Hz and 60 Hz and fails at
  30 Hz and slower. Rates below 60 Hz are refused by name
  (`rate_below_floor`). The rate is the bridge's own stream rate,
  not the ache session tick.
- **No gain, no ceiling here.** Both live in ache config (the
  `[[rumble.source]]` entry). An envelope value above the
  source's registered `ceiling_percent` is refused by ache with
  `over_ceiling` — refused, never clamped — and this bridge is
  built to be refused: it emits the true envelope, unscaled.
- **Silence is ache's law.** At end of clip the bridge simply
  disconnects; a source silent for more than 500 ms decays to
  zero on ache's receive clock.
- **Determinism.** The conditioner is pure over audio + stream
  clock: same WAV → byte-identical event stream.
- Nothing bypasses `decide()`: every value this bridge emits
  reaches a device only as an ordinary rumble intent through
  ache's one gate, and only while the master is armed.
