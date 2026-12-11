# Ache configuration reference

The complete configuration surface of the ache MCP server, as
defined and validated in `mcp/src/config.rs` (with the `[rumble]`
constants in `mcp/src/rumble.rs` and the `[game]` constants in
`mcp/src/game.rs`). If this page and the code ever
disagree, the code is right and this page is a bug.

## How configuration is loaded

- Set the environment variable **`ACHE_MCP_CONFIG`** to the path
  of a TOML file. (The pre-unification name `LOVENSE_MCP_CONFIG`
  is no longer read.)
- Unset, the server runs entirely on the defaults documented
  below: mock transport, embedded Buttplug provider on, every
  opt-in provider off, no real target.
- Set, the file must exist and validate. A missing file, an
  unreadable file, or an invalid file makes the server exit with
  status 2 and a JSON error on stderr (`config_missing`,
  `config_unreadable`, `config_invalid`).
- The file may be at most **64 KiB**.
- **Unknown keys are refused at every level** — top level and
  inside every section. A misspelled option fails the whole
  config; nothing is silently ignored.
- **No credential values, ever.** The config names
  password-store *paths* for the credentials the opt-in providers
  need; the values are loaded from the password store at runtime,
  in memory only. A literal credential key (a stray
  `token = "..."`, above all) is an unknown key and refuses the
  config. Password-store paths must be 1..=128 bytes, relative,
  built from ASCII letters, digits, `/`, `-`, `_`, `.`, with no
  empty or `..` component.
- Every option below is optional in the file; omitting it yields
  the documented default. A ready-made file holding every default
  is [`../examples/ache.toml`](../examples/ache.toml).

## Top level

| Option | Type | Default | Controls |
| --- | --- | --- | --- |
| `transport` | string | `"mock"` | Which Lovense transport serves the Lovense provider: `"mock"` (fixture toys, no network) or `"real"` (the configured target). Any other value refuses the config. |
| `host` | string | `""` | The Lovense Remote app target: a bare hostname or IPv4 address (ASCII letters, digits, `.`, `-`; at most 253 bytes; no scheme, path, or port). Empty means no target — calls that need one fail with `target_unconfigured` and no network call is made. Over HTTPS the app is addressed as `https://{dashed-ip}.lovense.club:{ssl-port}`; that dashed hostname is the `host` value — the code never rewrites it. |
| `port` | integer | `20010` | The target app's port, 1..=65535. (The app's HTTPS port is usually 30010.) Host and port are always configuration, never constants: the app's ports move. |
| `use_https` | boolean | `false` | Whether the Lovense transport speaks HTTPS to the target. |
| `intensity_ceiling` | integer | `20` | The intensity ceiling, 0..=20 on the unified scale. The `decide()` gate refuses every outbound strength above it outright — a function strength, and each value inside a pattern strength list (one over-ceiling value refuses the whole pattern) — and nothing is sent. Within the ceiling, a target's own narrower range clamps further. |
| `watchdog_secs` | integer | `5` | The heartbeat watchdog window, 1..=60 seconds. While output is active, every tool call is a heartbeat; silence past this window zeroes output on every provider. |

## `[buttplug]` — the embedded Buttplug provider

| Option | Type | Default | Controls |
| --- | --- | --- | --- |
| `enabled` | boolean | `true` | Whether the embedded, in-process Buttplug provider runs at all. On by default: the unified server serves both the Lovense and Buttplug providers unless told otherwise. Only the BLE and USB-serial hardware managers are wired; the websocket-server manager is deliberately not (it would open a listening socket). |
| `scan_ms` | integer | `1500` | How long one Buttplug discovery scan listens, in milliseconds, 100..=10000. |

## `[intiface]` — the Intiface client provider (opt-in, #251)

