# CLAUDE.md — ache (ache-g5)

Read `AGENTS.md` first: it is the primary instruction file for this
repo. Do not assume another instruction file was auto-loaded. If
anything here conflicts with `AGENTS.md`, surface the conflict
instead of silently weakening the repo rules in `AGENTS.md`.

## Claude Code notes

- Skills discovery: this repo's skill of record is
  `skills/ache-haptics/SKILL.md` (operate or develop ache; the 16
  tools). Also check `.claude/skills/` if present.
- Memory: `.ai/roadmap.md` is the roadmap; lessons live in
  `.ai/memory/lessons.md` via the inbox/promote flow named there.
- Preferred verification route: the mock-first test ladder in
  `TESTING.md` and `bloch task done` (which runs every `verify:`
  command). The live-hardware rung runs only on Owner go +
  presence — never on your own initiative.
- The `decide()` safety gate in `AGENTS.md` is not negotiable in
  code review or edits: master OFF by default, clamped ceiling,
  synchronous stop, no resume on reconnect.
