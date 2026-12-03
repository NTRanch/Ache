<p align="center">
  <img src="docs/ache-hero-lana.png" alt="Ache — Lana, ache's guide, scratching an itch with a powered back scratcher" width="100%">
</p>

# Ache
[![crates.io](https://img.shields.io/crates/v/ache.svg)](https://crates.io/crates/ache)
[![downloads](https://img.shields.io/crates/d/ache.svg)](https://crates.io/crates/ache)
[![views](https://visitor-badge.laobi.icu/badge?page_id=NTRanch.ache)](https://github.com/NTRanch/ache)
[![license](https://img.shields.io/github/license/NTRanch/ache.svg)](LICENSE)

*More than scratches your "itch"*

Ache is a unified haptics MCP server: one gated tool surface for
using toys to satisfy your ache.

<div align="center">
<details>
<summary><strong>Quickstart</strong></summary>

> **Work in progress.** Ache is under active development. Expect
> rough edges, and expect the configuration surface to change
> between releases — when it does, this Quickstart and the
> [configuration reference](docs/configuration.md) change with it.

For agents: [ache-haptics skill](skills/ache-haptics/SKILL.md)

<details>
<summary><strong>Install</strong></summary>

Ache's production code is the MCP server in
[`mcp/`](mcp/README.md). Build it from source:

```sh
cd mcp
nix develop          # cargo, clippy, rustfmt, python3, pkg-config, dbus
cargo build --release
# the binary is target/release/ache
```

Or build the package directly: `nix build` (in `mcp/`) produces
`result/bin/ache`. Building outside Nix needs the D-Bus
development files (`pkg-config dbus-1`) for the Bluetooth stack.

</details>

<details>
<summary><strong>Configure (optional)</strong></summary>

With no configuration, ache runs on its defaults: mock transport,
fixture toys, no real target. To configure it, copy the fully
documented default config and edit your copy:

```sh
cp examples/ache.toml ache.toml
export ACHE_MCP_CONFIG="$PWD/ache.toml"
```

Every option, its type, its default, and what it controls is in
the [full configuration reference](docs/configuration.md). The
config file is TOML; unknown keys are refused, and it can name
password-store paths for credentials but never credential values.

For a real Lovense target, the minimum real configuration is:

```toml
transport = "real"
host = "192.168.1.10"   # the Lovense Remote app's LAN address
port = 20010            # the app's port (its HTTPS port is usually 30010)
```

</details>

<details>
<summary><strong>Connect a client</strong></summary>

Ache is a stdio MCP server (protocol `2026-07-28`, modern era
only): your MCP client launches it and speaks newline-delimited
JSON-RPC over stdio. A generic client entry looks like:

```json
{
  "mcpServers": {
    "ache": {
      "command": "/path/to/ache",
      "env": { "ACHE_MCP_CONFIG": "/path/to/ache.toml" }
    }
  }
}
```

Omit the `env` block to run on the defaults.

</details>

<details>
<summary><strong>Use it</strong></summary>

1. Call `lovense_status` to see the state, then `ache_devices`
   (or `lovense_toys`) to see what is connected. Discovery arms
   nothing.
2. Call `lovense_arm` — the explicit act that makes output
   possible. Nothing else arms the server.
3. Drive output with `lovense_function`, `lovense_pattern`, or
   `lovense_preset`. Strengths above the configured ceiling are
   refused outright.
4. `lovense_stop` zeroes everything and latches the master off,
   in any state, at any time.

A scripted end-to-end smoke over the mock transport ships in
`mcp/scripts/stdio-smoke.sh`.

</details>

<details>
<summary><strong>About ache</strong></summary>

- <strong>What it is</strong> — a stdio MCP server (`ache`, in
  [`mcp/`](mcp/README.md)) that speaks for every route below
  behind a single tool surface. It contains no credentials.

<hr>

- <strong>What it connects</strong> — Lovense toys over the Standard API
  local Game Mode route, devices over the embedded Buttplug.io
  provider, and two opt-in cloud routes: the Lovense Server API
  and the XToys webhook route. TCode multi-axis devices (SR6 /
  OSR2 / SSR1) are driven through the program engine.

<hr>

- <strong>The safety model</strong> — the master switch starts off and
  nothing moves until a session is deliberately armed with
  `lovense_arm`. Every output passes the one pure `decide()`
  gate, and a strength above the configured ceiling is refused
  outright — never silently clamped down and sent. `lovense_stop`
  zeroes every device on every provider and is always available.

<hr>

- <strong>Lana</strong> — ache's guide and companion. Her room is the ache
  GUI, and she walks you through the catalogue, the trial
  sessions, and the lexicon. She is passionate about people
  enjoying their toys, with consent and privacy at the forefront
  of everything she does: the local routes stay on your own
  machine, and the cloud routes exist only if you opt in.

<hr>

- <strong>Work in progress</strong> — ache is under active development;
  expect rough edges and changing configuration. See the
  Quickstart below.

<strong>Start here</strong>

- [mcp/README.md](mcp/README.md): ache, the unified haptics MCP
  server — its safety contract, tool surface, and configuration.
- [xtoys/](xtoys/): the XToys route's reference script
  (`ache-bridge.js`, published here per the Owner's Q6 ruling) and
  its wiring guide.
- [CHECKLIST.md](CHECKLIST.md): the phased work list, account and
  console setup first, code last.
- [TESTING.md](TESTING.md): the test ladder for the integration,
  mock first, live hardware last and gated.
- [DOCS-NOTES.md](DOCS-NOTES.md): condensed notes from the official
  Lovense developer documentation (read 2026-10-20), including the
  per-plugin capability matrix and the sub-pages still to read.
- [TOYS.md](TOYS.md): the current Lovense developer-program toy
  catalog (24 devices with product pages).
- [EXAMPLES.md](EXAMPLES.md): three Lovense games read as design
  references (Projekt Melody, Iced Coffee with Breastmilk,
  CumPartment), with what a game takes from each.

</details>
</details>
</div>
<div align="center">
<details>
<summary><strong>Roadmap</strong></summary>

- **Now — v1.6.1.** The unified gated server at 1.6.x: five
  providers (Lovense local Game Mode, embedded Buttplug, opt-in
  Server API, opt-in XToys webhook, TCode) behind one tool
  surface of **16 tools**, every output through the pure
  `decide()` gate. The MCP Registry listing under
  `io.github.NTRanch/ache` is live. 1.6.1 is a documentation
  stamp: this roadmap and the `mcp/README.md` tool reference
  regenerated to the shipped surface.
- **Shipped — *Symphony*.** The multi-toy score layer planned
  as v1.1.0 shipped as the `ache_score_start` tool: per-device
  parts planned atomically through the same gate, concurrent
  dispatch, one ensemble latching stop.
- **Shipped — the program engine (1.4.0).** `ache_program_load`
  / `ache_program_run` / `ache_program_stop` /
  `ache_program_event`: frozen pattern, funscript, pack, depth,
  automation and session specs, every emitted command re-gated
  at emission time.
- **Shipped — Server API provider.** Optional internet remote
  play — off by default, behind the same gate, developer token
  held in the user's password store, QR pairing as an explicit
  user act. Local custody stays the default.
- **Shipped — game support with devices.** Games integrate
  ache directly: the `ache.game/v1` game-event surface
  (registered sources only; `pulse` / `set` / `position` /
  fail-closed `threshold_stop` kinds; character haptic
  profiles) and the `ache.rumble/v1` input direction, so
  in-game events drive devices through the same gated tool
  surface. The design references in [EXAMPLES.md](EXAMPLES.md)
  were the research base (connection UX, capability reads,
  mapped output envelopes).
- **Shipped — sub-second pulses (1.6.0).** The gate's duration
  unit is milliseconds (1..=3_600_000 ms — the same 3600 s
  ceiling, a 1 ms floor); `ache.game/v1` pulses may carry a
  shaped `duration_ms`, refused by name outside the bounds.
- **In production.** A live interactive demo: an animated performer
  whose reactions are driven in real time through ache, with
  genuine live device switching between toys on screen.
- **Design stage.** Muse Gadgets: a physical stop button and an
  e-ink status surface for the gate's state (armed, ceiling,
  watchdog) — hardware witnesses to the contract, not decorations.
- **Hardware ladder.** Live-device verification rungs, mock first,
  hardware last and gated, per [TESTING.md](TESTING.md).

</details>
</div>
<div align="center">
<details>
<summary><strong>Toy coverage</strong></summary>

ache covers the full Lovense catalog below. One honesty rule governs
the whole table: Lovense publishes no static per-toy function list —
a connected toy *reports* its functions at runtime (`GetToys`), and
ache reads the reported capabilities and drives only what is
reported. The functions below are the expected reported set per toy.
Features with no API action (heating, tapping, touch-sense) are
named as app-only or input-only — the gate refuses them by name
rather than pretending to map them.

Routes: **GM** = Lovense Game Mode / Standard API via the Remote
app (local LAN); **BLE** = direct Bluetooth via the embedded
Buttplug provider.

| Toy | How ache controls it | Route |
| --- | --- | --- |
| [Ambi](https://www.lovense.com/p/Dev_Ambi) | Vibrate | GM + BLE |
| [Calor](https://www.lovense.com/p/Dev_Calor) | Vibrate — heating is app-only (no API action; refused by name) | GM + BLE |
| [Diamo](https://www.lovense.com/p/Dev_Diamo) | Vibrate (multi-motor) | GM + BLE |
| [Dolce](https://www.lovense.com/p/Dev_Dolce) | Vibrate ×2 motors | GM + BLE |
| [Domi 2](https://www.lovense.com/p/Dev_Domi2) | Vibrate | GM + BLE |
| [Edge 2](https://www.lovense.com/p/Dev_Edge2) | Vibrate ×2 motors | GM + BLE |
| [Exomoon](https://www.lovense.com/p/Dev_Exomoon) | Vibrate (generic BLE match) | GM + BLE |
| [Ferri](https://www.lovense.com/p/Dev_Ferri) | Vibrate | GM + BLE |
| [Flexer](https://www.lovense.com/p/Dev_Flexer) | Vibrate ×2 + Fingering (modelled as a rotate feature on BLE) | GM + BLE |
| [Gemini](https://www.lovense.com/p/Dev_Gemini) | Vibrate ×2 motors | GM + BLE |
| [Gravity](https://www.lovense.com/p/Dev_Gravity) | Vibrate + Thrusting (modelled as oscillate on BLE) | GM + BLE |
| [Gush](https://www.lovense.com/p/Dev_Gush) | Vibrate | GM + BLE |
| [Hush 2](https://www.lovense.com/p/Dev_Hush2) | Vibrate | GM + BLE |
| [Hyphy](https://www.lovense.com/p/Dev_Hyphy) | Vibrate ×2 motors | GM + BLE |
| [Kraken](https://www.lovense.com/p/Dev_Kraken) | Vibrate (generic BLE match) | GM + BLE |
| [Lapis](https://www.lovense.com/p/Dev_Lapis) | Vibrate ×3 motors (tip / internal / external) | GM + BLE |
| [Lush 3](https://www.lovense.com/p/Dev_Lush3) | Vibrate | GM + BLE |
| [Max 2](https://www.lovense.com/p/Dev_Max2) | Vibrate + Pump + Suction (pump modelled as constrict on BLE) | GM + BLE |
| [Nora](https://www.lovense.com/p/Dev_Nora) | Vibrate + Rotate | GM + BLE |
| [Osci 2](https://www.lovense.com/p/Dev_Osci2) | Vibrate + Oscillate on GM; BLE models vibration only | GM + BLE |
| [Ridge](https://www.lovense.com/p/Dev_Ridge) | Vibrate + Rotate | GM + BLE |
| [Sex Machine](https://www.lovense.com/p/Dev_SexMachine) | Oscillate | GM + BLE |
| [Solace](https://www.lovense.com/p/Dev_Solace) | Thrusting + Fingering on GM; oscillate only on BLE | GM + BLE |
| [Vulse](https://www.lovense.com/p/Dev_Vulse) | Vibrate + Thrusting on GM; BLE models vibration only | GM + BLE |
| [Lush 4](https://lovense.store/) | Vibrate — LED tail lighting is app-only | GM + BLE |
| [Lush 2](https://lovense.store/) | Vibrate | GM + BLE |
| [Lush Mini](https://lovense.store/) | Vibrate (generic BLE match) | GM + BLE |
| [Glint](https://lovense.store/) | Vibrate (generic BLE match) — touch-sense is input-only, never an output | GM + BLE |
| [Spinel](https://lovense.store/) | Vibrate + Thrusting (modelled as oscillate on BLE) — heating is app-only | GM + BLE |
| [Fizz](https://lovense.store/) | Suction — tapping has no API action; refused by name | GM + BLE |
| [Mission 2](https://lovense.store/) | Vibrate — touch-sense is input-only, never an output | GM + BLE |
| [Velvo](https://lovense.store/) | Vibrate + Rotate (the rolling bead is modelled as rotation) | GM + BLE |
| [Tenera 2](https://lovense.store/) | Suction on GM; the generic BLE match does not model suction | GM + BLE |
| [Osci 3](https://lovense.store/) | Vibrate + Oscillate — warming is app-only | GM + BLE |
| [Mini Sex Machine](https://lovense.store/) | Oscillate | GM + BLE |
| [Ferri Reserve](https://lovense.store/) | Vibrate | GM + BLE |
| [Hush](https://lovense.store/) | Vibrate | GM + BLE |
| [Tenera](https://lovense.store/) | Suction on GM; the named BLE definition models vibration only | GM + BLE |

Storefront models (below the developer-program 24 in the table)
link to the Lovense store; per-toy control detail is in the
coverage research behind [TOYS.md](TOYS.md). Solace Pro is covered
by the same gate vocabulary (Position / Stroke / Depth) and is
driven wherever it reports those functions. Hush and Tenera are
earlier models the IoST expansion census (2026-11-30) found
missing from this table; both are named in the embedded BLE
configuration — Hush with its full (vibration) capability, Tenera
modelling vibration only on BLE, its suction reporting on the GM
routes instead.

<details>
<summary><strong>Other brands over BLE (embedded Buttplug provider)</strong></summary>

Any device in the pinned Buttplug device config (12.0.1) is driven
through its raw outputs: vibrate → Vibrate, rotate → Rotate,
oscillate → Oscillate, constrict → Pump (0–3). That already covers
the plain-vibration families (Satisfyer, We-Vibe, Lelo, Magic
Motion, Kiiroo Pearl, MysteryVibe, Svakom, JoyHub and the rest) and
the thrusting machines whose config output is an oscillation speed
(Hismith, Kiiroo PleasureDrive, Fredorch Rotary). Air-pulse toys such
as Satisfyer, Lelo Sona and We-Vibe Melt expose only `vibrate` in
that config, so ache drives them as Vibrate and does not claim a
separate Suction.

Named actions are bound per model only where the config documents
them. Scope is toys for women (IoST Index census, 2026-11-25).

| Device | Outputs (config) | Unified functions | Ceiling source |
| --- | --- | --- | --- |
| JoyHub RoseBUD | vibrate, rotate "Flicker", constrict "Suction" 0–5 | Vibrate, Rotate, Pump, **Suction** (on constrict) | unified 0–20; device 5 steps |
| JoyHub RoseLin | vibrate, rotate, constrict "Suction" 0–4 | Vibrate, Rotate, Pump, **Suction** (on constrict) | unified 0–20; device 4 steps |
| Eropair Thrusting Vibrating Dildo | oscillate "Thruster" 0–100, vibrate | Vibrate, Oscillate, **Thrusting** (on oscillate) | unified 0–20; device 100 steps |
| Fredorch Device | hw_position_with_duration 0–15 (position only) | **Thrusting** only, as a stroke program | gate ceiling picks Fredorch native speed 1–20 one-to-one; travel is the device-reported 0–15 range |

How Fredorch strokes: Thrusting *s* runs whole end-to-end
traverses for `time_sec`, each asked for in Fredorch's own table
time for speed *s* (buttplug_server `fredorch.rs`). Patterns do not
drive it (that is refused by name). Buttplug's stop sends nothing
to a position axis. So stop ends the program, and the traverse
already in flight finishes: about 0.2 s at speed 20, up to 8 s at
speed 1.

Folove devices (Lipstick Bullet, Magic Wearable Vibrator, Smart
Mini Massager, Super Bullet, Telescopic Wearable Massager,
Wearable Butterfly) speak an unauthorized clone of the Lovense
protocol and are identified by the lovense protocol's BLE
manufacturer-data signature (company 620, data prefix [255, 33])
in the pinned configuration. They enumerate as the generic
"Lovense Device" — Folove products on a Lovense-clone wire
identity, never Lovense products — and ache drives them as
Vibrate on the generic definition (0–20). Support is at
family-signature breadth: per-model identity is known only from
hardware and is not claimed. The Telescopic Wearable Massager
and the Wearable Butterfly also carry an oscillator their
hardware evidences; the generic definition does not expose it,
so oscillate is a recorded reduction on those two models, not a
driven function.

Still refused, by class:

- **Position / PositionWithDuration** on any other model. That
  includes every stroker (The Handy, Kiiroo Keon/Onyx/Titan,
  Lovense Solace Pro, TCode): they are out of scope, and ache
  has no evidenced timing for them.
- **Temperature** (JoyHub and Svakom heaters, Umove): there is no
  unified heating function, and an intensity ceiling is not a
  temperature limit.
- **Led** (JoyHub Rainbow/Peacock): light, not haptics.
- **Spray**: there is no unified function for fluid release.

</details>
</details>
</div>
<div align="center">
<details>
<summary><strong>The Lovense surfaces, and which ones are ours</strong></summary>

Lovense publishes several unrelated API families. Keeping them
straight is most of the work:

1. **Standard API (Game Mode, local LAN).** The game talks directly
   to the Lovense Remote app on the player's network. This is
   the game-integration route; a gated bridge implementation already
   exists in the STROBE project (master toggle defaults off, output
   clamped in the bridge, stop is first-class). The server route of
   the Standard API (commands relayed through Lovense's cloud with a
   developer token) was evaluated and rejected for game integration on latency
   and token-custody grounds. For ache itself the posture was later
   amended (D-1451): ache's Server API provider implements the server
   route behind the same gate, opt-in and off by default, with the
   token referenced by password-store path only — see
   [`mcp/README.md`](mcp/README.md).
2. **App Gallery platform API.** For apps hosted inside Lovense
   Remote's App Gallery. This is the surface behind the App Gallery
   Console (public profile, app listings). New territory for the
   studio; Phase 0 and Phase 4 of the checklist cover it.
3. **Pattern Editor / Media Sync SDK.** A web JavaScript SDK
   (`pattern-sdk.js`) that syncs toys to web audio/video, with
   FunScript and Lovense pattern support and an AI sync fallback.
   Relevant only if the studio ships web media; tracked as research
   in Phase 5.
4. **Game engine plugins.** Six Unity plugins (Universal Remote,
   Android, iOS, Windows Bluetooth, USB Dongle, Mac), an Unreal
   Remote plugin, a Windows BLE DLL for C/C++/C#, and a Ren'Py
   plugin. The Unity Windows and Dongle plugins are the evaluation
   candidates for a game's Windows build; see DOCS-NOTES.md for the
   capability matrix.
5. **Native SDKs.** iOS, Android, and Windows SDKs for standalone
   apps. Not currently planned; noted for completeness.

</details>
</div>
<div align="center">
<details>
<summary><strong>Credentials</strong></summary>

Developer credentials (token, key, IV) live in the studio password
store under `lovense/ntr/` and are referenced by path only. They are
never committed to this repo, never pasted into issues or chat, and
are used only by the server-side flows that require them.

</details>
</div>
<div align="center">
<details>
<summary><strong>Official documentation</strong></summary>

- Media Sync / Pattern Editor:
  https://developer.lovense.com/docs/media-sync.html
- Game engine plugins:
  https://developer.lovense.com/docs/game-engine-plugins/
- Native SDKs:
  https://developer.lovense.com/docs/native-sdks.html
- App Gallery Console:
  https://appgallery.lovense.com/remote/console/#/
- Developer dashboard:
  https://www.lovense.com/user/developer/info
- Daddy Style Rust — the engineering standard this repo is written to
  (mdBook source in `book/`): [book/src/introduction.md](book/src/introduction.md)

</details>
</div>
<div align="center">
<details>
<summary><strong>License</strong></summary>

Apache-2.0. See [LICENSE](LICENSE).
</details>
</div>
