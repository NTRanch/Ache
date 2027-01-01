---
name: ai-mcp-mcp-skill-over-mcp-async-operate-ache
description: >-
  Operate or develop ache, NTRanch's unified haptics MCP server: Lovense
  local, embedded Buttplug, opt-in Lovense Server API and XToys webhook
  routes, and TCode devices behind a gated 16-tool surface. Use when calling
  ache's tools (lovense_status, lovense_arm, lovense_function,
  lovense_pattern, lovense_preset, lovense_stop, ache_devices,
  ache_program_*, ache_score_start, ache_pairing), configuring the server
  (ACHE_MCP_CONFIG, 42 TOML options), building or testing it, or when its
  safety contract is in question: master-off by default, pure decide() gate,
  over-ceiling refusal (never clamping), synchronous stop, and heartbeat
  watchdog. Trigger keywords: ache, haptics MCP, lovense_arm, decide() gate,
  intensity ceiling, over_ceiling, send_stop_strict, Buttplug, XToys
  webhook, TCode, ache.rumble/v1, ache.game/v1, game event haptics,
  character haptic profiles, threshold_stop, ACHE_SERVER,
  ACHE_COMPANION_ASSETS, device onboarding, Class E marking. Do not use for
  any unconsented subject or non-haptics control.
metadata:
  evidence:
    strength: self-reported
    supporting-families: 0
    maturity: unrated
  origin_lane: ntranch
  content_label: nsfw
allowed-tools: Read Bash
compatibility: >-
  Requires primo with the ache install of record under /opt/ache (ache 1.6.1 of record), an ACHE_MCP_CONFIG naming the deployment, and any physical device already onboarded by the Owner.
---

<!-- SPLIT AT NEXT MATERIAL EDIT — this SKILL.md exceeds the Agent Skills 500-line recommendation (516 body lines at the 2026-12-12 census). At the next material edit, split the overflow into references/ rather than growing the body (Owner ruling 2026-12-12, conventions audit §11). -->

# Ache — unified haptics, gated

Ache is NTRanch's unified haptics MCP server (repo `NTRanch/ache`,
server name `ache`, Registry name `io.github.NTRanch/ache`): one
stdio MCP server, one gated tool surface, and every output — on
every provider — passing the single pure `decide()` gate before
anything reaches a device. Tagline of record: *More than scratches
your "itch"*. Licensed Apache-2.0.

Providers behind the seam (a provider changes the transport, never
the authority):

- **Lovense local** — the Lovense Standard API **local Game Mode**
  route to the Lovense Remote app (`transport = "real"` with a
  configured `host`/`port`, or `"mock"` fixture toys, the default).
- **Embedded Buttplug** — an in-process Buttplug server (BLE and
  USB-serial managers only; no Intiface instance, no listening
  websocket manager). On by default.
- **Lovense Server API** — the cloud route, relayed through
  Lovense's cloud with a developer token. **Opt-in, off by
  default.**
- **XToys webhook** — toys in a user's XToys session, driven
  through the XToys webhook relay by the reference script in the
  repo's `xtoys/` directory. **Opt-in, off by default.** Devices
  are declared in config (the webhook cannot enumerate) and exist
  only when the script's probe confirms them live.
- **TCode** — multi-axis devices (SR6 / OSR2 / SSR1) over UDP or
  serial, driven as axis frames **through the program engine
  only**. Off by default.

One input direction exists: `ache.rumble/v1` (`[rumble]`, off by
default) — pre-registered external sources stream heavy/light
motor values, and the router turns them into ordinary function
intents that pass the same `decide()` gate at the session tick.
Unregistered sources are refused by name; a source silent for
more than 500 ms decays to zero.

Protocol: modern MCP era only (`2026-07-28`); a legacy
`initialize` is refused with `-32022`. Newline-delimited JSON-RPC
on stdio.

## Safety law — invariants, not guidelines

These are structural. Do not operate ache casually around them,
do not look for a way past them, and never present one as
optional:

