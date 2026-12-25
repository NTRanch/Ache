# ache

mcp-name: io.github.NTRanch/ache

The unified haptics MCP server, built by Nice Thoughts Ranch.
One server, five device providers behind a seam:

- **Lovense** — toys over the Lovense Standard API **local Game Mode**
  route (the original server, carried over unchanged in behavior).
- **Buttplug** — devices over an embedded, in-process Buttplug server
  (the Rust `buttplug` crates; no Intiface instance needed). BLE and
  USB-serial hardware managers are wired; the websocket-server
  manager is deliberately not (it would open a listening socket), and
  neither are the Lovense dongle/connect managers — the Lovense
  provider already covers Lovense hardware.
- **Server API** (step 4, D-1451) — toys over the Lovense Standard
  API **server route**: commands relayed through Lovense's cloud
  with a developer token. **Opt-in and off by default**; the local
  routes remain the default. The provider changes the transport,
  never the authority: every command still passes the one `decide()`
  gate. Its credentials are referenced by password-store path only
  (see Configuration); the token value never appears in config,
  logs, or results. Lovense Live Control and Control Link have no
  third-party API and are not part of this provider.
- **TCode** — multi-axis devices (SR6/OSR2/SSR1) over UDP or serial,
  driven as axis frames through the program engine only.
- **XToys** (ache growth programme, DESIGN §5.2) — toys paired in a
  user's XToys session, driven through XToys' webhook relay by the
  reference script in [`../xtoys/`](../xtoys/). **Opt-in and off by
  default.** Devices are declared in configuration (the webhook
  cannot enumerate) and exist only when the script's probe confirms
  them live. Its webhook id is referenced by password-store path
  only, like every other credential here. One honest weakening,
  stated wherever the claim could be read: stop on this route is
  **synchronous dispatch with acknowledged zero** over a third-party
  relay — not a synchronous zero (see the safety contract).

The governing brief is [`../MCP-BRIEF.md`](../MCP-BRIEF.md) (see its
2026-10-27 amendment for the unification); build tracking is Phase 6
of [`../CHECKLIST.md`](../CHECKLIST.md).

## The safety contract

The server's reason to exist is its safety contract; everything else
is plumbing. The contract, as implemented — and since the unification
it binds **every** provider, enforced by the same code:

- **Master off by default.** Output is possible only in the armed
  state, and arming is always the explicit `lovense_arm` tool call —
  never a side effect of connecting, discovering, or a prior session.
- **One pure `decide()` gate.** Every output on any provider passes
  through it exactly once. It validates, plans, and refuses what it
  must; Lovense wire bodies are constructed inside it, and providers
  execute only gate-approved plans — a provider never sees a raw
  intent. A deny is final, and no tool schema carries an override
  parameter.
- **Ceiling enforced in code.** The configured intensity ceiling
  (default 20) refuses every outbound strength above it — a function
  strength, and each value inside a pattern strength list (one
  over-ceiling value refuses the whole pattern) — and nothing is
  sent. Within the ceiling, a target's own range clamps further
  where narrower (Lovense Pump, Depth: 3; a Buttplug device's
  reported range). Results report the effective values actually
  sent.
- **Capabilities are data, and they bind.** A unified device reports
  what it can do; asking it for a feature it does not offer — or a
  Lovense preset aimed at a Buttplug device — is a typed
  `capability_unsupported` refusal, not a silent no-op.
- **Synchronous stop.** `lovense_stop` zeroes every device on every
  provider before it answers, and latches the master off. It is
  callable in any state and is never gated. One route's honest
  exception: on the XToys route the zero crosses a third-party cloud
  relay and a browser tab, so what is synchronous there is the
  *dispatch* — the call returns only after the script's
  acknowledgement or a bounded timeout, a timeout is reported as an
  unconfirmed zero (never dressed as a synchronous one) and latches
  the route off until a fresh probe, and the script zeroes its toys
  on its own if ache's heartbeats cease.
- **No resume on reconnect.** A dropped session zeroes output and
  latches off; so do a watchdog trip and the shutdown path. Recovery
  is always a fresh explicit arm.
