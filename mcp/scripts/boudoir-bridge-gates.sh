#!/usr/bin/env bash
# boudoir-bridge-gates.sh — the gate battery for ache-boudoir-load
# (openble-ache alignment tranche G5): the boudoir → ache loader
# bridge, exercised end to end against a real enrolled catalogue.
#
# Usage:
#   scripts/boudoir-bridge-gates.sh <boudoir-bin> <catalogue-dir> \
#       <ache-bin> <bridge-bin> <examples-dir> [workdir]
#
# Gates:
#   round-trip-identity   every pattern of every enrolled
#                         character-profile loads through the bridge
#                         with the same ache content hash the control
#                         arm computes loading ache's own examples
#                         directly — enrol → load is byte-identical
#                         at ache's own hash.
#   twin-run-determinism  the whole bridge battery run twice prints
#                         byte-identical reports.
#   tamper-refused        a catalogue whose stored document bytes
#                         were altered after enrolment refuses
#                         BDR-FREEZE (boudoir's own check, surfaced
#                         by the bridge); nothing loads.
#   pin-drift-refused     a caller pinning a freeze that is not the
#                         served one refuses BRIDGE-FREEZE.
#   unprovenanced-refused a profile document with its provenance
#                         stripped (freeze re-recorded, so boudoir
#                         serves it) refuses BRIDGE-PROVENANCE.
#   canon-source-refused  the same plant for `canon_source`
#                         (canon-or-nothing at the bridge).
#   unknown-id-refused    an unenrolled id refuses BDR-NOTFOUND.
#   structure-kind-refused the haptics structure itself refuses
#                         BRIDGE-KIND (it is not a character-profile).
#
# Every gate prints one `GATE <name>: PASS|FAIL` line; the script
# exits non-zero if any gate fails. Scratch catalogues live in the
# workdir; the real catalogue is only ever read.
set -uo pipefail

boudoir_bin="${1:?usage: boudoir-bridge-gates.sh <boudoir-bin> <catalogue-dir> <ache-bin> <bridge-bin> <examples-dir> [workdir]}"
catalogue="${2:?catalogue dir required}"
ache_bin="${3:?ache bin required}"
bridge_bin="${4:?bridge bin required}"
examples_dir="${5:?examples dir required}"
workdir="${6:-$(mktemp -d /tmp/boudoir-bridge-gates.XXXXXX)}"
mkdir -p "$workdir/reports1" "$workdir/reports2" "$workdir/control"

failures=0
gate() {
    if [ "$2" -eq 0 ]; then
        echo "GATE $1: PASS"
    else
        echo "GATE $1: FAIL"
        failures=$((failures + 1))
    fi
}

# The enrolled character-profiles: id <TAB> freeze, from the
# catalogue manifest (the haptics family's character-profiles are
# the entries whose id ends in -haptic-profile).
profiles="$workdir/profiles.tsv"
python3 - "$catalogue/catalogue.json" > "$profiles" <<'EOF'
import json, sys
manifest = json.load(open(sys.argv[1]))
for entry in manifest["entries"]:
    if entry["family"] == "haptics" and entry["id"].endswith("-haptic-profile"):
        print(f'{entry["id"]}\t{entry["sha256"]}')
EOF
profile_count="$(wc -l < "$profiles")"
echo "== $profile_count enrolled character-profiles in $catalogue"

run_bridge() {
    # run_bridge <catalogue> <id> <freeze> <stdout-file> <stderr-file>
    "$bridge_bin" --id "$3" --freeze "$4" --catalogue "$2" \
        --boudoir-bin "$boudoir_bin" --ache-bin "$ache_bin" \
        > "$5" 2> "$6"
}

# ---- Arm A: the bridge, twice (twin runs) --------------------
arm_ok=0
while IFS=$'\t' read -r id freeze; do
    run_bridge x "$catalogue" "$id" "$freeze" \
        "$workdir/reports1/$id.json" "$workdir/reports1/$id.err" || arm_ok=1
    run_bridge x "$catalogue" "$id" "$freeze" \
        "$workdir/reports2/$id.json" "$workdir/reports2/$id.err" || arm_ok=1
done < "$profiles"

diff -r "$workdir/reports1" "$workdir/reports2" > /dev/null 2>&1
gate twin-run-determinism $?

