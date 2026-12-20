# Changelog

## Unreleased — 2026-12-19

- GQ-03 card cure (2026-12-19): the agent card’s ceiling language now states the safety contract of record — over-ceiling requests are refused outright by decide() and nothing is sent (within the ceiling, a target’s own narrower range still clamps) — replacing the stale “clamped in code” / “gate-clamped” wording; `manifest_agreement.rs` now fails if the card’s ceiling language diverges from that contract phrase.

## Unreleased — 2026-12-11

- Fleet shape cure (2026-12-11): canonical Apache-2.0 LICENSE (holder: Nice Thoughts Ranch); agent-card invocation now names the /opt install path of record; identity stamps restamped to the landing commit.

All notable changes to this repository's MCP server. Versions are the
crate version in `mcp/Cargo.toml`.

## Unreleased

- A2 telemetry + A3 pattern play-time law (ache feature
  adaptation, 2026-12-03): the BLE provider now reads the
  standard Battery Service (0x180F) and Device Information
  Service (0x180A) — at enrolment (recorded in the frozen
  profile as observed metadata), at enumeration, on arm, and
  in-session no more often than once per 30 s — and reports
  battery in the unified model plus RSSI/firmware as device
  diagnostics. A unit whose live firmware differs from its
  enrolled value refuses output by name
  (`profile_drift_firmware`) at arm and at execute, while
  battery still reads; telemetry characteristics are never
  written. Patterns now gate per step at play time: the load
  response carries an advisory naming steps whose implied
  strength exceeds the current ceiling (advisory only), a run
  stops at the first over-ceiling step with a synchronous
  zero, a latched master, and a refusal artefact naming the
  step, lane, value, and code; and a session run binds its
  load-time freeze — a member document altered after load
  refuses the run (`freeze_mismatch`) before any emission.

- Generic-BLE device profiles, bind consumer (generic-BLE
  provider programme tranche T5, 2026-12-03): `provider_ble`
  becomes the crate's one public module — a pure document
  core (parsing, freeze verification, channel encodings; no
  session, gate, or state) — and a new client tool,
  `ache-boudoir-bind`, builds verify-then-bind on it: it
  fetches an enrolled `ble-device-profile/1` device-profile
  from a boudoir catalogue (freeze-verified read, the served
  freeze checked against the caller's pin), completes the
  frozen wizard document with the operator's concrete
  anchor — the binding, which lives on ache's side and
  never in boudoir — and verifies the completed bytes
  through the loader: the recorded profile freeze must
  recompute (only the anchor the profile was frozen against
  reconstructs it), the channel law must hold, and the
  profile must be enrolable. On success it prints the
  binding record a `[[ble.device]]` entry carries.
  Deliberately not in this landing: the `[[ble.device]]`
  config section itself and provider-set wiring (the T4
  named remainder), and any live BLE backend. No existing
  behaviour changes.
  programme, Rust landing tranche, 2026-12-03): the remainder
  named by the T4 loader landing lands. A `[ble]` config
  section declares `[[ble.device]]` bindings (frozen profile
  id, identity anchor, per-channel ceilings — narrow, never
  widen) over a `profiles_dir`; `ProviderId::Ble` joins the
  provider set behind the one `decide()` gate on every surface
  (unified output, scores, programs, rumble, game, both stop
  paths), opt-in and off by default. The runtime is
  stop-exact: a channel's stop resolves through its frozen
  profile — a combined-stop channel stops by writing the
  declared `stop.via` characteristic and bytes, never its own
  inert stop; an unconfirmed stop latches the route off until
  the supervised recheck (reconnect, via-aware stop,
  machine-verified zero) confirms it. Derived (oscillation)
  channels are carried unmapped and refused at execution by
  name (`derived_channel_runtime_unmodelled`) — never silently
  driven as plain channels. The enrolment machinery lands
  with it: the wizard and the enrolment-mode gate as
  `ble_enrol`, the simulator fleet as `ble_sim`, and the
  `ache-ble-enrol` operator bin; the Rust suites replay the
  Python T3/A1 scenarios record-for-record and byte-for-byte
  against the frozen ground truth. No live BLE backend is
  compiled in yet: under real transport the provider's
  operations refuse by name (T6 hardware tranche,
  HELD-UNTESTED); under mock transport it scans an empty
  radio. No existing behaviour changes; the surface stays 16
  tools.