A websocket **client** to an external Intiface instance the
operator runs — a different shape from the embedded `[buttplug]`
provider, which runs a Buttplug server in-process. Opt-in and
off by default; the embedded provider remains the default
Buttplug route. The measured contract (specification of record:
the #251 cleanroom RECORD §3/§6): the client connects to
`ws://<host>:<port>/buttplug`, commands are throttled to one per
150 ms (`TimeBetweenCommands`; stop is never throttled), and
gate-approved strengths are converted at the transport layer as
percent → scalar /100 capped at 0.99 — ache's ceiling refusal
governs first, so the cap never clamps a refused request.
Vibrate and Rotate are separate channels; a peer-reported
nipple channel is carried unmapped (`max: null`) and refused by
name, never folded into a motor modality. No credentials exist
on this route.

| Option | Type | Default | Controls |
| --- | --- | --- | --- |
| `enabled` | boolean | `false` | Whether the Intiface client provider runs at all. With `false` the provider is inert. |
| `kind` | string | `"engine"` | Which Intiface flavour the operator runs: `"engine"` (IntifaceEngine = 0) or `"central"` (IntifaceCentral = 1). Both are the same websocket client contract. Any other value refuses the config. |
| `host` | string | `"127.0.0.1"` | The Intiface instance's host: a bare hostname or IPv4 address (no scheme, path, or port); empty refuses the config. Host and port are always configuration, never constants. |
| `port` | integer | `62346` | The Intiface instance's websocket port, 1..=65535. 62346 is the measured default value only. |

## `[server_api]` — the Lovense Server API provider (opt-in)

The cloud route: commands relayed through Lovense's cloud with a
developer token. Opt-in and off by default; the local routes
remain the default. This section can name password-store paths
only — a credential value has no field to land in.

| Option | Type | Default | Controls |
| --- | --- | --- | --- |
| `enabled` | boolean | `false` | Whether the Server API provider runs at all. With `false` the provider is inert and the local routes are the whole server. |
| `token_pass_entry` | string | `"lovense/ntr/token"` | Password-store path of the Lovense developer token. A path, never a value; the token is loaded from the store at runtime. A locked or missing store degrades to a typed `secret_unavailable` result. |
| `uid_pass_entry` | string | `"lovense/ntr/uid"` | Password-store path of the paired user id, placed in the store as the final step of QR pairing (via the `ache_pairing` tool). A path, never a value. |

## `[rumble]` — the `ache.rumble/v1` event-source input

Ache's one input direction: a pre-registered external source (an
estate game first) streams rumble state — `heavy` / `light` motor
values — and the router turns it into ordinary function intents
that pass the same `decide()` gate at the session tick. Sources
and mappings are declared here and nowhere else.

| Option | Type | Default | Controls |
| --- | --- | --- | --- |
| `enabled` | boolean | `false` | Whether the rumble input runs at all. Off by default; even when on, nothing reaches a device unless the server's master toggle is explicitly armed. |
| `tick_ms` | integer | `100` | The router's emission tick, 100..=1000 milliseconds. Output is emitted only at the tick, never faster. |
| `socket` | string (path) | *(unset)* | Absolute path of the live input Unix socket (at most 107 bytes, no `..` component). Unset means no live listener; events can still be fed in-process. |

Fixed behaviour, not options: a source silent for more than
500 ms decays to zero; each emitted output is a bounded
1-second function, refreshed while it holds.

### `[[rumble.source]]` — one registered source (at most 16)

| Option | Type | Default | Controls |
| --- | --- | --- | --- |
| `id` | string | *(required)* | The source's identifier, 1..=64 bytes, no control characters. Ids are unique: registering the same id twice refuses the config. Events from unregistered sources are refused by name. |
| `gain_percent` | integer | `100` | The source's gain, 1..=500 (a 0..5x multiplier on its motor values). |
| `ceiling_percent` | integer | `100` | The highest motor value this source may send, 0..=100 percent. |

### `[[rumble.map]]` — one mapping (at most 32)

Maps one (source, motor) pair to one (device, function).

