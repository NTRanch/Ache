# Ache — agent instructions

Ache is NTRanch's unified haptics MCP server: one gated tool surface for using toys to satisfy your ache. It serves Lovense devices (the Standard API local Game Mode route, plus the opt-in Server API cloud route), Buttplug devices (an embedded in-process Buttplug server — no Intiface instance), XToys webhook routes (opt-in), and TCode multi-axis devices behind a single surface of 16 tools. The MCP name is `io.github.NTRanch/ache` (see `server.json`); version 1.6.1 at the evidence snapshot.

**Never brand anything "Buttplug"** in ache's own surfaces — Buttplug is the device layer's crate/protocol name in code and docs of record, not a product brand for ache.

## The safety contract — enforced in code, never weakened

This contract is the product. Every output on every provider passes through the one pure `decide()` gate, and cross-provider refusal parity is tested, not promised:

- Master toggle defaults **OFF**.
- Intensity ceiling is a refusal bound, not a clamp: an over-ceiling request is refused outright by `decide()`, fail-closed (Owner ruling 2026-11-29 — the gate no longer clamps). No outbound value is ever silently clamped into compliance.
- Stop is synchronous and callable in any state.
- Reconnect never resumes output.
- 5-second heartbeat watchdog.
- Android companion carries an in-app Arm/Disarm matching desktop behavior.

Any change that touches arming, ceilings, stop, watchdog, or `decide()` is safety work: it needs the mock-first test ladder green and explicit care, not a drive-by edit.

## Layout — independent crates, no workspace root

This is a multi-crate repo with **no workspace root** — `mcp/`, `companion/`, `gui/`, and `companion-android/` are independent crates. Build and test per crate.

- `mcp/` — the production code: the MCP server. Its README (`mcp/README.md`) is the server's own doc.
- `companion/`, `companion-android/` — companion apps; `gui/` — the GUI crate.
- `skills/ache-haptics/` — the agent skill for operating or developing ache (below).
- `docs/configuration.md` — the configuration reference; when the configuration surface changes, the README Quickstart and this reference change with it.
- `MCP-BRIEF.md` — the brief, including the 2026-10-27 unification amendment. `CHECKLIST.md` — phases of record. `TESTING.md` — the mock-first test ladder. `TOYS.md`, `EXAMPLES.md`, `DOCS-NOTES.md`, and the `STEP2/3/4-REPORT.md` files are the build record.
- `book/` — mdBook docs. `evidence/` and `step3-evidence/` — gate evidence; treat as records, not scratch.
- `.ai/roadmap.md` — the v0.1 → v1.0 roadmap (bloch): work tasks with `bloch task start/done/fail` as the roadmap header describes.

## Build

```sh
cd mcp
nix develop          # cargo, clippy, rustfmt, python3, pkg-config, dbus
cargo build --release
# binary: target/release/ache
```

Or `nix build` inside `mcp/` produces `result/bin/ache`. Building outside Nix needs the D-Bus development files (`pkg-config dbus-1`) for the Bluetooth stack. The root flake provides a pinned devShell covering all crates and a flake check that builds that shell; a root package build is blocked by the no-workspace-root shape (per-crate packages are the follow-on) — `nix flake check` at root is the gate, cargo per crate is the build path.

With no configuration, ache runs on its defaults: mock transport, fixture toys, no real target. That is the correct default posture for agent work.

## Testing

Follow `TESTING.md`'s mock-first ladder. The live-hardware rung (both providers) runs only on Owner go + presence — never on an agent's initiative. Tests use mock transport and fixture toys.

## Skill in this repo

- `skills/ache-haptics/SKILL.md` — operate or develop ache: the tool surface (`lovense_status`, `lovense_arm`, `lovense_function`, `lovense_pattern`, the unified `ache_devices` / `ache_device` tools, and the rest of the 16), the provider routes, and the gate discipline. Load it before calling ache's tools or changing the server.
- The original 8 `lovense_*` tools keep their names and shapes — the unification added the unified discovery/capability tools alongside them; do not rename the legacy surface.

## Registry and naming discipline

- Ache is an NTRanch-lane artefact: never list it in the qompass.ai registry surfaces, and keep personal names out of repo artifacts per estate naming rules (studio names only in published metadata).
- Config changes are user-visible contract changes: update the Quickstart and `docs/configuration.md` in the same change.
