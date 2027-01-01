# Touch map — ai-mcp-mcp-skill-over-mcp-async-operate-ache

What this skill touches across the estate, extracted from the
bundle's own text. Paths use $-variable form wherever a variable
form exists (path-variable convention, 2026-12-20) and are
machine-named (hatch / primo) where a concrete path remains.

mcp_servers:
  - ache
mcp_tools:
  - ache_device
  - ache_devices
  - ache_pairing
  - ache_program_event
  - ache_program_load
  - ache_program_run
  - ache_program_stop
  - ache_score_start
  - lovense_arm
  - lovense_disarm
  - lovense_function
  - lovense_pattern
  - lovense_preset
  - lovense_status
  - lovense_stop
  - lovense_toys
binaries:
  - ache
  - ache-gui
  - cargo
  - nix
paths_read:
  - $HOME/.GH/NTRanch/ache/mcp/target/debug/ache (machine: hatch or primo (mirror trees exist on both))
  - /opt/ache/bin/ache-gui (machine: primo)
  - /opt/ache/config/device-config/supplemental.json (machine: primo)
  - /opt/ache/specs/agent-card.json (machine: primo)
  - /opt/ache/specs/server.json (machine: primo)
paths_written:
  - /opt/ache/bin/ache (machine: primo)
processes_services:
  - none named in the bundle text
sibling_skills:
  - game-title-integrate-lovense-api (SK-0441)
external_services:
  - none named in the bundle text

provenance:
  generated_from: bundle text (text-extracted)
  sources: SKILL.md
  date: 2026-12-20
  verification: pending batch spot-verification

provisioning:
  generated: 2026-12-20, skill-flakes tranche, from this map's binaries field
  rows:
    - binary: ache
      provisioned_by: mcp-server
    - binary: ache-gui
      provisioned_by: mcp-server
    - binary: cargo
      provisioned_by: host
      note: estate Rust toolchain is rustup-managed (nightly default, Owner ruling 2026-12-08); a nixpkgs cargo would silently substitute a different toolchain
    - binary: nix
      provisioned_by: host
      note: the provisioning substrate itself; host-provided