| Option | Type | Default | Controls |
| --- | --- | --- | --- |
| `source` | string | *(required)* | The registered source id this mapping draws from. Naming an unregistered source refuses the config. |
| `motor` | string | *(required)* | `"heavy"` (low-frequency motor) or `"light"` (high-frequency motor). |
| `device` | string | *(required)* | The unified device id to drive (e.g. `"buttplug:0"`), 1..=128 bytes, no control characters. |
| `function` | string | *(required)* | The function to drive: one of `Vibrate`, `Rotate`, `Oscillate`, `Suction`. Position/stroke functions are not rumble-shaped and are refused at configuration. |
| `max_strength` | integer | `20` | The strongest output this mapping may emit, 0..=20 on the unified scale. Several mappings landing on one (device, function) combine by maximum. |

## `[game]` — the `ache.game/v1` game-event input

The game-integration surface, built from the 2026-12-01 census of
the Lovense interactive-gaming catalogue. A pre-registered game
streams named events — `pulse` (a one-shot trigger), `set` (a held
state level), `position` (a 0..1 position for linear/rotary
functions), `threshold_stop` (a state reading whose mapped outputs are held
at zero until a fresh reading below a set point stands) —
and the router turns them into ordinary function intents that pass
the same `decide()` gate at the session tick, on every provider
(Lovense local, Buttplug, Server API, TCode, XToys). Sources and
mappings are declared here and nowhere else; there is no discovery
and no accept-any-endpoint route. Ready-made adapter profiles for
the census patterns ship in `examples/game-profiles/`.

| Option | Type | Default | Controls |
| --- | --- | --- | --- |
| `enabled` | boolean | `false` | Whether the game input runs at all. Off by default; even when on, nothing reaches a device unless the server's master toggle is explicitly armed. |
| `tick_ms` | integer | `100` | The router's emission tick, 100..=1000 milliseconds. Output is emitted only at the tick, never faster. |
| `socket` | string (path) | *(unset)* | Absolute path of the live input Unix socket (at most 107 bytes, no `..` component). Unset means no live listener; events can still be fed in-process. |

Fixed behaviour, not options: a held channel silent for more than
500 ms decays to zero; a threshold reading is forgotten on the
same silence; the threshold interlock is fail-closed — no reading,
a stale reading, or a refused reading leaves the mapped output at
zero, and only a fresh reading below the set point clears it; each
emitted output is a bounded function: held outputs run 1 second
and are refreshed while they hold; a `pulse` event may carry
`duration_ms` (1..=3_600_000) to shape its own output's duration
instead — outside those bounds it is refused by name
(`duration_out_of_range`), and on any other kind it is refused as
`malformed_event`; an event above its source's registered ceiling
is refused by name (`over_ceiling`), never clamped.

### `[[game.source]]` — one registered source (at most 16)

| Option | Type | Default | Controls |
| --- | --- | --- | --- |
| `id` | string | *(required)* | The game's identifier, 1..=64 bytes, no control characters. Ids are unique. Events from unregistered sources are refused by name. |
| `gain_percent` | integer | `100` | The source's gain, 1..=500 (a 0..5x multiplier on its event values). |
| `ceiling_percent` | integer | `100` | The highest event value this source may send, 0..=100 percent. |

### `[[game.map]]` — one mapping (at most 64)

Maps one (source, event name, kind) triple to one (device,
function). Which mappings exist is the routing: an event with no
mapping is inert, which is how per-act/per-zone filtering (the
RAID pattern) is expressed.

| Option | Type | Default | Controls |
| --- | --- | --- | --- |
| `source` | string | *(required)* | The registered source id. Naming an unregistered source refuses the config. |
| `event` | string | *(required)* | The event name this mapping listens to, 1..=64 bytes, no control characters. |
| `kind` | string | *(required)* | `pulse`, `set`, `position`, or `threshold_stop`. |
| `device` | string | *(required)* | The unified device id to drive (e.g. `"buttplug:0"`), 1..=128 bytes, no control characters. |
| `function` | string | *(required)* | One of `Vibrate`, `Rotate`, `Oscillate`, `Suction`, `Thrusting`, `Fingering`, `Pump`, `Stroke`, `Depth`. Position functions are driven by `position` events inside the mapping's travel window. |
| `max_strength` | integer | `20` | The strongest output this mapping may emit, 0..=20 on the unified scale (for `Stroke`/`Depth`, the travel window on that scale). Several mappings landing on one (device, function) combine by maximum. |
| `threshold_percent` | integer | `100` | `threshold_stop` mappings only: the reading, 0..=100 percent, at or above which the mapped output is forced to zero. Must not exceed the mapping source's `ceiling_percent` — a threshold the source's readings can never reach is refused at load. |

