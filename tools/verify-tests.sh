#!/usr/bin/env bash
# verify-tests.sh <filter> — roadmap verify gate (.ai/roadmap.md).
#
# Runs ache's tests whose path contains <filter> and passes only if
# at least one test ran and none failed. A bare `cargo test <filter>`
# exits 0 when the filter matches nothing, which would make a gate
# hollow; this refuses that case by name.
set -u
[ $# -eq 1 ] || { echo "usage: verify-tests.sh <filter>" >&2; exit 2; }
cd "$(dirname "$0")/../mcp" || exit 2
out=$(cargo test -q --no-fail-fast -- "$1" 2>&1)
rc=$?
printf '%s\n' "$out" | grep -E 'test result:|FAILED|panicked' | tail -20
[ "$rc" -eq 0 ] || { echo "gate failed: cargo test exit $rc" >&2; exit 1; }
ran=$(printf '%s\n' "$out" | grep -oE 'test result: ok\. [0-9]+ passed' | awk '{s+=$4} END {print s+0}')
[ "$ran" -ge 1 ] || { echo "gate hollow: filter '$1' matched no tests" >&2; exit 1; }
echo "verify-tests: '$1' ran $ran tests, 0 failed"
