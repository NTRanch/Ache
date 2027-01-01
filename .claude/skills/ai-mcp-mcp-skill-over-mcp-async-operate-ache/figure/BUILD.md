# Explainer figure — SK-0032 · The Decide Gatehouse

**Object.** A gatehouse rig: four intent stations (function, pattern, preset, program) feed a socket route past a master toggle knob — OFF by default — into a single decide() gate beam, with five provider towers behind the seam and a stop plinth with its button standing in front, outside the gate. Stage tokens mark discovery (on the master base), arming (on the knob), output (on the gate beam) and stop (on the stop button).

**Mechanism.** Stage buttons run the skill's standard use flow (status/discover, lovense_arm, output, lovense_stop) and drive the arm lamp; a requested-strength slider (0-30) is judged live by the gate's law — above the ceiling of 20 it is REFUSED over_ceiling with nothing sent, inside it the effective strength is narrowed only by the feature's own maximum (Vibrate 20, Pump 3, Depth 3, selected by buttons); a watchdog slider carries the 5 s default (1..=60, 200 ms poller). Readouts carry the 16-tool surface, the 42-option ACHE_MCP_CONFIG, durations 1..=3600 s, protocol 2026-07-28 / -32022, and the XToys unconfirmed-zero weakening stated plainly.

**Declared joints.** none

**Named stand-ins.** none

## Gates (evidence in `evidence/`)

- Geometric audit: **PASS** —
  359 faces, 24 solids,
  16 depth splits, findings: 0.
  Per-pose support / penetration / interpenetration /
  depth-order detail in `evidence/audit.json`.
- Planted controls (engine-level, run for every figure):
  floated solid, penetrating route, void leader anchor,
  interpenetrating solid, sabotaged draw order — each caught by
  its named check; the honest figure passes. Suite:
  `skill-explainers-20261223/engine/controls.py` (6/6,
  re-run before batch 2: 6/6).
- Visual verification: headless-Chromium captures in
  `evidence/` (both themes at rest, every control driven,
  zooms), console errors 0, pixel census clean
  (`evidence/capture.json`); captures read by eye before
  install.

## Artefact

- `explainer.html` sha256 `344d5175fac29aea5fb90db38da2a81122ef82cdbfbd7bc9e10509199a072f20`
- One standalone HTML file; renders in light and dark from the
  same drawing (CSS variables), print forces light, reduced
  motion disables transitions.
- Built with the estate explainer engine
  (`skill-explainers-20261223/engine/`, SK-0693 discipline),
  sweep batch 2 (2026-12-24).
