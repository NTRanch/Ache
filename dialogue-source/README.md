# ache-dialogue-source — the dialogue/stage event source (P2)

A satellite beside `companion/`, never inside the ache server. It
consumes the conversational turn loop's discrete moments and emits
`ache.game/v1` events over the game socket as one pre-registered
source, joining the speaking character to her existing canon
haptic profile:

- `pulse` named `reply.delivered` on reply delivery — exactly one
  bounded pulse (300 ms, shaped) per delivered reply, carrying the
  character's current stage level;
- `set` named `stage` holding the character's current stage level
  — emitted on every stage transition and, in live socket mode,
  refreshed every 250 ms (inside ache's 500 ms silence window).

Stage state is owned here, companion-side: the script's stage
transitions move the character; the source emits the current
stage's level. It decides no intensities — mappings in ache's
config cap the levels and ache's `decide()` gates every emission.
Gain and ceiling are ache config's, never this satellite's
options; a level above the source's registered `ceiling_percent`
is refused by ache (`over_ceiling`), never clamped, and this
satellite is built to be refused exactly that way.

## The stage arc and its levels

The vocabulary is ache's existing five-stage arc — the arc every
`ache.pattern/v1` character profile is authored from. Levels are
anchored in Lana's canon profile (`examples/characters/lana.json`,
Kama PROFILES §13), whose block tops/bottoms span 12..=95:

| Stage | Level | Canon anchor in Lana's profile |
|---|---|---|
| composed | 0.25 | opening held band 25..=35 (Osci sine bottom 25, Domi sine bottom 30, Lush worn-from-first-frame top 35) |
| warming | 0.50 | mid-build ~50 (sine tops 60/65 over bottoms 35/40) |
| aroused | 0.75 | upper build 80..=85 (square/sine tops) |
| peak | 0.95 | the profile's own maximum top, 95 (Domi lead square) |
| afterglow | 0.15 | release section falling to 12..=30 (final square top 12) |

## Script format

One flat JSON object per line (`#` comments and blank lines are
skipped); `at_ms` strictly increasing:

```jsonl
{"at_ms": 100, "moment": "stage_transition", "stage": "warming"}
{"at_ms": 400, "moment": "user_spoke"}
{"at_ms": 900, "moment": "reply_delivered"}
```

Moments are the T0 census's F2 turn-loop moments: `user_spoke`
(the push-to-talk window closed — consumed, no event of its own),
`reply_delivered` (playback completed — one pulse),
`stage_transition` with one of the five stage names (one `set`).
Unknown moments/stages and non-monotonic scripts are refused by
name (`unknown_moment`, `unknown_stage`, `script_not_monotonic`).

## Surfaces (dual-usability)

```sh
# Code surface: deterministic render, inspectable / diffable / replayable
ache-dialogue-source --script moments.jsonl --source lana-dialogue --out stream.jsonl

# Live surface: real-time stream to ache's game socket
ache-dialogue-source --script moments.jsonl --source lana-dialogue \
    --socket /run/user/1000/ache-game.sock
```

Operator artefacts for Lana live in the repo's `examples/`:
`ache-dialogue-lana.toml` (the `[game]` config registering this
source and its mappings), `dialogue-lana-session.json` (an
`ache.session/v1` binding Lana's three canon pattern lanes, so a
session run carries her profile while this source modulates the
mapped devices), and `dialogue-lana-script.jsonl` (an example
turn script).

## Provenance

The turn-loop moment shape (user spoke → reply → reply delivered,
strictly half-duplex) is adapted from **Project Riko
(rayenfeng/riko_project), MIT, © 2025 Rayen Feng**, credited as
the behaviour specification (Riko→Ache adaptation programme,
design of record: REVIEW.md §5 P2). The estate code is
estate-authored Rust at ache's seams. Riko's sample avatar and
sample voice are fixture-only and appear nowhere here.
