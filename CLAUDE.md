# Ache — Claude Code notes

`AGENTS.md` in this repository root is the primary instruction file. Read it first; it covers ache's provider routes, the safety contract, the multi-crate layout, and the build/test routes. This file adds only Claude-Code-specific notes.

## Claude-specific notes

- Load `skills/ache-haptics/SKILL.md` before operating or developing ache — it is the operational map of the 16-tool surface and the gate discipline.
- There is no workspace root: `cargo build` at the repo root is the wrong command. Work inside `mcp/` for the server (or the specific crate you are changing), and use the root `nix flake check` only as the shell gate it actually is.
- Treat any diff touching the master toggle, ceiling, stop path, watchdog, reconnect behavior, or the `decide()` gate as safety-critical: run the full mock-first ladder from `TESTING.md` and call the safety surface out explicitly in your summary. Never test against live hardware — mock transport and fixture toys only, unless the Owner is present and has given the go.
- Defaults are your friend: an unconfigured ache runs mock transport with fixture toys and no real target. If a session appears to have a real target configured, stop and check before sending any output tool call.
- The agent card (`.well-known/agent-card.json`) and `server.json` describe the served surface; if you change the tool surface, check whether they and `mcp/README.md` need to move with it, and say so.
