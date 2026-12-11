# The ache decision-receipt extension — `ai.qompass/ache-receipt`, revision `"1"`

A vendor extension to the Model Context Protocol, spoken by the
ache server (the estate's unified haptics MCP) from version 1.6.0.
It follows the estate's receipt convention: the pattern of record
is the phlowgard receipt extension
(`ai.qompass/phlowgard-receipt`), and this document is the full
specification an independent implementer can build against. The
implementation is `mcp/src/receipt.rs` in this repository.

Plain words: ache is a safety-gated actuation server. Every output
passes one gate (`decide()`), and the gate's decisions — allow or
deny — are the safety record of the session. This extension lets
a client collect those decisions as **signed receipts**: small,
forwardable attestations that state what was actuated, the
parameters as authorised, when the decision was made, and the arm
state it executed under. A third party holding the signer's public
keys can verify a receipt without trusting the session, the
client, or the transcript.

The extension is a carriage, never a gate. It cannot allow, deny,
or alter any call; it never actuates; and when it is not
negotiated, or no signer is configured, the server's behaviour is
byte-for-byte the core behaviour.

## 1. Identifier and revision

- Extension identifier: `ai.qompass/ache-receipt`
- Revision: `"1"` (a string, from day one)

## 2. Advertisement

When — and only when — the operator has configured a receipt
signer (§6), the server's capabilities carry:

```json
"extensions": {
  "ai.qompass/ache-receipt": { "revision": "1" }
}
```

Without a configured signer the extension is not advertised:
advertising an extension the server cannot honour would be a
false claim.

## 3. Negotiation

Negotiation rides the era's per-request client-capabilities
channel: the client names the extension in the
`io.modelcontextprotocol/clientCapabilities` object of a
request's `_meta`, under `extensions`, e.g.:

```json
"_meta": {
  "io.modelcontextprotocol/clientCapabilities": {
    "extensions": { "ai.qompass/ache-receipt": { "revision": "1" } }
  }
}
```

Rules:

- A named entry with revision `"1"`, or with no `revision` field,
  negotiates the extension for that request.
- A named entry with any other revision does not negotiate it;
  the request runs core behaviour. There is no error.
- Absence is not an error: it is the ordinary core session.

Negotiation is per request, evaluated from that request's own
`_meta`.

## 4. Receipt-bearing calls

A receipt is issued for a call exactly when the server's gate
made a decision on it:

| Tool | Gate | Notes |
| --- | --- | --- |
| `lovense_arm` | `arm` | The arm precondition: target configured, or the refusal. |
| `lovense_function` | `decide` | The gate's decision on the function intent. |
| `lovense_pattern` | `decide` | The gate's decision on the pattern intent. |
| `lovense_preset` | `decide` | The gate's decision on the preset intent. |
| `ache_program_run` | `decide` | The start's up-front gate checks (target configured, master armed) and the successful start. A program's mid-run emission decisions are attested by the run artefact's stream hash, not per-emission receipts. |

Both outcomes are receipted: an allow and a deny each attest a
decision. A receipt attests the **gate's decision**, not delivery:
an allow whose send then fails (a session drop) still carries its
allow receipt, and the call result says what happened.

No receipt is issued when no gate decision occurred — a refusal
before the gate (argument shape, an unknown session, pattern or
pack, a compile failure, a busy surface, a device that cannot be
resolved) produces the ordinary refusal and nothing else. A
receipt is never fabricated for an act that was not decided.

Stops (`lovense_stop`, `lovense_disarm`, `ache_program_stop`) are
not receipted: they are always permitted and there is no decision
to attest. Read-only calls are not receipted.

## 5. Carriage

The receipt rides the call's own result, under `_meta`:

```json
"_meta": { "ai.qompass/ache-receipt": { ...receipt... } }
```

- For an ordinary call, `_meta` sits on the `CallToolResult`.
  Ache's operational denials are `isError` tool results (not
  protocol errors), and the deny receipt rides them the same way.
  Protocol-level refusals (JSON-RPC errors) are an earlier layer
  than the gate and carry no receipt.