1. **Master off by default.** A fresh server is disarmed. Output
   is possible only after the explicit `lovense_arm` call — never
   as a side effect of connecting, discovering, pairing, loading
   a program, or a previous session. Arming itself starts no
   output, and refuses without a configured target.
2. **One pure `decide()` gate.** Every output on every provider
   passes through `decide()` in `mcp/src/decide.rs` exactly once.
   It is pure (no I/O, no clock), validates and plans the intent,
   and constructs the wire body itself — providers execute only
   gate-approved plans and never see a raw intent. **A deny is
   final**: no tool schema carries an override parameter, and a
   denied intent is never retried in altered form on the user's
   behalf.
3. **Over-ceiling is REFUSED, never clamped.** Any requested
   strength above the configured `intensity_ceiling` (default
   20, unified 0..=20 scale) is refused outright with
   `over_ceiling` and nothing is sent — a function strength, and
   every value inside a pattern (one over-ceiling value refuses
   the whole pattern). Inside the ceiling, a target's own
   narrower range still clamps (Lovense Pump and Depth top out at
   3; a device's reported range), and every allow reports the
   effective values actually sent. Nothing is silently changed.
4. **Synchronous stop.** `lovense_stop` (and
   `ache_program_stop` for a running program) zeroes every device
   on every provider *before the call answers*, via
   `send_stop_strict`, and latches the master off — recovery is
   always a fresh explicit arm. Stop is callable in any state —
   disarmed, unconfigured, mid-pattern — and is never gated.
   `lovense_disarm` has the same synchronous-zero semantics.
5. **Heartbeat watchdog.** While output is active, every tool
   call is a heartbeat. Silence past `watchdog_secs` (default
   5 s, configurable 1..=60) zeroes output on every provider and
   latches the master off; a poller checks every 200 ms, so the
   watchdog fires even if no further request ever arrives. When
   you run output, keep calling tools inside the window — or
   expect a trip, by design.
6. **No resume.** A watchdog trip, a session drop, and shutdown
   each zero output and latch off. A reconnect resumes nothing.
7. **Bounded durations only.** Tool-surface durations run 1..=3600 s; the gate's own unit is milliseconds (1..=3_600_000 ms), and a game `pulse` may shape its duration in milliseconds (`duration_ms`). Zero — indefinite output — does not exist at any surface.
   Indefinite output does not exist in this server, on any
   provider; no tool can emit the wire's `timeSec: 0`.
8. **Capabilities bind.** Devices report capabilities as data
   (each with its maximum on the unified scale, or `null` when
   reported but unmapped). Asking a device for a feature it does
   not offer — or a Lovense preset aimed at a Buttplug device —
   is a typed `capability_unsupported` refusal, never a silent
   no-op. A capability outside the gate's vocabulary (an
   electrical modality above all) is carried unmapped and refused
   by name; it is never folded into a motor modality.
9. **No credentials in config, ever.** Config names
   password-store *paths* only; values are loaded from the store
   at runtime, in memory only. A literal credential key in the
   config is an unknown key and refuses the whole config. A
   locked or missing store degrades to a typed
   `secret_unavailable` result — never a panic, never a retry
   loop.
10. **Android is the same server.** The Android companion runs
    the identical server in-process (the `embedded` session in
    `mcp/src/lib.rs`), and its in-app **Arm / Disarm** calls the
    same `lovense_arm` / `lovense_disarm` with the same
    synchronous stop. There is no weaker mobile path.

**The one honest weakening — XToys stop.** On the XToys route the
zero crosses a third-party cloud relay and a browser tab, so what
is synchronous there is the *dispatch*: `lovense_stop` returns
only after the script's acknowledgement or a bounded timeout. A
timeout is reported as an **unconfirmed zero** — never dressed as
a synchronous one — and latches the route off until a fresh
probe. The bridge script also zeroes its toys on its own if
ache's heartbeats cease. State this plainly whenever the XToys
route's stop behaviour is described.

## Tool surface — 16 tools, as registered

