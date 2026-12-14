# ache — unified haptics server — evaluation and modular plan (D-1261)

**Status: DRAFT for the Owner's gate. Nothing here is built, and
nothing in this repository was changed except this file.** Written
2026-11-10. Gate numbers are proposals; a plan never declares a
keeper.

**Evidence basis.** Read at `8c9894b` (2026-11-04; 18 commits,
40 tracked files). **Read, not run**: no build, test or
playthrough was executed for this plan, so every state claim below
is the repository's own statement unless marked *seen* (a file was
opened and the fact is in it).

**The template referred to** is the studio template, `phorge`
repo, `docs/STUDIO-TEMPLATE.md` (stages T0–T9; a ❄ freeze point is
where a proposal becomes hashed data). The quality target is the
estate's bar library — all seven families — measured, when the
instrument exists, by the motion-study instrument (fathom plan
§6). No title is claimed to be at the bar by this document.

## What it is

The estate's haptics MCP server (Rust, in `mcp/`): one gated tool
surface over two device routes, plus the integration planning
around it. Per the README the repository holds no credentials.

## Where it stands

| Fact | Basis |
|---|---|
| Roadmap boxes: 15 done / 9 open | seen |
| First open items: inspector conformance evidence, a two-client matrix, declared-vs-detected access check | seen |
| **Not connected in this session's client config** — it was one of four servers a commission named that could not be probed | session |

## Phorge path

A tool, not a title: Axis 9 class D3 (exempt). It serves titles on
the rhythm kit and any title with device sync.

## How the studio template applies

It is a T7 / runtime seat: device patterns are *data frozen at T5*
(a timing table), played at runtime. The template needs from it a
pattern format that is hash-stable and a dry-run mode that writes
the schedule to a file instead of a device, so sync can be gated
silently and without hardware.

## Extraction lessons it consumes

The audio-timing track (instrument S12) and the eleven
device-timing scripts noted in the originals census — as timing
measurements only.

## Modules

- **H1 — Close the three open conformance items** on its own roadmap.
- **H2 — Connect it** to the fleet client config (a request, not a
  change made here).
- **H3 — Pattern format + file dry-run**, with event-to-frame error
  ≤ 1 frame at 60 Hz as the proposed gate (lumen plan A6).
- **H4 — Safety**: stop is always immediate and never gated; a test
  proves it.

**Pick-up order.** H1, H4, H2, H3.
