# Capability doc — ache

- **Server:** ache 1.6.1 (`io.github.NTRanch/ache`)
- **Implementation:** rmcp
- **Protocol era:** 2026-07-28
- **Transport:** stdio
- **Surface of record:**
  - The installed server at `/opt/ache/bin/ache` (bespoke specs generated from source commit `eeb77f9`)
  - This repo's source under `mcp/src/`
- **Evidence rule:** every claim below traces to a live probe of the installed server (2026-12-11) or to source in this tree — file named where it matters.
- **Probe discipline:** ache drives physical devices, so the probe was list/discover plus two read-only calls (`lovense_status`, `ache_devices`) and one resource read only — no arm, output, or stop call was ever issued.
- **Scope:** this doc is descriptive and prescriptive only; it changes no code.
- **Correction of record:**
  - Earlier census material described ache 0.5.0 with eight `ache_*` tools (`ache_context`, `ache_status`, `ache_arm`, `ache_pulse`, …).
  - None of those names exists on the installed surface; the live surface is the 16 tools in §3.

---

## Format spec — the fixed section set for every fleet capability doc

- Every fleet MCP server carries one capability doc in its repo's docs, following this exact section set, in this order:
  - **0. Header**
    - Server name, version, registry name, implementation, protocol era, transport
    - The surface of record (installed binary / card / specs) and the date of the probe the doc rests on
    - Example:
    ```markdown
    # Capability doc — ache

    - **Server:** ache 1.6.1 (`io.github.NTRanch/ache`)
    - **Implementation:** rmcp
    - **Protocol era:** 2026-07-28
    - **Transport:** stdio
    - **Surface of record:** the installed server at `/opt/ache/bin/ache` (probe date 2026-12-11)
    ```
  - **1. Instructions**
    - The server's `instructions` string, drafted to the surveyed pattern (see the fleet instructions survey)
    - First line ≤ 250 chars carrying the key rule (some clients show only the first 250 chars of a deferred server's first line)
    - Call rules paired with skip rules
    - Failure behaviour stated
    - Total ≤ 2,048 chars (the known client truncation ceiling)
    - The doc prints the string verbatim and its two counts
    - Example (excerpt — the string as entered, first and last lines shown):
    ```json
    "instructions": "Output is off by default and nothing arms ache except lovense_arm: read lovense_status and ache_devices first, arm explicitly, and use lovense_stop — always available, never gated — the moment output must end.\n…\nlovense_stop, lovense_disarm, the 5-second heartbeat watchdog, a session drop, and shutdown each zero every device on every provider and latch the master off. Recovery is always a fresh explicit lovense_arm; output never resumes on reconnect."
    ```
  - **2. Capability declarations**
    - Field by field, alphabetical (completions, experimental, extensions, logging, prompts, resources, tools)
    - Current declaration (from a live discover/probe or the code)
    - Recommended declaration
    - The behaviour that backs it — or why it stays undeclared
    - No recommended declaration without the behaviour that backs it
    - Example (one field, entered as ache enters it):
    ```json
    "resources": {}
    ```
    - Example (the field's doc entry):
    ```markdown
    - **Current:** declared `{}`
    - **Recommended:** keep `{}`
    - **Why:** `resources/list` returns exactly one resource (the status board) and `resources/read` renders it from live state; no `subscribe` and no `listChanged` (the list is static per build).
    ```
  - **3. Per-tool annotations**
    - A table over *every* tool from a live `tools/list`
    - The four hints (readOnly, destructive, idempotent, openWorld)
    - Current value (or "unset → spec default") and recommended value
    - Each justified by what the tool does in code
    - The meaning of each hint, with its spec citation
    - Example (one tool's row, and the profile it comes from):
    ```markdown
    | lovense_status | T | F | T | F | Pure read over server-held state; makes no network call. |
    ```
    ```json
    "annotations": { "readOnlyHint": true, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false }
    ```
  - **4. Completions candidates**
    - Which prompt arguments / resource-template variables should complete, and from which server-held set
    - If no surface exists where completions apply, the doc says so plainly, with the evidence
    - Example (the exchange a candidate would serve):
    ```json
    → { "method": "completion/complete",
        "params": {
          "ref": { "type": "ref/prompt", "name": "recall" },
          "argument": { "name": "note", "value": "dec" } } }

    ← { "result": { "completion": {
          "values": ["decisions.md", "december-walk.md"],
          "total": 2, "hasMore": false } } }
    ```
    - Example (the no-surface verdict, as ache's doc states it):
    ```markdown
    - **Verdict: none.** Live probes return -32601 for `prompts/list` and `resources/templates/list`, and the single resource is a fixed URI with no template variables — there is no argument surface a `completion/complete` handler could serve.
    ```
  - **5. Structured-output candidates**
    - Which tools should declare `outputSchema` and return `structuredContent` (schema shape sketched for the top candidates)
    - Which stay text, and why
    - Example (one candidate's declaration):
    ```json
    "outputSchema": { "type": "object", "properties": { "armed": { "type": "boolean" }, "intensity_ceiling": { "type": "integer" }, "watchdog_secs": { "type": "integer" } }, "required": ["armed", "intensity_ceiling"] }
    ```
  - **6. Gaps summary**
    - The delta between current and recommended, ordered by value
    - The implementation backlog this doc creates
    - Example (one gap entry):
    ```markdown
    - **1. `instructions` is one 516-char line whose tool list is stale.**
      - The 250-char first-line window cuts the string before its safety clause, and all four `ache_program_*` tools are missing from it.
      - Fix: replace the string with the §1 draft. One string, no surface change.
    ```

---

## 1. Instructions

- **Status (2026-12-11, branch `pax/ache-mcp-features-20261211`): WIRED.** The §1 draft below is now the `INSTRUCTIONS` const in `mcp/src/service.rs`, verbatim (1,943 chars; first line 209). A unit test pins the first-line/total ceilings and the draft's tool names. One honest residual: the verbatim draft names 13 of 16 tools — `ache_program_load` and `ache_program_run` are named, but `ache_pairing`, `ache_program_stop`, and `ache_program_event` remain unnamed in the draft text; changing that means editing the draft, a doc-first act for a later pass.
- **Current state (pre-wire, of record): present, but defective in form and stale in content.**
  - A live `server/discover` against the installed server returns an `instructions` string of **516 chars on ONE line** — so its first line is 516 chars, over the 250-char ceiling, and a truncating client loses the string before its safety clause ("Output is off by default…") ever appears.
  - Its tool list names only 12 of the 16 live tools — all four `ache_program_*` tools are missing.
  - In source, the string is the `INSTRUCTIONS` const in `mcp/src/service.rs`, set by `get_info`; its own header comment records that the gate clause was reworded 2026-11-29 for the Owner ruling that over-ceiling requests are refused outright, never clamped.
- **Counts (recommended replacement):** 1,943 chars total; first line 209 chars.
- **Cite:** [MCP schema — `instructions` on the discover/initialize result](https://modelcontextprotocol.io/specification/2026-07-28/schema)
- **What you enter** (DRAFT ONLY — no code is changed by this doc):

```json
"instructions": "Output is off by default and nothing arms ache except lovense_arm: read lovense_status and ache_devices first, arm explicitly, and use lovense_stop — always available, never gated — the moment output must end.\nache is the unified haptics server: Lovense local Game Mode, an embedded Buttplug server, the opt-in Lovense Server API, and TCode devices behind one surface. Every output on every provider passes the single pure decide() gate in front of the wire.\nDiscovery is safe while disarmed and arms nothing: lovense_status, lovense_toys, ache_devices, and ache_device are reads; call them freely before any arm decision. ache_program_load likewise causes no output — it validates and stores one frozen spec.\nOutput tools — lovense_function, lovense_pattern, lovense_preset, ache_score_start, ache_program_run — require the armed state and a configured target, and every duration is bounded; indefinite output does not exist here. Stop any active output before starting another.\nNever arm to discover, and never arm speculatively: if the question is only about state, devices, or pairing, do not call lovense_arm or any output tool at all.\nAn over-ceiling strength is refused outright (over_ceiling) — nothing is sent; do not retry it lower by guessing, report the refusal. Within the ceiling the gate clamps to the device's own range and the result reports the effective values actually sent.\nRead every refusal by its code — not_armed, target_unconfigured, provider_unavailable, device_not_found, capability_unsupported — and stop: a refusal is the fail-closed gate working, not an error to route around. Bad arguments are a JSON-RPC error; operational failures return isError with the typed code.\nlovense_stop, lovense_disarm, the 5-second heartbeat watchdog, a session drop, and shutdown each zero every device on every provider and latch the master off. Recovery is always a fresh explicit lovense_arm; output never resumes on reconnect."
```

- **Drafting notes** — each rule traces to the live surface or to `mcp/src/decide.rs` / `mcp/src/server.rs`:
  - The fail-closed core is `decide_plan` in `mcp/src/decide.rs`: `gate_output` refuses `target_unconfigured` first, then `not_armed`; the ceiling refuses outright (`over_ceiling`); only the target's own range clamps.
  - Stop is the gate's documented exception in the same function: `OutputIntent::Stop` is allowed in every state.
  - The watchdog figure (5 s) and ceiling behaviour are confirmed live in the `lovense_status` payload (`watchdog_secs: 5`, `intensity_ceiling: 20` on the mock transport).

## 2. Capability declarations

- **Source:** the live `server/discover` result (installed server, 2026-12-11).
- **Current declarations, as returned:**

```json
"capabilities": {
  "extensions": { "io.modelcontextprotocol/tasks": {}, "io.modelcontextprotocol/ui": { "mimeTypes": ["text/html;profile=mcp-app"] } },
  "resources": {},
  "tools": {}
}
```

- **Net:**
  - The declared set is honest against the live surface — every declared item was verified live or in source below.
  - One reproducibility caveat, not a declaration defect: the `resources` declaration and the `ui` extension are served by the installed build (specs sourceCommit `eeb77f9`, on `origin/main`) but are **not reproducible from local `main`** (`efb818d`, an ancestor of `eeb77f9`, whose tree carries no board source) — see §6 gap 4.
  - In source on `main`, `get_info` (`mcp/src/service.rs`) enables tools only; the extensions and resources declarations arrive through the rmcp Apps/tasks surface of the installed lineage.

### completions

- **Current:** undeclared
- **Recommended:** stay undeclared
- **Why:**
  - No surface exists for completions to attach to: live `prompts/list` and `resources/templates/list` answer `-32601` (see §4).
  - Declaring it would promise a handler with nothing to complete.
- **Cite:** [MCP — Completion](https://modelcontextprotocol.io/specification/2026-07-28/server/utilities/completion)
- **What you enter** (only if a surface existed — ache enters nothing):

```json
"completions": {}
```

### experimental

- **Current:** undeclared
- **Recommended:** stay undeclared
- **Why:**
  - The server offers no experimental, non-standard capability.
  - Everything it does is in the era's core surface or the two declared extensions.
- **Cite:** [MCP schema — `experimental` capability map](https://modelcontextprotocol.io/specification/2026-07-28/schema)
- **What you enter** (ache enters nothing):

```json
"experimental": {}
```

### extensions

- **Current:** `io.modelcontextprotocol/tasks: {}` and `io.modelcontextprotocol/ui` with `mimeTypes: ["text/html;profile=mcp-app"]`
- **Recommended:** keep both, unchanged
- **Why:**
  - `ui` is backed live: `resources/list` returns the `ui://ache/status-board` board, `resources/read` renders it, and `ache_devices` carries the `_meta.ui.resourceUri` link.
  - `tasks` is backed in source on `main`: the tasks + decision-receipts landing (SEP-2663) is in this tree's history.
  - The `ui` backing source is the divergence of §6 gap 4 — it lives on the `origin/main` lineage, not local `main`.
- **Cite:** [MCP — Extensions overview](https://modelcontextprotocol.io/extensions/overview)
- **What you enter:**

```json
"extensions": { "io.modelcontextprotocol/tasks": {}, "io.modelcontextprotocol/ui": { "mimeTypes": ["text/html;profile=mcp-app"] } }
```

### logging

- **Current:** undeclared
- **Recommended:** stay undeclared
- **Why:**
  - The server emits no `notifications/message`; its startup lines go to stderr (observed in the probe).
  - Logging is also deprecated in the 2026-07-28 era.
- **Cite:** [MCP — Logging](https://modelcontextprotocol.io/specification/2026-07-28/server/utilities/logging)
- **What you enter** (ache enters nothing):

```json
"logging": {}
```

### prompts

- **Current:** undeclared
- **Recommended:** stay undeclared
- **Why:**
  - The server defines no prompts.
  - Its guidance to callers belongs in `instructions` (§1), not in prompt templates it does not have.
  - One wart, recorded in §6 gap 3: `prompts/list` answers `-32601` instead of an empty list.
- **Cite:** [MCP — Prompts](https://modelcontextprotocol.io/specification/2026-07-28/server/prompts)
- **What you enter** (ache enters nothing):

```json
"prompts": { "listChanged": false }
```

### resources

- **Current:** declared `{}`
- **Recommended:** keep `{}`
- **Why:**
  - Backed live: `list_resources` returns exactly one resource (the status board) and `read_resource` renders it from live state; the board is read-only — it arms nothing and causes no output.
  - No `subscribe` — no resource-update notifications exist.
  - No `listChanged` — the list is one static entry per build; both flags correctly absent.
- **Cite:** [MCP — Resources](https://modelcontextprotocol.io/specification/2026-07-28/server/resources)
- **What you enter:**

```json
"resources": {}
```

### tools

- **Current:** declared `{}`
- **Recommended:** keep `{}`
- **Why:**
  - Backed: 16 tools served from the raw compiled-in definitions (`tool_list()` in `mcp/src/server.rs`, carried field-for-field by `build_tools()` in `mcp/src/service.rs`; a source test asserts the served list serializes back value-equal to the definitions).
  - No `listChanged` — the tool list cannot change within a build, so the flag's absence is accurate.
- **Cite:** [MCP — Tools](https://modelcontextprotocol.io/specification/2026-07-28/server/tools)
- **What you enter:**

```json
"tools": {}
```

## 3. Per-tool annotations

- **Source:** live `tools/list` against the installed server — **16 tools**, and every one carries all four hints explicitly; ache sets annotations from birth (the raw definitions in `mcp/src/server.rs` carry them, and `build_tools()` in `mcp/src/service.rs` passes them through field-for-field).
- **Defaults:** "spec default" never applies, because nothing is unset.
- **Verdict up front:** every current value is also the recommended value; the two rows worth a reader's attention (the arm/disarm openWorld asymmetry, and `ache_pairing`'s mixed read/write shape) are justified in their rows, not corrected.
- **Cite:** [MCP — Tools (annotations)](https://modelcontextprotocol.io/specification/2026-07-28/server/tools)
- **What you enter — the read profile:**

```json
"annotations": { "readOnlyHint": true, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false }
```

- **What you enter — the gated-output profile:**

```json
"annotations": { "readOnlyHint": false, "destructiveHint": false, "idempotentHint": false, "openWorldHint": true }
```

- **What each hint means** (spec wording, [MCP schema — `ToolAnnotations`](https://modelcontextprotocol.io/specification/2026-07-28/schema)):
  - **`readOnlyHint`** — if true, the tool does not modify its environment.
    - Default when omitted: **false**.
    - Cite: [MCP schema — `ToolAnnotations`](https://modelcontextprotocol.io/specification/2026-07-28/schema)
  - **`destructiveHint`** — if true, the tool may perform destructive updates to its environment; if false, the tool performs only additive updates.
    - Meaningful only when `readOnlyHint` is false.
    - Default when omitted: **true**.
    - Cite: [MCP schema — `ToolAnnotations`](https://modelcontextprotocol.io/specification/2026-07-28/schema)
  - **`idempotentHint`** — if true, calling the tool repeatedly with the same arguments will have no additional effect on its environment.
    - Meaningful only when `readOnlyHint` is false.
    - Default when omitted: **false**.
    - Cite: [MCP schema — `ToolAnnotations`](https://modelcontextprotocol.io/specification/2026-07-28/schema)
  - **`openWorldHint`** — if true, the tool may interact with an "open world" of external entities; if false, the tool's domain of interaction is closed.
    - The schema's own example: the world of a web search tool is open, whereas that of a memory tool is not.
    - Default when omitted: **true**.
    - Cite: [MCP schema — `ToolAnnotations`](https://modelcontextprotocol.io/specification/2026-07-28/schema)
  - **Standing caveat (the schema's own note):** all annotation properties are *hints* — they are not guaranteed to faithfully describe tool behaviour, and clients should never make tool-use decisions based on annotations received from untrusted servers.
    - Cite: [MCP — Tools](https://modelcontextprotocol.io/specification/2026-07-28/server/tools)

### Reads

- **Verdict:** the current profile is correct for all four; no change recommended.
- **Why:** each is a read over server-held or provider-reported state with no output side effect — discovery is explicitly safe while disarmed and arms nothing (tool definitions, `mcp/src/server.rs`).

| Tool | readOnly | destructive | idempotent | openWorld | Justification (from the tool definitions) |
|---|---|---|---|---|---|
| lovense_status | T | F | T | F | Reports server state, arm state, ceiling, watchdog window, version; makes no network call. The one closed-world read. |
| lovense_toys | T | F | T | T | Discovery only, but on the real transport it makes one GetToys request to the configured app — an external entity, so openWorld T is exact. An unreachable app is an error, never an empty list. |
| ache_devices | T | F | T | T | Unified discovery across every provider; also the status board's backing tool (the `_meta.ui` link is not an annotation concern). A provider that cannot enumerate reports its typed error in its entry. |
| ache_device | T | F | T | T | One device by unified id, capabilities as data; an unseen device is a typed `device_not_found`, not a claimed absence. |

### Gate and output writes

- **Verdict:** the current profiles are correct for all twelve; no change recommended.
- **Why:** no tool on this surface deletes or overwrites stored data, so destructiveHint F is right throughout — including for the stops, whose effect (zeroing live output) is the safety act itself, not a destructive update. The arm/disarm openWorld asymmetry is real behaviour, not an inconsistency: arming sends nothing to any device (openWorld F), while disarming zeroes active output on the wire synchronously before it answers (openWorld T).

| Tool | readOnly | destructive | idempotent | openWorld | Justification |
|---|---|---|---|---|---|
| lovense_arm | F | F | T | F | Flips the master latch only; starts no output by itself and contacts no device. Refuses without a configured target. Re-arming while armed converges — idempotent T. |
| lovense_disarm | F | F | T | T | Master off; active output is zeroed on the wire synchronously before the call answers — device contact, so openWorld T where arm is F. |
| lovense_function | F | F | F | T | One function at one strength for a bounded duration, through `decide()`; over-ceiling refused outright, in-range clamped to the feature range, effective values reported. A repeat is a new output — idempotent F. |
| lovense_pattern | F | F | F | T | A stepped strength sequence built by the server from validated parts; any step above the ceiling refuses the whole pattern in code. |
| lovense_preset | F | F | F | T | A built-in Remote preset for a bounded duration; names outside the built-in list are refused, never guessed. |
| lovense_stop | F | F | T | T | Panic zero on every device on every provider, synchronously, latching the master off. readOnly F is exact — it modifies the environment (that is its purpose); repeated stops converge, so idempotent T. Always available and never gated (`decide.rs`: Stop is allowed in every state). |
| ache_score_start | F | F | F | T | Atomically plans every part, then starts concurrent per-device streams; any refused part refuses the whole score. |
| ache_pairing | F | F | F | T | Mixed shape, annotated at its write end: `action: "status"` is a presence-only read (never a secret value), `action: "request_qr"` is an outward act against the Lovense Server API. The single write profile is the safe-side description; splitting it is §6 gap 5. |
| ache_program_load | F | F | T | F | Validates one frozen spec whole and stores it in the program library, hashed; never executes, causes no output, safe while disarmed. Re-loading the same spec converges — idempotent T. Closed world: server-held library only. |
| ache_program_run | F | F | F | T | Runs one loaded program; every proposed command passes `decide()` at emission time; heartbeat required — silence past the watchdog window zeroes everything. |
| ache_program_stop | F | F | T | T | The synchronous stop for a running program (TCode devices get DSTOP), master latched off, then the run artefact. Always available. |
| ache_program_event | F | F | F | T | One named event to the running program; intensities never arrive from outside, slider values are clamped to the variable's range, and a stop input is the synchronous stop applied at once. |

## 4. Completions candidates

- **Verdict: none — plainly, with the evidence.**
- **Why:**
  - Completions attach to prompt arguments and resource-template variables.
  - Live probes of the installed server answer `-32601` ("unknown method") for both `prompts/list` and `resources/templates/list`.
  - The single resource is a fixed URI (`ui://ache/status-board`) with no template variables.
  - There is no argument surface a `completion/complete` handler could serve, so the `completions` capability stays undeclared (§2).
- **The near-miss worth recording:**
  - `ache_device`'s `device` argument — and the `device` argument on the output tools — is chosen from a server-held set (unified ids returned by `ache_devices`, e.g. `buttplug:0`, `lovense:<toy id>`), which *looks* like a completions candidate.
  - But completions do not apply to tool arguments — only to prompt arguments and resource-template variables.
  - If ache ever grows prompts (e.g. a "session" prompt taking a device argument), that argument becomes the first real candidate, completing from the unified device registry.
  - Until then: nothing to build.
- **Cite:** [MCP — Completion](https://modelcontextprotocol.io/specification/2026-07-28/server/utilities/completion)
- **What you enter** (the exchange shape, for when a surface exists — ache serves none today):

```json
→ { "method": "completion/complete",
    "params": {
      "ref": { "type": "ref/prompt", "name": "recall" },
      "argument": { "name": "note", "value": "dec" } } }

← { "result": { "completion": {
      "values": ["decisions.md", "december-walk.md"],
      "total": 2, "hasMore": false } } }
```

## 5. Structured-output candidates

- **Status (2026-12-11, branch `pax/ache-mcp-features-20261211`): WIRED for all 16 tools.** `call_tool_result` in `mcp/src/service.rs` now sets `structuredContent` from the success payload's JSON (error results stay text-only, as recommended below), and every tool declares an `outputSchema` pinned from its handler's actual return value in `mcp/src/server.rs` (required lists name only fields present on every success path). Live probe of the branch build: `tools/list` shows 16/16 outputSchemas; `lovense_status` and `ache_devices` return structuredContent. The candidate sketches below stand as the pre-wire record.
- **The finding (pre-wire):**
  - No tool returns `structuredContent`, and none declares an `outputSchema` — verified live on `lovense_status` and `ache_devices`, whose results are a single text block each.
  - Yet every payload already *is* stable JSON: the handler path produces a JSON value and `call_tool_result` in `mcp/src/service.rs` pretty-prints it into the text block and drops the structure at that one site.
- **Recommendation:** return `structuredContent` from that wrapper and declare `outputSchema` — the payload discipline exists; the carriage and the declaration don't.
- **Cite:** [MCP — Tools (`outputSchema` / `structuredContent`)](https://modelcontextprotocol.io/specification/2026-07-28/server/tools)

- **Candidate 1 — lovense_status** (the state read every session starts with; shape observed live in full)
  - **What you enter:**

```json
"outputSchema": { "type": "object", "properties": { "armed": { "type": "boolean" }, "intensity_ceiling": { "type": "integer" }, "output_active": { "type": "boolean" }, "state": { "type": "string" }, "transport": { "type": "string" }, "watchdog_secs": { "type": "integer" }, "providers": { "type": "object" }, "server": { "type": "object", "properties": { "name": { "type": "string" }, "version": { "type": "string" } } } }, "required": ["armed", "intensity_ceiling", "state"] }
```

- **Candidate 2 — ache_devices / ache_device** (the unified registry; envelope and device fields observed live)
  - **What you enter:**

```json
"outputSchema": { "type": "object", "properties": { "count": { "type": "integer" }, "devices": { "type": "array", "items": { "type": "object", "properties": { "id": { "type": "string" }, "provider": { "type": "string" }, "name": { "type": "string" }, "battery": { "type": ["integer", "null"] }, "capabilities": { "type": "array", "items": { "type": "object", "properties": { "feature": { "type": "string" }, "max": { "type": ["integer", "null"] } } } } } } }, "providers": { "type": "object" } } }
```

- **Candidate 3 — lovense_function / lovense_pattern / lovense_preset** (the output receipts)
  - The result reports the effective values actually sent after the gate's clamp — exactly the fields a caller must consume as data, not parse out of text.
  - Shape to be pinned from the handlers' return values at implementation time (the probe issued no output call, by discipline).
  - **What you enter:**

```json
"outputSchema": { "type": "object", "properties": { "effective": { "type": "object" }, "clamped": { "type": "boolean" } } }
```

- **Candidate 4 — ache_program_stop** (the run artefact: commands, clamps, stop reason, stream hash)
  - A receipt a caller archives; the stream hash is meaningless as prose.
  - **What you enter:**

```json
"outputSchema": { "type": "object", "properties": { "stop_reason": { "type": "string" }, "stream_hash": { "type": "string" } } }
```

- **The remaining tools** (lovense_toys, lovense_arm, lovense_disarm, lovense_stop, ache_score_start, ache_pairing, ache_program_load, ache_program_run, ache_program_event):
  - Follow the same pattern at lower urgency — declare once each shape is pinned.
  - `ache_program_load`'s receipt (the spec hash) is the first of these: it is the caller's handle for the later run.
- **What stays text: error results, deliberately.**
  - Protocol misuse is a JSON-RPC error; operational failures return `isError` results whose text is the typed error (`{code, class, message}` — codes named in `mcp/src/error.rs`).
  - That text is already machine-shaped JSON; the `isError` flag and the code carry the machine-readable part.
  - Forcing refusals under a success `outputSchema` would spend schema budget where no client needs it.

## 6. Gaps summary — the backlog this doc creates, ordered by value

- **1. RESOLVED on `pax/ache-mcp-features-20261211` (2026-12-11) — `instructions` is one 516-char line, over the first-line ceiling, with a stale tool list.** (Residual: the verbatim draft names 13/16 tools; see §1 status.)
  - The highest-leverage gap on a safety-critical surface: a client showing only the first 250 chars cuts the string mid-tool-list, before "Output is off by default" — the one clause every caller most needs.
  - The list also omits all four `ache_program_*` tools, so the program surface is invisible to instruction-guided callers.
  - Fix: replace the `INSTRUCTIONS` const in `mcp/src/service.rs` with the §1 draft (1,943 chars; first line 209). One string, no surface change.
- **2. RESOLVED on `pax/ache-mcp-features-20261211` (2026-12-11) — `outputSchema` declared on 0 of 16 tools, and no tool returns `structuredContent`.** Now 16/16 declared and structuredContent wired at the one flatten site.
  - Every payload is already a stable JSON value; `call_tool_result` (`mcp/src/service.rs`) flattens it to pretty text at the last step.
  - Fix: set `structured_content` in that one wrapper and declare the schemas in §5, status/devices first.
- **3. RESOLVED on `pax/ache-mcp-features-20261211` (2026-12-11) — `prompts/list` and `resources/templates/list` answer `-32601` instead of empty lists.** The era guard now answers both with empty lists (the ping shape), and the service layer answers the same for in-process SDK calls; both capabilities stay undeclared. Live probe confirms `{"prompts": []}` and `{"resourceTemplates": []}`.
  - The capabilities are honestly undeclared, but era clients probing the lists meet a method error where peer servers return `[]`.
  - Fix: answer both with empty lists (the actor-mcp shape), or leave and document — a client-compat call for the Owner.
- **4. DIVERGENCE — the installed Apps surface is not reproducible from local `main`.**
  - The installed 1.6.1 (specs sourceCommit `eeb77f9`, the MCP Apps status-board landing) is on `origin/main`; local `main` (`efb818d`) is its ancestor and carries no board source.
  - A rebuild from local `main` silently drops the `resources` declaration, the status-board resource, the `ui` extension, and `ache_devices`' `_meta.ui` link, while the agent card keeps advertising them.
  - Fix: land the lineage on `main` — an Owner act, named here, not done by this doc.
- **5. `ache_pairing`'s two actions sit under one write profile.**
  - `status` is a presence-only read; `request_qr` is an outward act. One annotation set cannot describe both exactly.
  - Minor, and the current profile errs on the safe side — recorded, not urged.
- **Everything else probed needs no work:**
  - The capability declarations and both extensions
  - All 16 tools' annotations
  - The absence of completions and prompts
