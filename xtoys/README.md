# The ache ↔ XToys bridge

ache's XToys provider (DESIGN §5.2 in the ache growth programme
record) drives toys paired in a user's XToys session through
XToys' webhook relay. The script side of that contract lives here,
in this repository, per the Owner's Q6 ruling (2026-11-30).

- [`ache-bridge.js`](ache-bridge.js) — the script's contract logic,
  written once, exactly, in JavaScript. XToys scripts are assembled
  from blocks in the XToys editor (there is no importable text
  script format), so the editor script is a block-for-block
  transcription of this file; the wiring table in step 3 maps every
  operation to its blocks. If a transcription and this file ever
  disagree, this file and DESIGN §5.2 govern.
- This README — how to wire it up, and how to read its failures.

One honest weakening, stated up front because everything below
depends on it: ache's stop is a synchronous zero on its local
routes. On this route the stop crosses XToys' cloud relay and a
browser tab, so what ache claims here is **synchronous dispatch
with acknowledged zero** — its stop call returns only after this
script's ack or a bounded timeout, a timeout is reported as an
unconfirmed zero and latches the route off, and this script keeps
a heartbeat dead-man armed so an unacknowledged stop still ends
output inside its window. ache's status surface states the same
in its provider note.

## Step 1 — Create the webhook (in XToys)

In your XToys session, add a Webhook block (Scripts → Webhook):

- **Private webhook** (recommended): the webhook id alone is the
  address. Treat the id like a password — XToys' own guidance —
  because anyone holding it can send your script messages.
- **Shared webhook**: also note the auth token; ache sends it as an
  `Authorization: Bearer` handshake header.

On the webhook block, enable **"Script can send outbound
messages"**. Without it the script can receive commands but can
never answer a probe or ack a stop, and ache will (correctly)
report the route unreachable / its zeros unconfirmed.

Store the id in the studio password store under the path ache's
config names — the default is `xtoys/webhook-id`:

```sh
pass insert xtoys/webhook-id        # paste the id; it is never committed anywhere
# shared webhook only:
pass insert xtoys/webhook-token     # and set auth_token_pass_entry to this path
```

The id is a bearer capability. It never goes in config (config
names paths only — a literal id refuses the config), never in this
repo, never in a log: ache's error strings never contain the relay
URL, because the URL carries the id.

## Step 2 — Declare the devices (in ache's config)

The webhook cannot enumerate XToys, so a device exists on this
route only as a declaration in ache's config, confirmed live by
the script's probe answer. One `[[xtoys.device]]` per toy block,
with the capabilities the device's Buttplug protocol definition /
IoST record / manufacturer specification supports:

```toml
[xtoys]
enabled = true
webhook_id_pass_entry = "xtoys/webhook-id"

[[xtoys.device]]
slug = "lush-4"            # must match the script's TOYS entry, letter for letter
name = "Lush 4"
[[xtoys.device.capability]]
feature = "Vibrate"
max = 20
```

Rules the config loader enforces: a gate feature must state a
`max` in `1..=` its API maximum (Pump 3, Stroke 100, most others
20) — a declaration may narrow a device, never widen it; a
capability outside the gate vocabulary (an electrical modality
above all) is declared with **no** `max` and is carried unmapped,
refused by the gate by name, never folded into a motor modality.
Class E devices are declared `class_e = true` and are presented
with their class mark on every surface.

## Step 3 — Build the script (in the XToys editor)

Create a custom script and reproduce `ache-bridge.js` with blocks.
The adapter surface the logic runs on, and its block wiring:

| Bridge operation | Editor wiring |
| --- | --- |
| inbound messages | the Webhook block's message trigger → the bridge's `onMessage` dispatch (a switch on the message's `action` field) |
| `adapter.send(msg)` | the Webhook block's send action, with the object built field-for-field |
| `adapter.listToys()` | your session's toy blocks: for each entry in the script's TOYS table, the block's name + its connected state |
| `adapter.set(slug, channel, pct)` | the named toy block's channel setter (e.g. a vibrator block's intensity), value = the message's percent as-is |
| `adapter.zeroToy(slug)` | that block's stop / intensity-0 action on every mapped channel |
| `adapter.zeroAll()` | every driven block's stop action |
| `adapter.every(250ms, janitor)` | a repeating timer block |
| `adapter.now()` | the timer block's clock |

The behaviours to transcribe exactly (they are ache's invariants,
script side): per-function expiry timers (auto-zero at `seconds`);
the heartbeat dead-man (zero everything when heartbeats are silent
past `DEAD_MAN_MS` while output is active); the step-stale zero;
stop → zero first, ack after; nothing resumes after a zero.

Fill in the script's TOYS table: one entry per toy block, `slug`
matching ache's declaration letter for letter, `features` mapping
ache's unified feature names (`Vibrate`, `Rotate`, `Pump`, …) to
the block's own channels. A feature a block cannot do is left out
of its map.

## Step 4 — Verify

1. Start ache with the config; call `ache_devices`. Each declared
   device the script hosts with its toy connected appears as
   `xtoys:<slug>` with `capability_source: "declared"`. A declared
   device that does not appear is absent honestly — check the toy
   is connected in XToys and the slugs match.
2. `lovense_status`: the `xtoys` provider entry reads `ready`, and
   its note states the weakened stop in words.
3. Arm, run one bounded `lovense_function` against the device,
   then `lovense_stop`. The stop returns `stop_sent: true` only
   when the script acked the zero.
4. Kill the XToys tab mid-output (a test, once): the script's
   dead-man cannot run in a dead tab — but ache's stop then reports
   its zero *unconfirmed* and latches the route, which is the
   honest failure this design promises instead of a fake success.

## Reading failures

| ache says | It means |
| --- | --- |
| `secret_unavailable` | the webhook id (or token) could not be loaded from the password store: locked store, missing entry |
| `target_unreachable` (discovery) | the script did not answer the probe: script not running, outbound messages not enabled on the webhook block, or the relay is down |
| `target_unreachable` (stop) | the stop was dispatched but NOT acknowledged in the bound; the zero is unconfirmed and the route is latched off until a fresh probe (`ache_devices`) succeeds |
| `response_invalid` | the script answered the probe with a malformed message: the transcription's probe-reply fields do not match the contract |
| `device_not_found` | the device is not probe-confirmed (run `ache_devices`) or the slug is not declared |
| `provider_unavailable` | the route is latched off after a transport failure, or the provider is disabled |