- Generic-BLE device profiles, loader half (generic-BLE
  provider programme tranche T4, 2026-12-03): a new private
  module `provider_ble` lands the `ble-device-profile/1`
  loader law in Rust — the freeze check (SHA-256 over the
  canonical form, refused by name on mismatch), the channel
  law (gate-vocabulary capabilities, unified-max ranges, the
  enrolable encoding families A/C/E, Family E pinned to the
  Bluetooth alert-level range 0..=2), and the pure channel
  encodings the gate will construct wire bytes from. A
  channel is offered only with a stop verified at enrolment;
  a profile with no verified channel refuses enrolment as
  `enrolment_refused_no_verified_stop`. Known-answer tests
  run over profiles frozen by the programme's enrolment
  wizard (`mcp/ble-fixtures/`). Deliberately not in this
  landing: the `[[ble.device]]` config section, provider-set
  wiring, enrolment tooling, and any live BLE backend — the
  module is not yet reachable from the serving surface, and
  no existing behaviour changes.
- XToys webhook provider (ache growth programme DESIGN §5.2; Owner
  commissions 2026-11-30: the XToys route, Q2 webhook-id custody in
  the password store, Q6 the reference script published in this
  repo): a fifth provider behind the one `decide()` gate, opt-in
  and off by default. Devices are declared in `[xtoys]` config
  (capabilities from the devices' protocol definitions / IoST
  records) and exist only when the reference script's probe
  confirms them live over the XToys cloud relay. The reference
  script ships in `xtoys/` (`ache-bridge.js` contract logic +
  wiring guide). No new tools; the surface stays 16.
- The route's one weakening is stated, not hidden: stop here is
  synchronous dispatch with acknowledged zero over a third-party
  relay — not a synchronous zero. An unacknowledged stop is a
  typed failure and latches the route off until a fresh probe; the
  script auto-zeroes at each function's bound and keeps a heartbeat
  dead-man armed. The provider note in `lovense_status` says the
  same in words.
- Class E (electrical) devices declared on this route are carried
  with a `class_marks` entry in `ache_devices` output (the
  advisory's rule: no surface presents a Class E device without its
  mark), and an electrical capability is declared unmapped — the
  gate refuses it by name; it is never folded into a motor
  modality. Other providers' device JSON is byte-unchanged.

- Boudoir → ache loader bridge (openble-ache tranche G5): the
  `ache-boudoir-load` bin fetches an enrolled `haptic-template/1`
  character-profile from a boudoir catalogue over the catalogue
  server's stdio surface, verifies it against the caller's pinned
  freeze plus the enrolment law (provenance, canon_source, pattern
  formats, kind), and loads each pattern into `ache_program_load`
  on a default-config ache session — loading validates and hashes
  only, so the bridge is safe while disarmed. A tampered or
  drifted artefact refuses by name (BDR-FREEZE from the catalogue,
  BRIDGE-FREEZE on pin drift, BRIDGE-PROVENANCE on an
  unprovenanced artefact); the gate battery is
  `mcp/scripts/boudoir-bridge-gates.sh` (round-trip identity
  against the examples control arm, twin-run determinism, and the
  planted refusals). No new tools; the server surface is
  unchanged.

## 1.6.0 — 2026-11-30 — over-ceiling refusal, Android landing, IoST/BLE census

A minor release: new capability and an Owner-ruled safety amendment,
no breaking change to the MCP tool surface (still 16 tools, same
schemas). It stacks the post-1.5.0 main lineages:

- Safety amendment (Owner rulings 2026-11-29, landed 6546a5f):
  over-ceiling output requests are now REFUSED outright by the pure
  decide() gate — fail-closed, zero actuation — superseding the
  previous clamp behaviour. Master off by default, synchronous stop,
  no resume on reconnect, and the 5 s heartbeat watchdog are
  unchanged.
- Android landing: the ache binary was refactored into a library
  plus a thin bin wrapper (Android T0), and the companion-android
  shell now carries ache in-process with an in-app Arm/Disarm on
  Device status matching desktop.
- IoST device-config loader cure pinned by regression test: the
  Buttplug provider's device configuration manager must carry the
  embedded catalogue (the 1.5.0 supplemental-config fix, now gated).
- BLE/Lovense delta: the original Tenera BLE suction reduction is
  reported, with Lovense delta fixtures; a B0 census sweep test now
  covers the embedded device configuration, and the README coverage
  rows cover Hush and Tenera.
- Companion clip census repair: the three t1 clips were re-frozen so
  their hashes verify, with the manifest and ruling pointer updated.

Safety invariants unchanged except the ruled over-ceiling amendment
above: pure decide() gate, master off by default, synchronous stop,
no resume on reconnect, 5 s heartbeat watchdog.

## 1.5.0 — 2026-11-27 — GUI catalogue browser + IoST supplemental device config

