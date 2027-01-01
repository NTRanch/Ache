# `ache.game/v1` — game-event input surface (reference annex)

Moved verbatim from SKILL.md (2026-12-24, maintenance-suite SKILL_TOO_LONG cure). The section below is the original text, unedited.
## `ache.game/v1` — the game-event input surface

Source of record: `mcp/src/game.rs` (spec id `ache.game/v1`).
Like `ache.rumble/v1`, this is an *input* direction, not new
tools: pre-registered game sources stream named events, and the
router turns them into ordinary function intents that pass the
same `decide()` gate at the session tick. It is **off by
default** (`[game] enabled = false`); even when on, nothing
reaches a device unless the master is explicitly armed. An
unregistered source cannot speak at all — unauthenticated
auto-discovery / accept-any-endpoint pairing is refused by
construction (`unregistered_source`).

**Registering game sources (config only).** Sources and
mappings exist only in the server TOML — a game cannot register
itself at runtime:

- `[game]` — `enabled` (default false), `tick_ms`
  (100..=1000, default 100), `socket` (absolute Unix socket
  path; events arrive one JSON object per line).
- `[[game.source]]` (≤16) — `id` (1..=64 bytes, unique),
  `gain_percent` (1..=500, default 100), `ceiling_percent`
  (0..=100, default 100 — the highest event value this source
  may send; above it is `over_ceiling`, refused, never clamped).
- `[[game.map]]` (≤64) — `source`, `event`, `kind`, `device`
  (unified id), `function` (one of `Vibrate`, `Rotate`,
  `Oscillate`, `Suction`, `Thrusting`, `Fingering`, `Pump`,
  `Stroke`, `Depth`), `max_strength` (0..=20, default 20), and
  for `threshold_stop` only, `threshold_percent`. A mapping the
  operator did not declare does not fire — per-act/per-zone
  routing *is* which mappings exist. Enabling `[game]` with no
  mappings refuses the config. Ready-made adapter profiles ship
  in `examples/game-profiles/` (rhythm, damage-pulse,
  scene-sync, position-sync, assigned-binding); the config test
  requires all five to parse and enable.

**Event kinds.** Each event carries `spec`, `source`, `kind`,
`name`, `value` (0..=1), `t_ms`; lines over 1024 bytes, unknown
kinds, stale timestamps, and out-of-range values are refused by
name (`malformed_event`, `value_out_of_range`,
`stale_timestamp`, `tick_too_fast`, `game_disabled`) and a
refused event changes no state.

- `pulse` — a named discrete event (rhythm hit, damage taken):
  one bounded output per event, capped by the mapping's
  `max_strength`.
- `set` — continuous state sync: a named channel holds a level,
  set-and-hold; held outputs are re-emitted inside the refresh
  window (500 ms).
- `position` — a 0..1 position mapped onto a function's scale
  inside the mapping's `max_strength` travel window (the same
  treatment the gate gives TCode travel windows).
- `threshold_stop` — the fail-closed interlock: mapped outputs
  are forced to zero **unless** a fresh reading affirmatively
  reports the channel below the mapped `threshold_percent`. No
  reading, a stale reading, or a refused reading asserts
  nothing, so the output stays stopped. This is a stop
  condition, never a start condition.

**Silence and durations.** A held channel silent for more than
500 ms (`SILENCE_DECAY_MS`) decays to zero, and a threshold
reading is forgotten on the same clock — ache's own receive
clock, not the sender's. Emission happens only at the tick,
only through `decide()`, each output bounded: held outputs ride
the 1000 ms refresh duration.

**Sub-second pulse durations.** A `pulse` may shape its own
duration with `duration_ms` in **1..=3_600_000 ms** — sub-second
pulses included (HEAD `a2012a6`). Zero is refused by name
(`duration_out_of_range`): zero would be indefinite output,
which does not exist here. `duration_ms` on any other kind is
refused at ingest. An unshaped pulse rides the bounded refresh
duration like every held output.

**Character haptic profiles.** One profile per character, as
data: `ache.pattern/v1` specs in `examples/characters/` (18
files: Vivienne, Kaisa, Valentina, Maren, Yuna, Katya, Manon,
Zuzana, Cordelia, Sadie, Prima, Sloane, Lana, Alma, Lux, Piper,
Umbra, Solenne), each authored from the character's canon kink
profile — her stage arc (composed → warming → aroused → peak →
afterglow) translated into intensity curves on the device
classes her canon names. Characters with no canon kink profile
ship no file: **canon or nothing — never invent a kink to fill
a roster.** Use: `ache_program_load` (`kind: "pattern"`, the
spec object from the file's `patterns` array), then
`ache_program_run` on a device of the lane's class, or bind a
character's lanes in an operator-authored `ache.session/v1`
session. Profiles are data under the gate like every pattern:
loading never executes, every emitted value passes `decide()`
at run time, and a value that would scale over the ceiling is
refused, never clamped into compliance.