# ---- Arm B: the control — examples loaded directly -----------
control_driver="$workdir/control_load.py"
cat > "$control_driver" <<'EOF'
import json, os, subprocess, sys

META = {"io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientInfo": {"name": "g5-control", "version": "1.0.0"},
        "io.modelcontextprotocol/clientCapabilities": {}}

def main():
    ache_bin, examples_file = sys.argv[1], sys.argv[2]
    patterns = json.load(open(examples_file))["patterns"]
    env = {k: v for k, v in os.environ.items() if k != "ACHE_MCP_CONFIG"}
    proc = subprocess.Popen([ache_bin], stdin=subprocess.PIPE,
                            stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, env=env)
    def request(idx, method, params):
        frame = {"jsonrpc": "2.0", "id": idx, "method": method, "params": params}
        proc.stdin.write((json.dumps(frame) + "\n").encode())
        proc.stdin.flush()
        while True:
            line = proc.stdout.readline()
            if not line:
                raise SystemExit("ache closed the session")
            msg = json.loads(line)
            if msg.get("id") == idx:
                return msg
    request(1, "server/discover", {"_meta": META})
    hashes = {}
    for i, pattern in enumerate(patterns):
        resp = request(10 + i, "tools/call",
                       {"name": "ache_program_load",
                        "arguments": {"kind": "pattern", "spec": pattern},
                        "_meta": META})
        result = resp["result"]
        assert not result.get("isError"), result
        payload = json.loads(result["content"][0]["text"])
        hashes[payload["id"]] = payload["hash"]
    proc.stdin.close()
    proc.wait()
    print(json.dumps(hashes, sort_keys=True))

main()
EOF

control_ok=0
while IFS=$'\t' read -r id freeze; do
    character="${id%-haptic-profile}"
    python3 "$control_driver" "$ache_bin" "$examples_dir/$character.json" \
        > "$workdir/control/$character.json" 2> "$workdir/control/$character.err" \
        || control_ok=1
done < "$profiles"

# ---- Compare: bridge receipts vs control hashes --------------
compare="$workdir/compare.py"
cat > "$compare" <<'EOF'
import json, sys
profiles_path, reports_dir, control_dir = sys.argv[1], sys.argv[2], sys.argv[3]
problems = []
total = 0
for line in open(profiles_path):
    entry_id, _freeze = line.rstrip("\n").split("\t")
    character = entry_id.removesuffix("-haptic-profile")
    report = json.load(open(f"{reports_dir}/{entry_id}.json"))
    control = json.load(open(f"{control_dir}/{character}.json"))
    receipts = {p["id"]: p["hash"] for p in report["patterns"]}
    total += len(receipts)
    if receipts != control:
        problems.append(f"{entry_id}: bridge {receipts} != control {control}")
    if report["freeze"] != _freeze or report["loaded"] != len(control):
        problems.append(f"{entry_id}: report head mismatch")
print(f"compared {total} patterns across {len(open(profiles_path).readlines())} profiles")
for problem in problems:
    print("MISMATCH:", problem)
sys.exit(1 if problems or total == 0 else 0)
EOF
if [ "$arm_ok" -eq 0 ] && [ "$control_ok" -eq 0 ]; then
    python3 "$compare" "$profiles" "$workdir/reports1" "$workdir/control"
    gate round-trip-identity $?
else
    echo "bridge arm_ok=$arm_ok control_ok=$control_ok; reports in $workdir"
    gate round-trip-identity 1
fi

# ---- Planted controls -----------------------------------------
scratch="$workdir/scratch"
plant_py="$workdir/plant.py"
cat > "$plant_py" <<'EOF'
import hashlib, json, sys

def canon(v):
    if v is None: return "null"
    if v is True: return "true"
    if v is False: return "false"
    if isinstance(v, str): return json.dumps(v, ensure_ascii=False)
    if isinstance(v, int): return str(v)
    if isinstance(v, float):
        if v == int(v) and abs(v) < 1e16: return f"{int(v)}.0"
        return repr(v)
    if isinstance(v, list): return "[" + ",".join(canon(x) for x in v) + "]"
    if isinstance(v, dict):
        return "{" + ",".join(json.dumps(k, ensure_ascii=False) + ":" + canon(v[k])
                              for k in sorted(v.keys())) + "}"
    raise TypeError(type(v))

def freeze_of(doc):
    return hashlib.sha256(canon(doc).encode("utf-8")).hexdigest()

