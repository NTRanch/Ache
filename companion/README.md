# ache companion — Lana desktop UI (build, 2026-11-28; spike 6d3e1fb)

Standalone Slint 1.19.1 crate: Lana stands on the desktop; hovering her
blooms a hexagon menu of ache actions; choosing one plays her
finger-gun clip and pops the panel beside her. Every action is an MCP
`tools/call` to the ache server over stdio (`src/mcp.rs`) — this crate
links no ache code and routes around nothing in ache's safety model.

- Window layer: wlr layer-shell surface when `WAYLAND_DISPLAY` is set and
  the compositor offers `zwlr_layer_shell_v1` (`src/layer.rs`): layer Top,
  anchored bottom-right, namespace `ache-companion`, input region = her
  figure's alpha (`src/region.rs`) + bloom + open panel. Otherwise the
  spike's plain window; stderr names which one is running.
- STOP is sent on the click, before any animation, and cancels every
  call queued before it. The master switch lives in the Status panel only.
- Surface: whatever ache reports — the panel footer names the transport
  from the server's own `lovense_status`, or says nothing is live.

Run: `cargo run` (env `ACHE_SERVER`, `ACHE_COMPANION_ASSETS`).
Tests: `cargo test` — includes live calls against the real ache binary
and the unreachable-server control.
