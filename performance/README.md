# ache-performance — companion performance surface (P3)

Satellite crate beside `companion/` in the ache repo (never inside
the server; the ache server is unchanged by this tranche). It
carries two things for the desktop companion:

1. **The half-duplex performance handshake** (`Performance`): a
   clip is queued, the companion surface plays it and acknowledges
   completion, no new conversational input is taken while a clip
   is outstanding, and a bounded timeout — clip duration +
   `TIMEOUT_MARGIN_MS` (1 000 ms) — releases the turn if the
   surface never acknowledges. The margin's basis, against the T0
   F2 measurements, is stated in the crate docs.
2. **The shared envelope fan-out** (`FanOut`): the clip's voice
   envelope is computed once, companion-side, by the T1
   conditioner (`ache-voice-envelope`, consumed — not
   reimplemented), and the one artefact feeds both the companion
   surface's mouth channel and the P1 `ache.rumble/v1` source
   stream (rendered by the conditioner's own `render_stream`).

The companion reaches devices only through ache's MCP tool
surface and its `decide()` gate, as before; this crate has no
device path, no I/O, and no clock of its own (the caller injects
a monotonic millisecond clock). STOP is never routed through the
input hold: the companion's STOP law (sent on the click, before
any animation) outranks the handshake and cancels an outstanding
performance.

**Mouth channel, honestly named:** the companion's avatar surface
is pre-rendered animation strips (idle / finger-gun / look-yaw);
it carries no mouth or expression parameter, and none is claimed.
The mouth channel is a new envelope-driven Slint element on that
surface (a mouth bar under the figure, plus the status line's
performance state), driven by the same `FanOut.mouth` series that
feeds the rumble stream.

## Provenance

The handshake discipline (queue → poll → play → done, input
suspended mid-clip, bounded completion timeout) is adapted from
**Project Riko (rayenfeng/riko_project), MIT, © 2025 Rayen Feng**,
credited as the behaviour specification, and pinned by the
programme's T0 census fixtures F2. The envelope mechanism is
T1's, itself adapted from the same specification. The estate code
is estate-authored Rust. Riko's sample avatar and sample voice
are fixture-only and appear nowhere in this crate. No VRM is
imported (platform D-3 HOLD stands): the avatar surface is the
companion's existing Lana presentation.

## Surfaces (dual-usability)

- Code: the pure `Performance` / `FanOut` library + this crate's
  CLI (`ache-performance --wav … --mouth-out … --rumble-out …`),
  which renders both consumers' artefacts deterministically from
  one envelope computation for inspection and gate diffs.
- By hand: the companion itself — set `ACHE_COMPANION_CLIP` to a
  WAV and the Status panel gains a "Play voice clip" action;
  while the clip performs, the surface shows the mouth channel
  moving and names the input hold on its status line.
