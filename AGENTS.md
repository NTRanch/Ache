# AGENTS.md — ache (ache-g5)

## What this repo is

Ache is a unified haptics MCP server: one gated tool surface for
using toys to satisfy your ache. Production code is the MCP server
in `mcp/` (see `mcp/README.md`). It serves Lovense toys and Buttplug
devices behind one surface, with the safety contract enforced in
code — see the roadmap summary below. `server.json` names it
`io.github.NTRanch/ache`, version 1.6.1: "Lovense + Buttplug.io
behind one surface, gated by decide()".

Work in progress (README Quickstart): expect rough edges, and expect
the configuration surface to change between releases — when it
does, the Quickstart and `docs/configuration.md` change with it.

## Safety contract (evidence: .ai/roadmap.md)

From the roadmap's 1.0 definition: master toggle defaults OFF,
intensity ceiling clamped on every outbound value, stop is
synchronous and callable in any state, reconnect never resumes
output, 5 s heartbeat watchdog, and every output on every provider
goes through the one pure `decide()` gate (cross-provider refusal
parity is tested, not promised). The original 8 `lovense_*` tool
names and shapes are preserved, plus the unified `ache_devices` /
`ache_device` discovery and capability tools. Do not weaken any of
this while working here.

## Layout

- `mcp/` — the production MCP server (independent crate).
- `companion/`, `gui/`, `companion-android/` — independent crates;
  the repo has no workspace root (flake note).
- `skills/ache-haptics/` — the agent skill for operating/developing
  ache (16 tools; see its `SKILL.md`).
- `docs/` — `configuration.md`, `SPEC-KOISYNC.md`, images.
- Root records: `MCP-BRIEF.md`, `CHECKLIST.md`, `TESTING.md`,
  `TOYS.md`, `EXAMPLES.md`, `CHANGELOG.md`, step reports.
- `.ai/roadmap.md` — the bloch roadmap (v0.1 → v1.0).

## Build / run entry points (evidence: README, flake.nix)

```sh
cd mcp
nix develop          # cargo, clippy, rustfmt, python3, pkg-config, dbus
cargo build --release
# the binary is target/release/ache
```

Or `nix build` in `mcp/` produces `result/bin/ache`. Building
outside Nix needs the D-Bus development files (`pkg-config dbus-1`)
for the Bluetooth stack. With no configuration, ache runs on its
defaults: mock transport, fixture toys, no real target.

Root flake: BLOCKED for a package build (multi-crate repo with no
workspace root); it provides a pinned devShell for all crates, and
`nix flake check` is the gate; cargo on the host remains the build
path until the blocker clears. The mock-first test ladder is in
`TESTING.md`; the live-hardware rung runs only on Owner go +
presence (roadmap).

## Roadmap workflow (evidence: .ai/roadmap.md)

Run `bloch task start R-xxx --agent <you>` before working a task,
`bloch task done R-xxx` when complete (done runs every `verify:`
command; no override), and `bloch task fail R-xxx --error "..."`
to record a failure. Lessons land in `.ai/memory/lessons.md` via
the inbox/promote flow.

## Agent memory and skills

- Memory: `.ai/` holds the roadmap; lessons are in
  `.ai/memory/lessons.md` per the roadmap workflow above.
- Skills: `skills/ache-haptics/SKILL.md` is the skill of record for
  operating or developing ache. Claude Code skills discovery, if
  present, is `.claude/skills/`.