Census of record: `TOOL_NAMES` in `mcp/src/server.rs` (16 names,
`tools/list` order). No other tool exists; do not invent one.

Read-only (safe while disarmed; discovery arms nothing):

| Tool | What it does |
| --- | --- |
| `lovense_status` | Server state (`unconfigured` / `mock` / `ready`), transport, target, armed, output active, session health, ceiling, watchdog window, version, per-provider account. No network call; `ready` means a target is configured, not that it answered. |
| `lovense_toys` | The Lovense provider's toys. Mock: fixture toys. Real with host: one `GetToys` request; unreachable app is an error, never an empty list. Real without host: `target_unconfigured`, no request made. |
| `ache_devices` | Every device across every provider in the unified model: id (`lovense:<toy id>`, `buttplug:<index>`, `serverapi:<toy id>`, `tcode:0`, `xtoys:<slug>`), provider, name, battery, capabilities as data. A Class E (electrical) device carries `class_marks` — never present one without its mark. A provider that cannot enumerate reports its typed error in its entry; the call fails only when no provider could enumerate. |
| `ache_device` | One device by unified `device` id, full capability list. Absence is `device_not_found`. |

Output core (all gated by `decide()`; all require the armed state
except stop/disarm):

| Tool | What it does |
| --- | --- |
| `lovense_arm` | Arm the master toggle for every provider. Refuses without a target. Starts no output. |
| `lovense_disarm` | Master off; active output is zeroed on every provider synchronously before it answers. |
| `lovense_function` | One function at one strength for a bounded duration. Required: `feature`, `strength`, `time_sec` (1..=3600). Optional `toy` (Lovense id) or `device` (unified id — routes to that device/provider and plans against its reported capabilities; `toy` is then ignored). Features: `Vibrate`, `Rotate`, `Pump`, `Thrusting`, `Fingering`, `Suction`, `Depth`, `Stroke`, `Oscillate`, `All`. |
| `lovense_pattern` | A strength sequence stepped at a fixed interval. Required: `interval_ms` (strictly above 100, at most 3 600 000), `strengths` (1..=50 values), `time_sec`. Optional `features` (letters from `v r p t f s d o`; empty = all functions), `toy`, `device`. The gate builds the wire rule from validated parts — a raw rule string is never accepted. |
| `lovense_preset` | A built-in Remote app preset: `pulse`, `wave`, `fireworks`, `earthquake` — other names are refused, the server does not guess. Required: `name`, `time_sec`. Presets exist on the Lovense routes only. |
| `lovense_stop` | Panic zero across every provider: synchronous, idempotent, latching, always available, never gated. |

Unified / program surface:

| Tool | What it does |
| --- | --- |
| `ache_score_start` | Atomically plan every part (1..=32 parts, each a unified `device` plus 1..=128 segments of `action` / `level` / `duration`), then start concurrent per-device streams. Any refused part refuses the whole score. Heartbeat required; stop active output first; stop with `lovense_stop`. |
| `ache_pairing` | The Server API provider's pairing surface; can cause no output. `action: "status"` reports whether the developer token and paired user id are present in the password store (presence only, never a value). `action: "request_qr"` returns a QR payload for the user to scan in Lovense Remote — pairing completes in the app, and the resulting user id is placed in the password store as the final step. A disabled provider refuses with `provider_unavailable`. |
| `ache_program_load` | Load one frozen spec into the program library: validated whole, hashed, never executed, safe while disarmed. `kind` is one of `pattern` (ache.pattern/v1), `funscript`, `pack` (ache.pack/v1), `depth` (ache.depth/v1), `automation` (ache.automation/v1), `session` (ache.session/v1). Any rule violation refuses the whole spec. |
| `ache_program_run` | Run one loaded `session`, or one loaded `pattern` / `pack` on one unified `device` (+ `function` where required). Requires armed. Every command the program proposes passes `decide()` at emission time; feature lanes tick every 250 ms, TCode axes stream at 50 Hz. One program at a time; heartbeat required. |
| `ache_program_stop` | Stop the running program with the synchronous stop: every output on every provider zeroed (TCode gets DSTOP), master latched off, then the run artefact (commands, clamps, stop reason, stream hash). Always available. |
| `ache_program_event` | Send one named event to the running program: a control (`press` / `release` / `toggle`, or `slider` with `value`), a pre-registered `external` input, or a presence report (`toy_connected` / `toy_disconnected`). Intensities never arrive from outside. A session stop input or the automation's stop button is the synchronous stop, applied at once; other events land at the next 250 ms tick. |

