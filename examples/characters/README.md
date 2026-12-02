# Character haptic profiles

One haptic profile per character, as data: `ache.pattern/v1` specs in
the seed-library shape (a `patterns` array per file), authored from
each character's canon kink profile. A profile is her stage arc —
composed → warming → aroused → peak → afterglow — translated into
intensity curves, rhythms, and build/release structure on the device
classes her canon names.

| File | Character | Canon source | Lanes |
|---|---|---|---|
| `vivienne.json` | Vivienne (Strobe) | Kama PROFILES §1 | Vibrate |
| `kaisa.json` | Kaisa (Strobe) | Kama PROFILES §2 | Vibrate |
| `valentina.json` | Valentina (Strobe) | Kama PROFILES §3 | Suction, Vibrate |
| `maren.json` | Maren (Strobe + Torogao) | Kama PROFILES §4 | Vibrate |
| `yuna.json` | Yuna (Strobe) | Kama PROFILES §5 | Vibrate |
| `katya.json` | Katya (Strobe) | Kama PROFILES §6 | Vibrate |
| `manon.json` | Manon (Strobe) | Kama PROFILES §7 | Vibrate |
| `zuzana.json` | Zuzana (Strobe) | Kama PROFILES §8 | Vibrate |
| `cordelia.json` | Cordelia (Strobe) | Kama PROFILES §9 | Vibrate |
| `sadie.json` | Sadie (Strobe) | Kama PROFILES §10 | Vibrate |
| `prima.json` | Prima (Torogao) | Kama PROFILES §11 | Vibrate |
| `sloane.json` | Sloane (Torogao) | Kama PROFILES §12 | Vibrate, StrokeSpeed |
| `lana.json` | Lana (Torogao) | Kama PROFILES §13 + LANA-TOYS.md | Vibrate ×2 (Domi 2, Lush 3), Generic (Osci 2) |
| `alma.json` | Alma (Torogao) | Kama PROFILES §14 | Suction, Vibrate |
| `lux.json` | Lux (Torogao) | Kama PROFILES §15 | Vibrate |
| `piper.json` | Piper (Torogao) | Kama PROFILES §16 | Vibrate |
| `umbra.json` | Umbra (MoonDeep) | Kama PROFILES §18 | Vibrate |
| `solenne.json` | Solenne (MoonDeep) | MoonDeep design contracts §17.8/§17.10 | Vibrate |

Characters with no canon kink profile ship no file — the census and
its reasons are in the lane record
(`ache-character-scripts-20261201/RECORD.md` in the estate
workspace). Nothing here invents a kink: canon or nothing.

## Use

Load any pattern with `ache_program_load` (`kind: "pattern"`, the
spec object from the file's `patterns` array), then run it with
`ache_program_run` on a device of the lane's class, or bind a
character's lanes together in an operator-authored `ache.session/v1`
session against your own devices. Each file's `_note` names her
devices and any expressiveness loss.

## Safety

These files are data under the gate, like every pattern: loading
never executes, every emitted value passes `decide()` at run time,
master-off by default and the configured ceiling apply unchanged —
a value that would scale over the ceiling is refused by the
existing invariant, never clamped into compliance.
