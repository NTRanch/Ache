# Game adapter profiles — the mirror, not the home

These five `[game]` fragments are the shipped examples of
ache's `ache.game/v1` adapter profiles. Since the
openble-ache alignment tranche G3 (2026-12-03), the
templates of record live in **boudoir** (NTRanch/boudoir),
enrolled as `game-profile` instances of the
`haptic-template/1` family. This directory is their
mirror, kept so a reader of this repo — and the config
test named below — can see the profiles without the
catalogue.

| file | enrolled id | freeze sha256 |
| --- | --- | --- |
| assigned-binding.toml | assigned-binding-game-profile | `bdcaa168ac444a225b5d173ea576b09d74717cf874622c672a3857c65e4af4bf` |
| damage-pulse.toml | damage-pulse-game-profile | `4a9f6c65ec39dae49e7fb92ffdd1268bafe15edc600cd101e8ecb986169f5154` |
| position-sync.toml | position-sync-game-profile | `9e633af89abbb87e10858915bde7d29dac3dc1c8052584baba0cf1b606375db8` |
| rhythm.toml | rhythm-game-profile | `5bdc0835bcad3b170a62cfd617ede0d2ba6eec2ac405a0c10e3ef12ca72f1576` |
| scene-sync.toml | scene-sync-game-profile | `aeef88f3bef3a04736821b15df562eb9d107aa9e76b126daca1bcdc0ebaacec1` |

In the enrolled form, the per-title values — socket
path, source id, device ids, gains — are declared
parameters, and the profile body carries `$param.` slots
in their positions: the enrolled document is the profile
with parameter slots, never an operator's live config.
The concrete values in these TOML files are the shipped
example's values (the enrolled parameters' descriptions
state them). A change to a profile here is not a change
to the template of record until it is re-enrolled in
boudoir under the family's law; the enrolment record is
`~/workspace/openble-ache-study-20261203/G3-RECORD.md`.

The config test `shipped_game_profiles_all_parse_and_enable`
(`mcp/src/config.rs`) requires every TOML in this
directory to parse and enable — that gate guards this
mirror, not the enrolment.

## Game declarations (G4)

The game's half of the declaration split lives in
boudoir as the haptics family's second format,
`ache-game-declaration/1`. A declaration is the
document a game ships: its `ache.game/v1` surface as
one frozen, provenance-carrying artefact — the bound
game profile cited by freeze hash, the concrete
source registration filling the profile's source
position, the game's event vocabulary with value
semantics (a `threshold_stop` event is a threshold
channel), and the gate functions its events require.
Boudoir checks the binding against the profile's own
mappings at enrolment and at every census; the
declaration is config-time data — operators review it
and write their server config from it, and
`ache_program_load` never sees it (the G5 bridge
refuses declarations by name with the other
non-pattern kinds).

| declaration | game | bound profile | freeze sha256 |
| --- | --- | --- | --- |
| `strobe-game-declaration` | Strobe | `scene-sync-game-profile` | `0f1982506f257e5573e4ab540d208a5177335b382a65efbdcfefb2ff1f1a95d7` |

Strobe's declaration was generated from the title's
operator config of record (Strobe repo,
`crates/strobe-ache/strobe-operator.toml`, landed by
G1) and checked against its real event stream: all
256 events of the G1 fixtures
(`mcp/tests/fixtures/strobe-chart-tier{1,4}.jsonl`)
carry the declared `(strobe, set, scene.intensity)`
triple. The format's structure document is
`game-declaration-structure` (freeze
`53b465973354c57db79fd339e03f03f96162c06e52516e63e77b53895ac9dca9`);
the enrolment record is
`~/workspace/openble-ache-study-20261203/G4-RECORD.md`.