A minor release: substantial new capability with no breaking change
to the MCP tool surface (still 16 tools, same schemas and refusal
codes). It stacks three lineages on the 1.4.0 main (07a7e87):

- The 1.4.0 landings (KoiSync + XToys; see the 1.4.0 section below;
  record: ache-landings-20261125/LANDING.md, gates 322/0 at landing).
- GUI catalogue browser (gui/ crate, ache-gui 0.1.0): a Slint 1.19.1
  desktop shell with a searchable catalogue of all 471 IoST devices
  and an inert control-preview pane (master OFF, every control
  disabled, no provider constructed). Dark theme by default with
  purple/pink accents (Owner ruling 2026-11-27). Record:
  ache-gui-20261126/RECORD.md.
- Supplemental device configuration (below; branch
  pax/ache-iost-config-20261127). Record:
  ache-iost-impl-20261127/RECORD.md.

Safety invariants unchanged and re-verified in this tree: the pure
decide() gate, master off by default, ceiling clamp, synchronous
stop, no resume on reconnect, 5 s heartbeat watchdog.

### Supplemental device configuration


- The Buttplug provider now builds its device configuration through
  the crate's config loader (`load_protocol_configs`), layering
  ache's supplemental device configuration
  (`mcp/device-config/supplemental.json`, buttplug user-config
  format) over the embedded configuration. The previous construction
  (`DeviceConfigurationManagerBuilder::default()`) produced an empty
  configuration manager — no embedded entries at all — so this
  also makes the embedded catalogue effective.
- Supplemental entries (IoST census, config-addition class):
  29 Vibratissimo models and the Svakom Echo Neo gain named device
  entries through the existing generic capability mapping. Config
  data only: no change to the `decide()` gate, defaults, or any
  safety invariant. Identifiers follow each family's evidenced
  pattern and are pending hardware-capture confirmation; the
  remaining config-addition models whose identifiers are per-model
  codes (MonsterPub, Honey Play Box, LiBo, Magic Motion, Satisfyer,
  Ankni) are recorded as capture-blocked in the implementation
  record, not guessed.
- Load test `mcp/tests/supplemental_config.rs`: the supplemental
  file parses through the crate loader, all 30 entries resolve to
  their named definitions, and the embedded definitions are
  unchanged (exactly +30).

## 1.4.0 — 2026-11-27 — the KoiSync and XToys landings

Built on the 1.2.0 lineage (base c1e5a1f) and landed by merge with
the 1.3.0 GHR programme lineage: the 1.4.0 on main contains both
the landings below and everything in the 1.3.0 section that follows.