Errors are typed tool results (`isError: true`, text
`{"error": {"code", "class", "message"}}`); protocol misuse is a
JSON-RPC error. Know the safety-relevant codes: `not_armed`,
`over_ceiling` (a gate deny inside a refusal), `target_unconfigured`,
`target_unreachable`, `provider_unavailable`,
`capability_unsupported`, `device_not_found`, `secret_unavailable`,
`request_invalid`, plus the config codes below.

## Standard use flow

1. **`lovense_status`** — read the state before touching
   anything: transport, target, armed, ceiling, watchdog window,
   per-provider account.
2. **Discover** — `ache_devices` for the unified view (or
   `lovense_toys` for the Lovense provider's original shape);
   `ache_device` for one device's full capabilities. Discovery
   is safe while disarmed and arms nothing.
3. **`lovense_arm`** — the explicit act that makes output
   possible. Nothing else arms.
4. **Output, bounded and inside the ceiling** — `lovense_function`
   / `lovense_pattern` / `lovense_preset` for direct output, or
   `ache_score_start` / `ache_program_load` +
   `ache_program_run` for composed work. Keep making tool calls
   inside the watchdog window while output is active.
5. **`lovense_stop`** — end with the synchronous zero (or
   `ache_program_stop` for a program). Stop latches the master
   off; the next session starts from a fresh explicit arm.

## Configuration — `ACHE_MCP_CONFIG`, 42 TOML options

Set `ACHE_MCP_CONFIG` to a TOML file (the old
`LOVENSE_MCP_CONFIG` name is no longer read). Unset, the server
runs entirely on defaults: mock transport, embedded Buttplug on,
every opt-in provider off, no real target. Set, the file must
exist and validate: a missing, unreadable, or invalid file makes
the server **exit with status 2** and a JSON error on stderr
(`config_missing` / `config_unreadable` / `config_invalid`).
The file is at most
64 KiB, and **unknown keys are refused at every level** — a
misspelled option fails the whole config; nothing is silently
ignored. Host and port are always configuration, never
constants: the app's ports move.

The 42 options, by section (full reference:
`docs/configuration.md`; every default in one documented file:
`examples/ache.toml` — do not duplicate the table from memory,
read those):

- **Top level (6)** — `transport` (`"mock"` / `"real"`), `host`,
  `port` (default 20010; the app's HTTPS port is usually 30010),
  `use_https`, `intensity_ceiling` (default 20), `watchdog_secs`
  (default 5).
- **`[buttplug]` (2)** — `enabled` (default true), `scan_ms`.
- **`[server_api]` (3)** — `enabled` (default false),
  `token_pass_entry`, `uid_pass_entry` (password-store paths).
- **`[rumble]` (3 + entries)** — `enabled` (default false),
  `tick_ms`, `socket`; each `[[rumble.source]]` (3: `id`,
  `gain_percent`, `ceiling_percent`) and each `[[rumble.map]]`
  (5: `source`, `motor`, `device`, `function`, `max_strength`).
- **`[tcode]` (10)** — `enabled` (default false), `device`
  (SR6 / OSR2 / SSR1), `link` (`udp` / `serial`), `host`, `port`,
  `serial`, `baud`, `axis_min`, `axis_max`, `max_step`. Setting
  one link's options while the other link is selected refuses
  the config.
- **`[xtoys]` (3 + entries)** — `enabled` (default false),
  `webhook_id_pass_entry`, `auth_token_pass_entry`; each
  `[[xtoys.device]]` (5: `slug`, `name`, `kind`, `class_e`,
  `waveform_documented`) and each
  `[[xtoys.device.capability]]` (2: `feature`, `max`). A
  declaration may narrow a device but never widen it past the
  feature's API maximum.

The desktop companion (`companion/`) and the Android companion
(`companion-android/`) take no server config; the desktop
companion reads `ACHE_SERVER` and `ACHE_COMPANION_ASSETS` from
the environment.

**Not the Lovense bridge law.** `game-title-integrate-lovense-api` teaches
ceiling *clamping in the bridge* for Strobe's raw Lovense route.
That guidance does **NOT** apply to ache: ache's law is
refusal-never-clamp behind `decide()` (invariant 3). Never import
clamping behaviour, or Strobe's rejected server route, into an
ache integration.

## `ache.game/v1` — the game-event input surface

The `ache.game/v1` game-event input surface (pre-registered game sources, event routing into function intents, the `decide()` gate path) is specified in `references/game-event-surface.md` — moved there 2026-12-24 to keep this file under the spec’s 500-line guide; load it when wiring or auditing game-event input. The safety law above governs it unchanged.

The annex names the surface’s refusal and event codes: `duration_out_of_range`, `game_disabled`, `malformed_event`, `stale_timestamp`, `threshold_percent`, `threshold_stop`, `tick_too_fast`, `unregistered_source`, `value_out_of_range`.

## Companion, GUI, and Android operations

The satellites are separate crates (all 0.1.0) over the *same*
server — none of them links around the gate:

- **Desktop companion (`companion/`)** — Lana's desktop UI
  (Slint 1.19.1): Lana stands on the desktop (wlr layer-shell
  surface when Wayland offers `zwlr_layer_shell_v1`, otherwise a
  plain window — stderr names which), hovering her blooms a
  hexagon menu of ache actions, and every action is an MCP
  `tools/call` to the ache server over stdio. It links no ache
  code and routes around nothing in ache's safety model. STOP
  is sent on the click, before any animation, and cancels every
  call queued before it; the master switch lives in the Status
  panel only; the panel footer names the transport from the
  server's own `lovense_status`, or says nothing is live.
- **Companion environment (no config file):**
  - `ACHE_SERVER` — path of the ache server binary the
    companion launches and speaks MCP to over stdio. Default:
    `$HOME/.GH/NTRanch/ache/mcp/target/debug/ache` — point it
    at the release binary for real use; a debug-path default
    silently runs a debug server.
  - `ACHE_COMPANION_ASSETS` — directory the companion loads
    Lana's animation strips from. Default: the companion
    crate's own `assets/` directory.
  Run: `cargo run` in `companion/` with those set. Tests:
  `cargo test` — includes live calls against the real ache
  binary and the unreachable-server control.
- **Android companion (`companion-android/`)** — the identical
  server in-process (invariant 10); its in-app Arm/Disarm is the
  same `lovense_arm` / `lovense_disarm` with the same
  synchronous stop. APK assembly is the crate's
  `assemble-apk.sh`; there is no weaker mobile path to test
  against — smoke the server behaviour once, on either surface.
- **GUI catalogue browser (`gui/`, `ache-gui`)** — a thin Slint
  shell over ache's shared runtime, never a second
  implementation of device logic. Current phase: the device
  catalogue browser plus an inert control-preview pane (no
  device wiring yet; later phases reach devices only through
  `decide()` and the tool surface). It takes no configuration.
  Its `data/catalogue.tsv` is **generated — never edit it by
  hand**: regenerate with `gui/tools/generate_catalogue.py`
  from the Phase 0 census records after any catalogue update;
  the generator validates the join (471 rows, bucket and
  link-state tallies equal to the Phase 0 counts) and aborts on
  drift, and `cargo test` re-checks the embedded data.
- **Smoke catalogue** — the standing checks, in order:
  (1) `scripts/stdio-smoke.sh "$(command -v ache)"` for the
  scripted full-session server smoke; (2) companion `cargo test`
  (live-binary calls + unreachable-server control); (3) GUI
  `cargo build && cargo test && cargo clippy --all-targets --
  -D warnings`; (4) for any visual companion/GUI change, the
  dark-mode check and the layer-shell-vs-plain-window check
  (stderr names the surface actually running) — a smoke that
  only exercised the fallback window does not prove the
  layer-shell path. Live hardware remains a separately gated
  rung, never a default: all of the above run against mock and
  fixture providers only.

## Device onboarding and census procedure

Capability data is safety-relevant: an unmapped capability or a
missing Class E mark is a safety defect, not a paperwork gap.
Run this procedure for every new device class — do not guess a
mapping from a similar-looking device.

1. **Census first.** Gather the device class's primary records:
   its Buttplug protocol definition, its IoST record, and/or
   the manufacturer specification. Record what each source
   actually states (features, per-feature maxima, battery,
   connection route) — the census is the evidence the mapping
   stands on. The GUI catalogue is one census output (above);
   a new class updates the records of record first, then the
   catalogue is regenerated, never hand-edited.
2. **Map class → capabilities.** Translate each stated feature
   into the unified model: a gate-vocabulary feature
   (`Vibrate` 20, `Rotate` 20, `Pump` 3, `Thrusting` 20,
   `Fingering` 20, `Suction` 20, `Depth` 3, `Stroke` 100,
   `Oscillate` 20, `All` 20 — the feature's API maximum) with a
   `max` in 1..= that maximum, on the unified scale; a device's
   reported narrower range may narrow it further. **A
   declaration may narrow a device but never widen it** past
   the feature's API maximum.
3. **Unmapped stays unmapped.** A capability outside the gate's
   vocabulary — an electrical modality above all — is carried
   with **no** `max`, refused by the gate by name
   (`capability_unsupported`), and never folded into a motor
   modality to make the device "work".
4. **Class E marking.** If the device is electrical, mark it
   Class E at declaration (`class_e = true` on an XToys
   declaration; `class_marks` on the unified device record) and
   set `waveform_documented` honestly. A Class E device is
   presented **with its mark on every surface, always** — never
   present one without it (`ache_devices` carries the mark as
   data). The mark states the limit in words: an ache ceiling
   is a percentage of a device-reported maximum, which for
   electrical output does not model electrical safety.
5. **Verify by discovery.** With the device declared/connected,
   call `ache_devices` / `ache_device` and check the unified
   record against the census: id, provider, capabilities and
   maxima, class marks. A provider that cannot enumerate
   reports its typed error in its entry — absence is honest;
   an invented or silently widened capability is not.

**XToys bring-up** (the declared-device route; full wiring in
the repo's `xtoys/README.md`, whose `ache-bridge.js` governs
over any editor transcription):

1. In XToys, add a Webhook block (private webhook recommended;
   shared also needs the auth token) and enable **"Script can
   send outbound messages"** — without it the script can never
   answer a probe or ack a stop, and ache will correctly report
   the route unreachable / its zeros unconfirmed.
2. Store the webhook id in the password store at the path the
   config names (default `xtoys/webhook-id`; shared token at
   `xtoys/webhook-token`). The id is a bearer credential: it
   never goes in config (config names paths only — a literal id
   refuses the config), never in the repo, never in a log.
3. Declare each device in config (`[[xtoys.device]]` + its
   `[[xtoys.device.capability]]` entries, per steps 2–4 above);
   the webhook cannot enumerate, so an undeclared device does
   not exist on this route.
4. Build the editor script as a block-for-block transcription
   of `xtoys/ache-bridge.js`: fill its TOYS table with one entry
   per toy block, `slug` matching ache's declaration letter for
   letter, `features` mapping unified feature names to the
   block's own channels (a feature the block cannot do is left
   out of its map). Transcribe the invariants exactly:
   per-function expiry timers, the heartbeat dead-man, the
   step-stale zero, stop → zero first, ack after, nothing
   resumes after a zero.
5. Confirm live: start ache with the config and call
   `ache_devices` — each declared device whose toy is connected
   appears as `xtoys:<slug>` with
   `capability_source: "declared"`. A declared device that does
   not appear is absent honestly: check the toy connection and
   the slug match before suspecting the gate. Remember the one
   honest weakening (above): on this route a stop is
   synchronous *dispatch* with acknowledged zero, and a timeout
   is an unconfirmed zero that latches the route off until a
   fresh probe.

## Build and run (development)

Work in the repo's `mcp/` directory:

```sh
nix develop                  # cargo, clippy, rustfmt, python3, pkg-config, dbus
cargo build --release        # the ache binary (target/release/ache)
cargo test                   # mock + fixture providers; no hardware involved
nix build                    # the flake package
scripts/stdio-smoke.sh "$(command -v ache)"   # scripted full-session smoke
```

Building outside Nix needs the D-Bus development files
(`pkg-config dbus-1`) for the BLE stack. A plain client entry is
the binary over stdio with `ACHE_MCP_CONFIG` pointing at the
operator's TOML (copy `examples/ache.toml` as the starting
point). The release binary is itself the config validator:
start it with `ACHE_MCP_CONFIG=<file>` and a bad file exits 2
with the typed config error before serving anything; a good
file under default posture reports mock transport, ceiling 20,
watchdog 5, Buttplug available, and the opt-in providers
disabled in `lovense_status`.

Live hardware is a separately gated rung, never a default:
tests and smoke run against mock and fixture providers only.


## Install of record (/opt) — 2026-12-08; hash refreshed 2026-12-21

The surface of record is the /opt install on primo, not a
seat or cargo-bin copy: `/opt/ache/bin/ache` (sha256
`b26d43c03d291eed855b47a2d7fffeb2adc50048dc2983e69a2dd15c7858b035`,
binary dated 2026-12-15), version 1.6.1 (specs pair probed
2026-12-21: server.json + agent-card.json both 1.6.1, the
card carries **16 tools**; `gunsmith verify ache`: agree).
Superseded: the 2026-12-08 install record — sha256
`9961814d…`, built from NTRanch/ache main `a8564321`,
verified 2026-12-08 by modern-era handshake from the /opt
path: 16 tools (the lovense_* and ache_* sets this skill
names). The binary was replaced on 2026-12-15; version
and tool set are unchanged. `/opt/ache/bin/ache-gui` is the
GUI binary (a headless winit display failure is expected
behaviour, not a load failure). Config of record:
`/opt/ache/config/device-config/supplemental.json`;
registry pair: `/opt/ache/specs/server.json` +
`/opt/ache/specs/agent-card.json` (card version joins the
server.json pair: Ache / 1.6.1 / io.github.NTRanch/ache).

## Guardrails

- **Preconditions:** the Safety law section of this skill is read first and binds every act; the master state and the configured ceiling for the deployment are known before any output is sent.
- **Forbidden:** exceeding the configured intensity ceiling (over-ceiling requests are refused fail-closed); resuming output after a disconnect or reconnect; sending output to a device or subject outside the deployment's own configuration; branding any surface with a third-party product name the estate has ruled out.
- **Stop conditions:** the 5-second heartbeat watchdog fires, a synchronous stop is issued, or the decide() gate refuses — output stops immediately and does not resume on reconnect.
- **Owner escalation:** device onboarding and any change to the deployment's ceiling or device set are the Owner's acts.

## Outputs

- **Artefacts:** the session's tool results and gate verdicts, and the device census record where onboarding or census work was commissioned.
- **Homes:** the ache deployment's own state/config homes of record (/opt/ache config of record; the deployment's state dir) — no session data is written into skill or record trees.
- **Formats:** the server's structured tool results (ache.rumble/v1, ache.game/v1 shapes) for machine consumers.
- **Verification:** the decide() gate's verdict on record for every gated act; a stop's effect is verified by the server's reported state, not assumed.
- **Failure output:** the gate refusal or typed error, verbatim — a refused act is reported as refused, never retried under a different name.