- For a task-shaped `ache_program_run` (SEP-2663), the start's
  allow receipt rides the `CreateTaskResult`'s `_meta`; a start
  refused at the gate returns the synchronous error result, whose
  `_meta` carries the deny receipt, and no task exists.

## 6. The signer

The signer is operator configuration, never client input:

- The environment variable `ACHE_RECEIPT_KEY_FILE` names a JSON
  key file: `{"ed25519_seed": "<64 hex>", "mldsa65_seed": "<64 hex>"}`
  (each value is 32 bytes of hex).
- The key material lives in that file only. The server's TOML
  configuration carries no credentials, by standing law, and gains
  no receipt option.
- A named-but-broken key file (missing, malformed, a seed of the
  wrong length) is a startup failure (the stdio binary exits 2,
  like a refused configuration) — a configured signer never
  silently disables.

## 7. The receipt

Fields, in the canonical order the signatures cover:

| Field | Meaning |
| --- | --- |
| `extension` | `"ai.qompass/ache-receipt"` |
| `revision` | `"1"` |
| `decision` | `"allow"` or `"deny"` |
| `decider` | `"ache"` |
| `gate` | `"decide"` or `"arm"` (see §4) |
| `tool` | The tool the decision was made for |
| `action_digest` | SHA-256, hex, over the canonical action (§8) |
| `authorised` | Allow: the effective values actually sent (the gate's `effective`, post-clamp). For a program start: `{session, session_hash, duration_ms, lanes}`. For an arm: `{"armed": true}`. Deny: `null` — a denied actuation authorised nothing |
| `refusal` | Deny: the refusal's error code (e.g. `"over_ceiling"`, `"not_armed"`). Allow: `null` |
| `armed` | The arm state the actuation executed under (allow), or the arm state at the refusal (deny) |
| `issued_at` | Issue time, Unix seconds |
| `signer` | SHA-256, hex, over `ed25519_pk ‖ mldsa65_pk` |
| `signature_ed25519` | Ed25519 signature over the canonical form, hex |
| `signature_mldsa65` | ML-DSA-65 signature over `canonical ‖ signature_ed25519`, hex |

## 8. Canonical form and the action digest

The canonical form is the receipt's unsigned fields as one JSON
object, in the field order of §7, serialised compactly (no
insignificant whitespace). Both signatures cover exactly this
serialisation; verification rebuilds it from a presented receipt
and re-checks both signatures. Fields a receipt carries beyond
the canonical set are not covered and are dropped at verification
— they cannot smuggle meaning past the signature.

The action digest binds the receipt to the exact request without
carrying it: SHA-256 over the compact JSON object
`{"tool": <tool>, "arguments": <the call's arguments object>}`, in
that field order. A parameterless call (`lovense_arm`) digests
against `{}`.

## 9. Signatures and verification

The estate's hybrid pattern, so an attacker must break both:

1. `signature_ed25519` = Ed25519 over the canonical bytes.
2. `signature_mldsa65` = ML-DSA-65 over
   `canonical bytes ‖ signature_ed25519 bytes`.

Both schemes are deterministic: the same decision at the same
second under the same keys produces the identical receipt.

`verify_receipt(receipt, keys)` needs only the receipt and the
signer's public keys (`ed25519` and `mldsa65` verifying keys, hex,
and the `signer` fingerprint they hash to). It returns false for
a malformed receipt, a receipt naming another signer, or either
signature failing. No session state, transcript, or log is
involved.

## 10. Non-goals and invariants

- A receipt never gates: no code path reads a receipt, a draft,
  or the negotiation state to decide anything.
- A receipt path never actuates: issuance happens after the
  dispatch has fully decided and acted.
- Unnegotiated sessions and signer-less servers are byte-for-byte
  the core server, on every surface (the trial-and-compare table
  in the pair's build record is the evidence).