- **Heartbeat watchdog (5 s default).** While output is active, every
  tool call is a heartbeat; silence past the window zeroes output on
  every provider — the serve loop fires it even when no further
  request arrives.
- **Bounded durations.** `timeSec: 0` means indefinite output on the
  Lovense API; no output tool can emit it, on any provider (the
  Buttplug provider schedules the zero itself, since its commands
  carry no duration). Durations run 1..=3600 s.
- **No credentials in config.** The local routes need no token and
  hold none; the config loader refuses credential-shaped keys. The
  Server API provider is the one custody exception, and it holds no
  value either: config names password-store paths, the values are
  loaded from the store at runtime (in memory only), and a locked
  or missing store degrades to a typed `secret_unavailable` result —
  never a panic, never a retry loop.

Tools (protocol `2026-07-28`, modern era only — legacy `initialize`
is refused with -32022; newline-delimited JSON-RPC on stdio):

| Tool | What it does |
| --- | --- |
| `lovense_status` | State (`unconfigured`, `mock`, `ready`), transport, target, armed, output active, session health, ceiling, watchdog, version, plus a per-provider account under `providers`. Makes no network call. |
| `lovense_toys` | The Lovense provider's toys, original shape. Mock: the two fixture toys. Real with a host: one `GetToys` request, result reported honestly. Real without a host: `target_unconfigured` error and no network call. Safe while disarmed; arms nothing. |
| `ache_devices` | Every device across every provider in the unified model: `lovense:<toy id>` / `buttplug:<index>` / `serverapi:<toy id>` / `xtoys:<slug>` ids, provider, name, battery, capabilities as data (each with its max on the unified 0..=20 scale, or `null` when reported but unmapped). A Class E (electrical) device additionally carries its `class_marks` — no surface may present one without its mark. A provider that cannot enumerate reports its typed error in its entry; the call fails only when no provider could enumerate. |
| `ache_device` | One device by unified id, with its full capability list. Absence is `device_not_found`; a provider that cannot look says so instead. |
| `lovense_arm` | Arm the master toggle (every provider). Refuses without any target. Starts no output by itself. |
| `lovense_disarm` | Master off; active output is zeroed on every provider synchronously first. |
| `lovense_function` | One function, one strength, bounded duration. Gate-checked: above the ceiling refused outright, within it clamped to the target's range; result reports effective values. With a `device` argument (unified id) it routes to that device on its provider and plans against its reported capabilities; without one it is the original Lovense call. |
| `lovense_pattern` | A pattern built from validated parts: feature letters `v r p t f s d o`, interval strictly above 100 ms, at most 50 strengths (any above the ceiling refuses the pattern). A raw rule string is never accepted. On a Buttplug device the provider steps the sequence itself and zeroes what it drove at the end. |
| `lovense_preset` | A built-in Remote app preset (`pulse`, `wave`, `fireworks`, `earthquake`); other names are refused. Presets exist on the Lovense routes (local and Server API): a `device` naming a Buttplug device is refused `capability_unsupported`. |
| `lovense_stop` | Panic zero across every provider: synchronous, idempotent, latching, always available. |
| `ache_pairing` | The Server API provider's pairing surface. `action: "status"` reports pairing state — whether the developer token and the paired user id are present in the password store (presence only, never a value). `action: "request_qr"` asks Lovense for a QR code for the Owner to scan in Lovense Remote: an explicit act that pairs nothing by itself and can cause no device output. Pairing completes in the app; the resulting user id is placed in the password store as the final step. A disabled provider refuses with `provider_unavailable`. |
| `ache_score_start` | *Symphony*: atomically plan every part of a multi-device score through the gate, then start concurrent per-device streams. Any refused part refuses the whole score. Stop with `lovense_stop`; heartbeat required. |
| `ache_program_load` | Load one frozen spec into the program library: validated whole, hashed, never executed. Kinds: `pattern` (ache.pattern/v1), `funscript`, `pack` (ache.pack/v1), `depth` (ache.depth/v1), `automation` (ache.automation/v1), `session` (ache.session/v1). Causes no output; safe while disarmed. |
| `ache_program_run` | Run one loaded program (a session, a pattern on one device, or a pack on one TCode device). Requires the armed state; every proposed command passes `decide()` at emission time. One program at a time; heartbeat required. |
| `ache_program_stop` | Stop the running program with the synchronous stop: every output on every provider zeroed (TCode devices get DSTOP), the master latched off, then the run artefact. Always available. |
| `ache_program_event` | Send one named event to the running program: a control (`press`/`release`/`toggle`, or `slider` with a value clamped to the variable's range), a pre-registered external input, or a device presence report. Intensities never arrive from outside. |
| `ache_program_from_hits` | Compile a production's declared hit spans (impact/freeze/settle frames at the production fps) into one frozen `ache.pattern/v1` spec and return it: a one-frame pulse at full intensity on the impact frame, a hold through the freeze, a falling ramp through the settle, rest between hits. Spec-only: nothing is loaded or executed — load the returned spec with `ache_program_load`. Causes no output; safe while disarmed. |

Errors are typed (`{"error": {"code", "class", "message"}}`). The
unification added three codes: `provider_unavailable` (a provider
cannot serve at all), `capability_unsupported` (the device exists but
does not offer that), and `device_not_found` (no provider can see
that id). Step 4 added `secret_unavailable` (a configured
password-store entry could not be loaded: locked store, missing
entry, or a failed read).


## Tool reference (complete, regenerated at 1.6.1)

Every tool's description, input schema properties, and
annotations, transcribed from the server's own tool
definitions (`src/server.rs`, the single source behind the
`tools/list` response) at 1.6.1 — all 17 tools in
`TOOL_NAMES`, including the program-engine tools and
`ache_score_start` added since the 1.0.0 transcription.
Required properties are marked with `*`; all other
properties are optional.

### `lovense_status`

Report the server state (unconfigured, mock, or ready), transport, target, arm state, output activity, session health, intensity ceiling, watchdog window, and version. Makes no network call; `ready` means a target is configured, not that it answered.

Inputs: none.

Annotations: readOnlyHint=true, destructiveHint=false, idempotentHint=true.

### `lovense_toys`

Discover connected toys. Mock transport: the fixture toys. Real transport: one GetToys request to the configured app; an unreachable app is an error, never an empty list. Real with no host: target_unconfigured, and no request is made. Discovery is safe while disarmed and arms nothing.

Inputs: none.

Annotations: readOnlyHint=true, destructiveHint=false, idempotentHint=true.

### `lovense_arm`

Arm the master toggle — the explicit act that makes output possible. Refuses without a configured target. Arming starts no output by itself, and nothing else arms: not connecting, not discovering, not a previous session.

Inputs: none.

Annotations: readOnlyHint=false, destructiveHint=false, idempotentHint=true.

### `lovense_disarm`

Master off. If output is active it is zeroed on the wire synchronously before this call answers. Afterwards every output is denied until lovense_arm is called again.

Inputs: none.

Annotations: readOnlyHint=false, destructiveHint=false, idempotentHint=true.

### `lovense_function`

Run one function at one strength for a bounded duration. Requires the armed state. A strength above the configured ceiling is refused outright — nothing is sent; within the ceiling the strength is clamped in code to the feature's own range, and the result reports the effective values actually sent.

Inputs:
- `device` (string): Unified device id from ache_devices (e.g. "buttplug:0" or "lovense:<toy id>"). When given, it selects the target device and its provider, the gate plans against that device's reported capabilities, and `toy` is ignored.
- `feature*` (string): The function to run.
- `strength*` (integer): Requested strength; refused if above the ceiling, otherwise clamped to the feature range before the wire.
- `time_sec*` (integer): Duration in seconds. Bounded: indefinite output does not exist here.
- `toy` (string): Toy id from lovense_toys; omit to target every toy.

Annotations: readOnlyHint=false, destructiveHint=false, idempotentHint=false.

### `lovense_pattern`

Run a pattern: a strength sequence stepped at a fixed interval. Requires the armed state. The rule is built by the server from validated parts — feature letters from v r p t f s d o, an interval strictly above 100 ms, at most 50 strengths; any strength above the ceiling refuses the whole pattern in code.

Inputs:
- `device` (string): Unified device id from ache_devices (e.g. "buttplug:0" or "lovense:<toy id>"). When given, it selects the target device and its provider, the gate plans against that device's reported capabilities, and `toy` is ignored.
- `features` (string): Feature letters (v r p t f s d o). Omit or empty for all functions.
- `interval_ms*` (integer): Step interval in milliseconds, strictly above 100.
- `strengths*` (array): One strength per step; any step above the ceiling refuses the pattern.
- `time_sec*` (integer): Duration in seconds. Bounded: indefinite output does not exist here.
- `toy` (string): Toy id from lovense_toys; omit to target every toy.

Annotations: readOnlyHint=false, destructiveHint=false, idempotentHint=false.

### `lovense_preset`

Run a built-in Remote app preset (pulse, wave, fireworks, earthquake) for a bounded duration. Requires the armed state. Names outside the built-in list are refused; the server does not guess at presets.

Inputs:
- `device` (string): Unified device id from ache_devices (e.g. "buttplug:0" or "lovense:<toy id>"). When given, it selects the target device and its provider, the gate plans against that device's reported capabilities, and `toy` is ignored.
- `name*` (string): The built-in preset to run.
- `time_sec*` (integer): Duration in seconds. Bounded: indefinite output does not exist here.
- `toy` (string): Toy id from lovense_toys; omit to target every toy.

Annotations: readOnlyHint=false, destructiveHint=false, idempotentHint=false.

### `lovense_stop`

Panic zero: stop every function on every device on both providers, synchronously, and latch the master off so recovery is a fresh explicit arm. Always available — disarmed, unconfigured, mid-pattern — and never gated.

Inputs: none.

Annotations: readOnlyHint=false, destructiveHint=false, idempotentHint=true.

### `ache_devices`

Discover every device across both providers (Lovense Standard API and embedded Buttplug), in one unified model: id, provider, name, battery, and capabilities as data — each capability carries its maximum on the unified 0..=20 strength scale, or null when the capability is reported but not mapped. A provider that cannot enumerate reports its typed error in its entry; the call fails only when no provider could enumerate. Discovery is safe while disarmed and arms nothing.

Inputs: none.

Annotations: readOnlyHint=true, destructiveHint=false, idempotentHint=true.

### `ache_device`

One device by its unified id (from ache_devices), with its full capability list as data. A device no provider can see is a typed device_not_found; a provider that cannot enumerate surfaces its own typed error rather than a claimed absence.

Inputs:
- `device*` (string): Unified device id, e.g. "buttplug:0" or "lovense:<toy id>".

Annotations: readOnlyHint=true, destructiveHint=false, idempotentHint=true.

### `ache_score_start`

Atomically plan every part, then start concurrent per-device streams. Any refused part refuses the whole score. Stop with lovense_stop; heartbeat required. Stop active output before starting.

Inputs:
- `parts*` (array): 1..=32 parts, each `{device*, segments*}`; a segment is `{action*, level*, duration*}` with duration 1..=3600 s.

Annotations: readOnlyHint=false, destructiveHint=false, idempotentHint=false.

### `ache_program_load`

Load one frozen spec into the program library: validated whole, hashed, never executed. kind: pattern (ache.pattern/v1: Square/Linear/Sine blocks or a bounded scripted expression), funscript (a .funscript document, with `id` and `function`), pack (ache.pack/v1: the KoiSync six-axis funscript pack), depth (ache.depth/v1: a depth curve and calibration, compiled to an L0 pattern), automation (ache.automation/v1: closed triggers/actions, bounded jobs and queues, typed clamped variables, a mandatory stop button), or session (ache.session/v1: device/function/source bindings, checked against the devices present now). Any rule violation refuses the whole spec. Causes no output; safe while disarmed.

Inputs:
- `kind*` (string): One of `pattern`, `funscript`, `pack`, `depth`, `automation`, `session`.
- `spec*` (object): The spec document.
- `id` (string): funscript only: the pattern id to create.
- `function` (string): funscript only: the function the pattern drives.

Annotations: readOnlyHint=false, destructiveHint=false, idempotentHint=true.

### `ache_program_run`

Run one program: a loaded `session`, or a loaded `pattern` on one `device` (+ `function` for a Generic pattern), or a loaded `pack` on one TCode `device`. Requires the armed state. Every command the program proposes passes the decide() gate at emission time (ceiling refusal, per-axis windows and slew); feature lanes evaluate every 250 ms, TCode axes stream at 50 Hz. Heartbeat required: tool-call silence past the watchdog window zeroes everything. One program at a time; stop active output first. Stop with ache_program_stop or lovense_stop.

Inputs:
- `session` (string): The loaded session to run.
- `pattern` (string): The loaded pattern to run.
- `pack` (string): The loaded pack to run.
- `device` (string): Unified device id, e.g. "buttplug:0" or "tcode:0".
- `function` (string): The function a Generic pattern drives.

Annotations: readOnlyHint=false, destructiveHint=false, idempotentHint=false.

### `ache_program_stop`

Stop the running program with ache's synchronous stop: every output on every provider zeroed (TCode devices get DSTOP), the master latched off, then the run artefact (commands, clamps, stop reason, stream hash). Always available.

Inputs: none.

Annotations: readOnlyHint=false, destructiveHint=false, idempotentHint=true.

### `ache_program_event`

Send one named event to the running program: a control (kind press/release/toggle, or slider with `value`, clamped to the variable's range) or an external input (kind external) the session pre-registered, or a device presence report (toy_connected / toy_disconnected, by kind name) — a name and no value; intensities never arrive from outside. A session stop input or the automation's stop button is ache's synchronous stop, applied at once. Other events are delivered at the next 250 ms tick.

Inputs:
- `kind*` (string): One of `press`, `release`, `toggle`, `slider`, `external`, `toy_connected`, `toy_disconnected`.
- `name*` (string): The control or input name.
- `value` (number): slider only.

Annotations: readOnlyHint=false, destructiveHint=false, idempotentHint=false.

### `ache_program_from_hits`

Compile a production's declared hit spans into one frozen ache.pattern/v1 spec and return it: each hit (impact_frame, freeze_frames, settle_frames at the production `fps`, 1..=240) becomes a one-frame pulse at full intensity on its frame's millisecond position (frame × 1000 / fps, rounded half up), a hold through the freeze, and a falling ramp through the settle, with rest between hits. Hits must be monotonic and non-overlapping. Spec-only: nothing is loaded, started, or executed — pass the returned spec to ache_program_load to load it. Causes no output; safe while disarmed.

Inputs:
- `id*` (string): The pattern id to create.
- `function` (string): The function the pattern drives. Default Vibrate.
- `fps*` (integer): The production's frame rate.
- `hits*` (array): Declared hit spans, in frame order; each `{impact_frame*, freeze_frames*, settle_frames*}` in frames.

Annotations: readOnlyHint=true, destructiveHint=false, idempotentHint=true.

### Error codes (complete)

Domain failures return as `isError` results carrying
`{"error": {"code", "class", "message"}}`. Every code
the server can emit (`src/error.rs`):

| Code | Class | Meaning |
| --- | --- | --- |
| `config_missing` | configuration | `ACHE_MCP_CONFIG` names a file that does not exist. |
| `config_unreadable` | configuration | The config file exists but cannot be read. |
| `config_invalid` | configuration | The config file fails validation (unknown keys are refused at every level; credential-shaped keys are refused). |
| `target_unconfigured` | target | No Lovense target is configured (no host), and the call needs one; no network call is made. |
| `target_unreachable` | transport | The configured Lovense target did not answer. |
| `response_invalid` | transport | The target answered, but the reply was not the documented shape (or exceeded the 256 KiB cap). |
| `app_error` | transport | The Lovense app answered with a refusal code; the code is surfaced, never swallowed. |
| `not_armed` | safety | An output was attempted while the master toggle is off. The gate refuses; nothing is sent. |
| `request_invalid` | request | The tool arguments fail validation (unknown feature, out-of-range strength/duration, malformed pattern parts, unknown preset name, and similar). |
| `provider_unavailable` | transport | A named provider (Lovense or Buttplug) cannot serve at all in this process: disabled, not wired, or its embedded stack failed to start. *(Added by the unification, 0.3.0.)* |
| `capability_unsupported` | target | The device exists but does not offer the requested capability — a feature it lacks, or a Lovense-only preset aimed at a Buttplug device. *(Added by the unification, 0.3.0.)* |
| `device_not_found` | target | A unified device id names no device any provider can see. *(Added by the unification, 0.3.0.)* |

Protocol-level failures are JSON-RPC errors, not tool
results: `-32022` legacy era (`initialize` refused; use
`server/discover` with 2026-07-28), `-32700` malformed
JSON, `-32600` invalid request, `-32601` unknown method,
`-32602` unknown tool or invalid params.

## Configuration

Set `ACHE_MCP_CONFIG` to a TOML file (renamed from
`LOVENSE_MCP_CONFIG`; the old name is no longer read). Unset, the
server runs with the defaults below (mock transport, fixture Buttplug
provider, no real target). Set, the file must exist and validate;
otherwise the server exits with status 2 and a JSON error on stderr.
Unknown keys are refused, at every level.

```toml
transport = "mock"        # "mock" | "real"
host = ""                 # bare hostname or IPv4; empty = no target
port = 20010              # 1..=65535 (the app's HTTPS port is usually 30010)
use_https = false
intensity_ceiling = 20    # 0..=20; refuses every outbound strength above it in code
watchdog_secs = 5         # 1..=60; silence window while output is active

[buttplug]
enabled = true            # the embedded Buttplug provider
scan_ms = 1500            # 100..=10000; one discovery scan's window

[server_api]
enabled = false           # the Server API (cloud) provider; opt-in
token_pass_entry = "lovense/ntr/token"  # password-store PATH of the developer token
uid_pass_entry = "lovense/ntr/uid"      # password-store PATH of the paired user id

[xtoys]
enabled = false           # the XToys webhook (cloud) provider; opt-in
webhook_id_pass_entry = "xtoys/webhook-id"  # password-store PATH of the webhook id
# auth_token_pass_entry = "xtoys/token"     # shared webhooks only; a PATH, never a value
[[xtoys.device]]          # one entry per toy block the script drives
slug = "lush-4"           # the id ache and the script agree on: xtoys:<slug>
name = "Lush 4"
[[xtoys.device.capability]]
feature = "Vibrate"       # a gate feature states its max (1..=the API max)
max = 20
```

The `[xtoys]` section follows the same custody rule: a literal
webhook id has no field to land in and refuses the config. Devices
are declarations, not discoveries — each capability's max comes
from the device's Buttplug protocol definition, IoST record, or
manufacturer specification, and a declaration may narrow a device
but never widen it past the feature's API maximum. A capability
outside the gate's vocabulary (an electrical modality, above all)
is declared with no `max` and is carried unmapped — the gate
refuses it by name; it is never folded into a motor modality.
The Class E (electrical) taxonomy and its honesty rules are the
estate's SAFETY-ADVISORY-CLASS-E.md; a device declared
`class_e = true` is presented with its class mark on every
surface, and the mark states the limit in words: an ache ceiling
is a percentage of a device-reported maximum, which for
electrical output does not model electrical safety.

The `[server_api]` entries are paths into the password store, never
values: a literal `token = "..."` key is refused as an unknown key,
exactly like every other credential-shaped config key. With
`enabled = false` (the default) the provider is inert and the local
routes are the whole server.

Host and port are always configuration, never constants: the app's
ports move. Over HTTPS the app is addressed as
`https://{dashed-ip}.lovense.club:{ssl-port}` — that dashed hostname
is the `host` value; the code never rewrites it. In mock mode both
providers serve fixtures, labelled as fixtures everywhere their data
appears. The real Lovense transport and the embedded Buttplug stack
are exercised against hardware only on the separately gated live rung
(S4; see `../TESTING.md`).

## Wire contracts

Lovense: `POST {scheme}://{host}:{port}/command`, header
`X-platform: ache`. Two-second timeout, no redirects, response capped
at 256 KiB; every reply must carry `"code": 200`, and a refusal code
is surfaced, never swallowed. Command bodies (constructed only by the
gate):

- Discovery: `{"command":"GetToys"}`; `data.toys` may be a JSON object
  or a JSON string holding one (the documented shape). A toy's
  reported `fullFunctionNames` become its unified capabilities when
  present.
- Function (apiVer 1): `{"command":"Function","action":"Vibrate:12","timeSec":10,"toy":"","apiVer":1}`;
  stop is the same shape with `"action":"Stop","timeSec":0`.
- Pattern (apiVer 2): `{"command":"Pattern","rule":"V:1;F:v;S:1000#","strength":"20;20;5","timeSec":9,"toy":"","apiVer":2}`.
- Preset (apiVer 1): `{"command":"Preset","name":"pulse","timeSec":9,"toy":"","apiVer":1}`.

Buttplug: the protocol runs in-process between the embedded server
and its client; strengths on the unified scale convert to the
device's percent range (`strength / 20`). Unified mappings: Vibrate,
Rotate, Oscillate directly; Pump drives Buttplug's constriction
output (the air-pump action); position outputs are reported as
capabilities but not mapped (position is not a strength).

XToys: one outbound WebSocket to `wss://webhook.xtoys.app/<id>`
(the id is appended at connect time and never logged; shared
webhooks add an `Authorization: Bearer` handshake header). Messages
are JSON objects with an `action` key; the vocabulary is fixed by
DESIGN §5.2 and implemented on the script side by
[`../xtoys/ache-bridge.js`](../xtoys/ache-bridge.js): ache sends
`ache_probe` / `ache_function` / `ache_pattern_step` / `ache_stop`
/ `ache_heartbeat`; the script answers `ache_probe_reply` (the
declared devices it hosts, with connection state) and
`ache_stop_ack`. Strengths cross as 0..=100 percents of each
feature's own scale (Pump full is 100, not 15). Every function
carries its `seconds` bound — the script auto-zeroes at expiry,
ache schedules its own stop at the same bound, and while output is
active ache heartbeats inside the watchdog window so a dead ache,
relay, or tab each end output at the script's dead-man switch.

## Game input: `ache.game/v1`

Games feed ache through the `ache.game/v1` surface
(`src/game.rs`), shaped like `ache.rumble/v1`: sources
register in config only (`[game]` — `enabled`, `tick_ms`,
`socket`, `[[game.source]]` with per-source `gain_percent`
and `ceiling_percent`, `[[game.map]]` bindings), and a game
source ache did not register cannot speak at all. The
surface is master-off by default (`enabled = false`), and
nothing reaches a device unless the master toggle is
explicitly armed; every emitted output passes `decide()`.

Event kinds: `pulse` (a named discrete event bound to a
device function with its own maximum), `set` (a named
channel holds a level), `position` (a named channel carries
a 0..1 position, mapped inside a bounded travel window),
and `threshold_stop` (the mapped outputs are forced to zero
unless a fresh reading below the set point stands — the
interlock is fail-closed: no reading, a stale reading, or a
refused reading asserts nothing). Held values decay after
500 ms of silence by ache's own receive clock; emission
happens only at the session tick. Refusals are named and a
refused event changes no state; an event above its source's
registered ceiling is refused (`over_ceiling`), never
clamped.

Sub-second pulses (1.6.0): the gate's duration unit is now
milliseconds (1..=3_600_000 ms — the same 3600 s ceiling, a
1 ms floor), and a `pulse` event may carry its own shaped
`duration_ms` in that range; outside it the event is
refused by name (`duration_out_of_range`), and on any other
kind it is refused as `malformed_event`. Tool arguments and
score totals stay whole seconds and convert at the surface.

## Build and test

```sh
nix develop          # cargo, clippy, rustfmt, python3, pkg-config, dbus
cargo test           # mock + fixture providers; no hardware involved
nix build
scripts/stdio-smoke.sh "$(command -v ache)"   # scripted full-session smoke
```

Building outside Nix needs the D-Bus development files
(`pkg-config dbus-1`) for the BLE stack's `libdbus-sys`.

Licensed Apache-2.0 (see the repository `LICENSE`).