mode, catalogue = sys.argv[1], sys.argv[2]
manifest_path = f"{catalogue}/catalogue.json"
manifest = json.load(open(manifest_path))
entry = next(e for e in manifest["entries"] if e["id"] == "prima-haptic-profile")
doc_path = f"{catalogue}/{entry['path']}"
doc = json.load(open(doc_path))
if mode == "control":
    # Positive control: the replication must reproduce the
    # enrolled freeze of the undoctored document exactly.
    actual = freeze_of(doc)
    print(f"replicated {actual} vs manifest {entry['sha256']}")
    sys.exit(0 if actual == entry["sha256"] else 1)
if mode == "tamper":
    doc["character"] = "PrimX"
elif mode == "strip-provenance":
    del doc["provenance"]
    entry["sha256"] = freeze_of(doc)
elif mode == "strip-canon":
    del doc["canon_source"]
    entry["sha256"] = freeze_of(doc)
else:
    raise SystemExit(f"unknown mode {mode}")
json.dump(doc, open(doc_path, "w"))
json.dump(manifest, open(manifest_path, "w"))
EOF

prima_freeze="$(grep '^prima-haptic-profile' "$profiles" | cut -f2)"
lana_freeze="$(grep '^lana-haptic-profile' "$profiles" | cut -f2)"
structure_freeze="$(python3 -c "
import json
m = json.load(open('$catalogue/catalogue.json'))
print(next(e['sha256'] for e in m['entries'] if e['id'] == 'haptic-structure'))")"

expect_refusal() {
    # expect_refusal <gate> <code> <catalogue> <id> <freeze>
    local name="$1" code="$2" cat_dir="$3" entry_id="$4" pin="$5"
    local out="$workdir/$name.out" err="$workdir/$name.err"
    if run_bridge x "$cat_dir" "$entry_id" "$pin" "$out" "$err"; then
        echo "$name: bridge LOADED, expected refusal $code"
        gate "$name" 1
    elif grep -q "\"$code\"" "$err"; then
        gate "$name" 0
    else
        echo "$name: refusal did not name $code; stderr was:"
        cat "$err"
        gate "$name" 1
    fi
}

rm -rf "$scratch-tamper"; cp -r "$catalogue" "$scratch-tamper"
python3 "$plant_py" tamper "$scratch-tamper"
expect_refusal tamper-refused BDR-FREEZE "$scratch-tamper" prima-haptic-profile "$prima_freeze"

expect_refusal pin-drift-refused BRIDGE-FREEZE "$catalogue" prima-haptic-profile "$lana_freeze"

python3 "$plant_py" control "$catalogue"
replication_ok=$?
if [ "$replication_ok" -ne 0 ]; then
    echo "freeze replication positive control FAILED; provenance plants are invalid"
    gate unprovenanced-refused 1
    gate canon-source-refused 1
else
    rm -rf "$scratch-prov"; cp -r "$catalogue" "$scratch-prov"
    python3 "$plant_py" strip-provenance "$scratch-prov"
    prov_freeze="$(python3 -c "
import json
m = json.load(open('$scratch-prov/catalogue.json'))
print(next(e['sha256'] for e in m['entries'] if e['id'] == 'prima-haptic-profile'))")"
    expect_refusal unprovenanced-refused BRIDGE-PROVENANCE "$scratch-prov" prima-haptic-profile "$prov_freeze"

    rm -rf "$scratch-canon"; cp -r "$catalogue" "$scratch-canon"
    python3 "$plant_py" strip-canon "$scratch-canon"
    canon_freeze="$(python3 -c "
import json
m = json.load(open('$scratch-canon/catalogue.json'))
print(next(e['sha256'] for e in m['entries'] if e['id'] == 'prima-haptic-profile'))")"
    expect_refusal canon-source-refused BRIDGE-PROVENANCE "$scratch-canon" prima-haptic-profile "$canon_freeze"
fi

expect_refusal unknown-id-refused BDR-NOTFOUND "$catalogue" no-such-profile \
    "0000000000000000000000000000000000000000000000000000000000000000"
expect_refusal structure-kind-refused BRIDGE-KIND "$catalogue" haptic-structure "$structure_freeze"

echo "== gate battery done: $failures failure(s); workdir $workdir"
[ "$failures" -eq 0 ]