## `[tcode]` — the TCode multi-axis provider

Multi-axis devices (SR6 / OSR2 / SSR1) over UDP or serial, driven
as axis frames through the program engine only. Windows and the
slew bound are on the 0..=100 position scale. Off by default.

| Option | Type | Default | Controls |
| --- | --- | --- | --- |
| `enabled` | boolean | `false` | Whether the TCode provider runs at all. |
| `device` | string | `"SR6"` | The device model: `"SR6"`, `"OSR2"`, or `"SSR1"`. Any other value refuses the config. |
| `link` | string | `"udp"` | Which byte link the provider opens in real mode: `"udp"` or `"serial"`. The `host`/`port` options apply to UDP only; `serial`/`baud` apply to serial only — setting the other link's options refuses the config. |
| `host` | string | `"127.0.0.1"` | UDP link only: the device's host (bare hostname or IPv4, never empty). |
| `port` | integer | `8000` | UDP link only: the device's UDP port, 1..=65535. |
| `serial` | string (path) | *(required for serial)* | Serial link only: the device path. Must start with `/dev/`, be at most 128 bytes of ASCII alphanumerics, `/`, `-`, `_`, `.`, with no `..` component. `link = "serial"` without it refuses the config. |
| `baud` | integer | `115200` | Serial link only: the baud rate, 1200..=2000000. |
| `axis_min` | array of 6 integers | `[10, 10, 10, 10, 10, 10]` | The per-axis minimum position window, for axes L0 L1 L2 R0 R1 R2 in order; exactly six values, each 0..=100, each no greater than its `axis_max`. |
| `axis_max` | array of 6 integers | `[90, 90, 90, 90, 90, 90]` | The per-axis maximum position window, same shape and rules as `axis_min`. |
| `max_step` | integer | `4` | The slew bound: the most one axis may move per 20 ms frame, 1..=100 (4 units per frame is 200 %/s). |

## `[xtoys]` — the XToys webhook provider (opt-in)

Toys paired in a user's XToys session, driven through XToys'
webhook relay by the reference script in
[`../xtoys/`](../xtoys/). Opt-in and off by default. The webhook
cannot enumerate devices, so devices exist on this route only as
declarations here, confirmed live by the script's probe. This
section can name password-store paths only — a literal webhook
id has no field to land in and refuses the config.

One honest weakening of this route, stated wherever the claim
could be read: stop here is synchronous *dispatch* with an
acknowledged zero over a third-party relay — not a synchronous
zero. A timeout is reported as an unconfirmed zero and latches
the route off until a fresh probe.

| Option | Type | Default | Controls |
| --- | --- | --- | --- |
| `enabled` | boolean | `false` | Whether the XToys provider runs at all. Cloud routes are an explicit operator opt-in, never a default. |
| `webhook_id_pass_entry` | string | `"xtoys/webhook-id"` | Password-store path of the webhook id. A path, never a value — the id is a bearer credential and is loaded at runtime like every other credential here. It is appended to the relay URL at connect time and never logged. |
| `auth_token_pass_entry` | string | *(unset)* | Password-store path of the shared-webhook auth token, when the webhook is a shared one. Private webhooks need none. When set, the token is sent as an `Authorization: Bearer` handshake header. |

### `[[xtoys.device]]` — one declared device (at most 32)

| Option | Type | Default | Controls |
| --- | --- | --- | --- |
| `slug` | string | *(required)* | The id ache and the reference script agree on; the unified device id is `xtoys:<slug>`. 1..=64 bytes of lowercase ASCII, digits, and `-`, not starting or ending with `-`. Slugs are device identities: declaring one twice refuses the config. |
| `name` | string | *(required)* | The display name the surface shows, 1..=253 bytes, no control characters. |
| `kind` | string | *(unset)* | The XToys block type (e.g. `"Vibrator"`), when known. The script's probe answer overrides it at discovery. |
| `class_e` | boolean | `false` | Whether this device is Class E (electrical) under the estate's Class E taxonomy. A Class E device is presented with its class mark on every surface, always — and the mark states the limit in words: an ache ceiling is a percentage of a device-reported maximum, which for electrical output does not model electrical safety. |
| `waveform_documented` | boolean | `false` | Whether the device's waveform is documented (the Class E advisory's data flag). Meaningful only for Class E declarations. |