- KoiSync landing: a TCode multi-axis provider (SR6 / OSR2 / SSR1 over
  USB serial or UDP; opt-in, `[tcode] enabled = false` by default) with
  six first-class axes, per-axis travel windows and a per-frame slew
  bound in the gate (`decide_axes`; defaults [10, 90] and 4 per 20 ms,
  from KoiSync's global limits), 50 Hz emission, `DSTOP` on every zero
  path. One funscript adapter for single-axis files and the six-axis
  pack (`ache.pack/v1`); the depth solver as a pure `ache.depth/v1`
  transform with per-character calibration. Spec, every claim cited:
  `docs/SPEC-KOISYNC.md`.
- XToys landing: `ache.pattern/v1` (Square/Linear/Sine blocks; a
  bounded, total, seedless expression language for scripted patterns),
  `ache.automation/v1` (closed trigger/action sets, jobs with required
  `max_runs` + `max_span_ms`, frozen queues, typed clamped
  session-scoped variables, a mandatory stop button; seeded `hash01`
  only), `ache.session/v1` (one source per device function, packs
  all-or-none, load-time duration bounds). No JavaScript, no webhooks,
  no runtime-mutable programs.
- Four new tools (16 total): `ache_program_load`, `ache_program_run`,
  `ache_program_stop`, `ache_program_event`. The original twelve keep
  their behaviour. Every program command passes the decide() gate at
  emission time; stop inputs and the stop button are the synchronous
  stop; the heartbeat watchdog governs programs as it governs scores.
- Seed library (`mcp/library/seeds.json`): estate-authored specs for
  the XToys study's top-10 ADAPT shapes; sensor inputs stand in as
  pre-registered named events.
- Spec extensions, recorded: S-1 Linear `falling` (descending ramps);
  S-2 `set_function` takes a bounded expression, not only a literal.
- Gates: 272 tests (261 unit + 2 manifest + 9 stdio smoke), fmt and
  clippy `-D warnings` clean, three consecutive green runs, replay
  hashes byte-identical across runs for 14 fixtures. Evidence in
  `evidence/landings-1.4.0/`. No live-device action was performed.

## 1.3.0 — 2026-11-26 — GHR programme: devices, rumble, Fredorch

- ache.rumble/v1 event-source input: rumble events as a gated input source (GHR Phase 3).
- url bumped to 2.5.9 (RUSTSEC-2026-0592).
- Gates at landing: 250 tests passing (see the release record).

- Four per-model bindings, each documented in the pinned Buttplug
  config: JoyHub RoseBUD and RoseLin Suction → constrict, and the
  Eropair Thrusting Vibrating Dildo Thrusting → oscillate.
- Fredorch Device, a position-only thrusting machine, now takes
  Thrusting as a bounded stroke program. Speed 1–20 maps one-to-one
  to Fredorch's own speed table. Raw Position stays refused by name,
  and so does every other position device, strokers included.
- Temperature, Led and Spray remain reported-but-refused.
  README "Toy coverage" now lists the BLE rows and the refusal for
  each class.
- Gates at that step: 221 tests passing (210 unit + 2 manifest + 9 stdio smoke).

## 1.1.0 — 2026-11-14 — score layer: multi-toy symphony

- Step 3, the score layer: multi-toy symphony is built into the
  server itself, not demo scripting. One new tool,
  `ache_score_start`, starts a score; each per-device part passes
  through decide() on its own, parts dispatch concurrently, and
  one ensemble stop latches every device.
- Step 2, the full catalog: the vocabulary now covers all
  compatible Lovense toys for women with all features, including
  Bluetooth-only toys, behind the same decide() gate.
- Safety posture unchanged: the master switch stays off by
  default, decide() behaviour is unchanged, and stop stays
  available in every state.
- Gates: 175 tests passing (166 unit + 9 stdio smoke). Evidence
  in `evidence/` and `step3-evidence/`; step reports at the
  repository root.

## 0.4.0 — 2026-10-27 — rmcp migration, modern era only

The protocol layer moves from the hand-rolled stdio loop to the
official Rust SDK (rmcp 3.8.0), serving the modern era
(2026-07-28) only, per the fleet standardization (D-113).

- `server/discover` replaces the `initialize` handshake; a legacy
  `initialize` is refused with the typed era error -32022 by the
  byte-level era guard in front of the SDK, which also restores
  the baseline framing contract (malformed lines answered, 4 MiB
  line bound) and serializes dispatch in wire order.
- Tool names, schemas, result payloads, refusal codes, and refusal
  messages are unchanged (canonicalized-JSON parity against the
  0.3.0 baseline; see the WS2 gate report).
- `decide()` / `decide_plan()` are byte-identical to 0.3.0 — the
  migration's diff over `src/decide.rs` is empty.
- U5 is unchanged: stop is available in every state and never
  gated.

## 0.3.0 — 2026-10-27 — ache: the unified haptics server

The Lovense MCP server and Buttplug.io support are one server now,
renamed **ache** (crate, binary, and server name; Owner-ruled name).

- Two providers behind one seam: Lovense (Standard API local Game
  Mode, carried over) and Buttplug (embedded in-process server via
  the Rust `buttplug` crates; BLE + serial managers; no Intiface
  instance needed, no listening socket opened).
- One tool surface: the original eight `lovense_*` tools keep their
  names and shapes; two unified tools are added — `ache_devices`
  (discovery across both providers, capabilities as data) and
  `ache_device` (one device's capabilities). The output tools accept
  a unified `device` id and route to either provider.
- The safety contract is unchanged and now binds both providers:
  the same pure `decide()` gate plans every output (master-off
  default, ceiling clamp, bounded durations, synchronous stop,
  watchdog, no resume), with cross-provider refusal-parity tests.
- New typed errors: `provider_unavailable`, `capability_unsupported`,
  `device_not_found`.
- Breaking: the config environment variable is now `ACHE_MCP_CONFIG`
  (the old name is no longer read); the Lovense `X-platform` header
  value is now `ache`; the server reports name `ache`, version
  `0.3.0`. A `[buttplug]` config section (`enabled`, `scan_ms`) is
  added; existing config keys are unchanged.
- Hardware verification remains the separately gated live rung: this
  release is verified against the mock/fixture providers only.

## 0.2.0 — stage S2

Read core plus the `decide()`-gated output core (function, pattern,
preset, stop) over the Lovense Standard API local Game Mode route,
as `lovense-mcp`.

## 0.1.0 — stage S1

Read core: configuration, status, and toy discovery, as `lovense-mcp`.
