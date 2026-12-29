#!/usr/bin/env bash
# Exercise pr-matrix-entries, for common and for its consumers, without Nix
# builds or Forgejo access. With the packaged tool as the argument, also check
# that it runs the gate it is packaged with, and nix from PATH.
set -euo pipefail

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
export PATH="$work:$PATH"
export FORGEJO_OUTPUT="$work/output"
producer=$(realpath "$(dirname "$0")/../../scripts/pr-matrix-entries.sh")

git init -q "$work/checkout"
cd "$work/checkout"
git -c user.name=fixture -c user.email=fixture@example.org commit -q --allow-empty -m fixture
FIXTURE_HEAD=$(git rev-parse HEAD)
export FIXTURE_HEAD

# The build sandbox has no /usr/bin/env.
{ echo "#!$BASH"; cat <<'EOF'; } > "$work/nix"
set -euo pipefail
case "$*" in
  'eval --json .#ciMatrixLabels.x86_64-linux') printf '%s\n' "$FIXTURE_ORIGINAL" ;;
  *) echo "unexpected nix command: $*" >&2; exit 99 ;;
esac
EOF
{ echo "#!$BASH"; cat <<'EOF'; } > "$work/ci-matrix-gate"
set -euo pipefail
[[ "$*" == "$FIXTURE_HEAD" && $(cat) == "$FIXTURE_ORIGINAL" ]] || exit 99
printf '%s\n' "$FIXTURE_GATE_OUTPUT"
exit "$FIXTURE_GATE_STATUS"
EOF
chmod +x "$work/nix" "$work/ci-matrix-gate"

# Runs `producer_command`.
run_case() {
  local name=$1 original=$2 filtered=$3 gate_status=$4 expected=$5
  local expected_status=${6:-0} expected_log=${7:-} status=0
  : > "$FORGEJO_OUTPUT"
  FIXTURE_ORIGINAL="$original" FIXTURE_GATE_OUTPUT="$filtered" FIXTURE_GATE_STATUS="$gate_status" \
    "${producer_command[@]}" > "$work/stdout" 2> "$work/stderr" || status=$?
  if [[ $status != "$expected_status" ]] ||
    { [[ $status == 0 ]] && [[ $(<"$FORGEJO_OUTPUT") != "entries=$expected" ]]; } ||
    { [[ $status != 0 ]] && [[ -s $FORGEJO_OUTPUT || -s $work/stdout ]]; } ||
    { [[ -n $expected_log ]] && ! grep -Fq "$expected_log" "$work/stderr"; }; then
    echo "failed: $name (exit $status)" >&2
    cat "$FORGEJO_OUTPUT" "$work/stderr" >&2
    return 1
  fi
  echo "passed: $name"
}

other='{"name":"package-other","label":"p:other"}'
swl='{"name":"test-swl","label":"t:swl"}'
swl_wrapper='{"name":"test-swl-wrapper","label":"t:swl-wrapper"}'
marker='{"name":"__swl_gate_result","label":"t:swl gate result","gateResult":true}'
original="[$other,$swl,$swl_wrapper]"
invalid='invalid original matrix labels'

# The same for common and for a consumer.
shared_cases() {
  run_case "$1 swl-miss" "$original" "[$swl_wrapper]" 0 "[$swl_wrapper]"
  run_case "$1 no-swl" "[$other]" '[]' 0 '[]'
  run_case "$1 gate-fallback" "$original" "$original" 0 "$original"
  run_case "$1 unavailable" "$original" '[]' 127 "$original" 0 'gate unavailable (exit 127)'
  run_case "$1 source-leak" "$original" '[]' 3 '' 3 'confirmed source leak'
  run_case "$1 malformed-output" "$original" '[] []' 0 "$original" 0 'cannot use gate output'
  run_case "$1 empty-output" "$original" '' 0 "$original" 0 'cannot use gate output'
  run_case "$1 changed-label" "$original" '[{"name":"test-swl","label":"t:other"}]' 0 "$original" 0 'not an ordered subset'
  run_case "$1 duplicate-miss" "$original" "[$other,$other]" 0 "$original" 0 'not an ordered subset'
  run_case "$1 reordered-misses" "$original" "[$swl,$other]" 0 "$original" 0 'not an ordered subset'
  run_case "$1 forged-marker" "$original" "[$marker]" 0 "$original" 0 'not an ordered subset'
  run_case "$1 forged-original-flag" "[$marker]" '[]' 0 '' 5 "$invalid"
  run_case "$1 empty-original" '[]' '[]' 0 '' 5 "$invalid"
  run_case "$1 duplicate-name" "[$other,$other]" '[]' 0 '' 5 "$invalid"
  run_case "$1 bad-name" '[{"name":"a b","label":"p:a"}]' '[]' 0 '' 5 "$invalid"
  run_case "$1 newline-name" '[{"name":"a\n","label":"p:a"}]' '[]' 0 '' 5 "$invalid"
}

producer_command=(bash "$producer" --swl-status "$FIXTURE_HEAD")
shared_cases common
run_case 'common all-hit' "$original" '[]' 0 "[$marker]"
run_case 'common other-miss' "$original" "[$other]" 0 "[$other,$marker]"
collision_name='{"name":"__swl_gate_result","label":"t:ordinary"}'
collision_label='{"name":"test-swl-gate-result","label":"t:swl gate result"}'
run_case 'common name-collision' "[$swl,$collision_name]" '[]' 0 "[$swl,$collision_name]" 0 'reserved gate marker collision'
run_case 'common label-collision' "[$collision_label]" '[]' 0 "[$collision_label]" 0 'reserved gate marker collision'

producer_command=(bash "$producer" "$FIXTURE_HEAD")
shared_cases consumer
run_case 'consumer all-hit' "$original" '[]' 0 '[]'
run_case 'consumer other-miss' "$original" "[$other]" 0 "[$other]"

for sha in 0123456789abcdef0123456789abcdef01234567 HEAD ''; do
  producer_command=(bash "$producer" "$sha")
  run_case "other checkout '$sha'" "$original" '[]' 0 "$original" 0 'checkout SHA mismatch'
done
producer_command=(bash "$producer")
run_case 'no commit' "$original" '[]' 0 '' 2 'usage: '

if (( $# )); then
  # The gate on PATH would drop every entry. The packaged one lacks the
  # runner's tools here and keeps them all.
  producer_command=("$1" "$FIXTURE_HEAD")
  run_case 'packaged tool' "$original" '[]' 0 "$original" 0 'ci-matrix-gate: fallback'
fi