### `[[xtoys.device.capability]]` — one declared capability (at most 16 per device)

Capabilities are declared from the device's Buttplug protocol
definition, IoST record, or manufacturer specification. A
declaration may narrow a device but never widen it past the
feature's API maximum.

| Option | Type | Default | Controls |
| --- | --- | --- | --- |
| `feature` | string | *(required)* | The capability's name, 1..=64 bytes. Either a unified gate feature name (mapped — see `max`) or a provider-native name carried unmapped. Declaring the same feature twice for one device refuses the config. |
| `max` | integer | *(see text)* | For a gate feature (`Vibrate` 20, `Rotate` 20, `Pump` 3, `Thrusting` 20, `Fingering` 20, `Suction` 20, `Depth` 3, `Stroke` 100, `Oscillate` 20, `All` 20 — the number is that feature's API maximum): **required**, 1..=the feature's API maximum, on the unified scale. For a name outside the gate's vocabulary — an electrical modality above all — `max` must be **absent**: the capability is carried unmapped, the gate refuses it by name, and it is never folded into a motor modality. |

## `[joy]` — the custom-BLE `JoyAndAccelerometer` provider (#257)

The measured custom-BLE contract (ESP32 peripheral advertising
`JoyAndAccelerometer`), landed 2026-12-06 in `mcp/src/provider_joy.rs`.
Off by default. Output is a 2-byte frame [vibration, LED] written only
when a byte changed; the vibration byte is the gate-approved Vibrate
strength converted through the measured peak-hold / decay x0.88 codec.
LED is not a gate-vocabulary feature: it is carried as device data
(unmapped, refused by name) and held off — the measured LED formula is
game state ache does not have. The accelerometer channel is likewise
carried unmapped (an input; its measured decode and drive mapping are
pure input-side data in `provider_joy`). No credentials exist in this
contract and none can be named here. Over-the-air transport is
HELD-UNTESTED: no physical peripheral exists in the estate.

| Option | Type | Default | Controls |
| --- | --- | --- | --- |
| `enabled` | boolean | `false` | Whether the Joy provider runs at all. |
| `device_name` | string | `"JoyAndAccelerometer"` | Advertised device name scanned for. |
| `service_uuid` | string | `"40f2b352-5eb0-11ed-9b6a-0242ac120002"` | GATT service UUID. |
| `notify_uuid` | string | `"40f2b6e0-5eb0-11ed-9b6a-0242ac120002"` | Subscribe/read characteristic (device->ache). |
| `write_uuid` | string | `"40f2b8f2-5eb0-11ed-9b6a-0242ac120002"` | Write characteristic (ache->device). |
| `mtu` | integer | `185` | MTU to request, 23..=517. |
| `rssi_poll_ms` | integer | `2000` | RSSI poll interval, 100..=60000 ms. |

## Companion environment (not server configuration)

The ache companion app (Lana's desktop UI, in
[`../companion/`](../companion/)) takes no config file. It reads
two environment variables:

| Variable | Default | Controls |
| --- | --- | --- |
| `ACHE_SERVER` | `$HOME/.GH/NTRanch/ache/mcp/target/debug/ache` | Path of the ache server binary the companion launches and speaks MCP to over stdio. |
| `ACHE_COMPANION_ASSETS` | the companion crate's own `assets/` directory | Directory the companion loads Lana's animation strips from. |

The `ache-gui` catalogue browser takes no configuration.

## See also

- [`../examples/ache.toml`](../examples/ache.toml) — every
  default in one file, documented inline.
- [`../mcp/README.md`](../mcp/README.md) — the server's safety
  contract, tool surface, and wire contracts.
