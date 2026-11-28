# ache companion — Lana desktop UI (SPIKE, 2026-11-28)

Standalone Slint 1.19.1 crate: Lana stands on the desktop; hovering her
blooms a hexagon menu of ache actions; choosing one plays her
finger-gun clip and pops the panel beside her. Live hexagons (Status,
Devices, STOP) are real MCP calls to the ache server over stdio —
this crate links no ache code and routes around nothing in ache's
safety model. Patterns / Power / Pairing are mapped, not wired, and
their panels say so.

Design + results: ~/workspace/ache-lana-ui-20261128/{DESIGN,RESULTS}.md
Surface: ache mock transport (simulated devices), named in-panel.
Run: cargo run (env ACHE_SERVER, ACHE_COMPANION_ASSETS).
