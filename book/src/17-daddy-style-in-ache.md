# 17. Daddy Style in ache

This book ships inside ache, so the last chapter holds ache to it. Every
claim below names the file it comes from; read them side by side.

## One gate, and it is pure (chapter 5)

Every output the server can produce passes through `decide` exactly once
(`mcp/src/decide.rs`). The gate is pure — no I/O, no clock, no transport —
so the same snapshot and the same intent always produce the same decision,
and the decision can be tested without a device. A deny is final: no tool
schema carries an override parameter, and no caller may retry a denied
intent in altered form on the user's behalf. That is chapter 5's division of
labour made structural: invalid input gets a typed refusal from ordinary
control flow, and there is no second path around it.

## The ceiling refuses (chapter 6)

Ache does not clamp an over-ceiling request down to the limit and send it
anyway. Any requested strength above the configured intensity ceiling —
the function strength, or any value inside a pattern strength list — is
refused outright with `over_ceiling`, and nothing is sent. Bounds in ache
are named constants with units, exactly as chapter 6 requires:
`TIME_SEC_MAX` (3,600 seconds; indefinite output does not exist in this
server), `PATTERN_STRENGTHS_MAX` (50), `PATTERN_INTERVAL_MS_MIN` (101 —
the wire contract requires strictly above 100 ms, so 100 itself is
refused), and `TOY_ID_BYTES_MAX` (128). A target's own narrower API range
still clamps, and the gate says why that is different: it is a
wire-validity translation, not the safety ceiling, and the effective
values are reported back on every allow. Nothing is silently changed.

## The safe state is the default state (chapter 4)

A fresh session starts with the master toggle off: `armed: false` in
`mcp/src/state.rs`, documented there as "the safe state is the default".
Arming starts no output by itself. State follows chapter 4's
validate → prepare → commit → observe shape, and the dangerous transitions
all run one way — toward zero.

## Bounded time, watched (chapters 6 and 8)

The service watchdog polls on a fixed 200 ms cadence (`WATCHDOG_POLL` in
`mcp/src/service.rs`). The watchdog interval itself is a validated
configuration value — `watchdog_secs`, default 5, accepted range 1..=60
(`mcp/src/config.rs`) — parsed and checked like every other input, never
silently defaulted past validation.

## Stop is synchronous and total (chapter 8)

`zero_output` / `send_stop_strict` (`mcp/src/server.rs`) send the wire zero
and latch the master off in the same call, so the zero is synchronous
either way. Every provider is always attempted, even when the first fails:
a panic stop that leaves another provider running because the first one's
send failed is not a stop. The wire zero is sent whenever a target exists —
even when state believes nothing is active, because a panic stop must not
trust a possibly stale belief over a harmless redundant zero. Recovery is
always a fresh explicit arm.

That is the book in one codebase: contracts first, bounds named, the safe
state the default, and failure behaviour decided in advance — care,
expressed as engineering.
