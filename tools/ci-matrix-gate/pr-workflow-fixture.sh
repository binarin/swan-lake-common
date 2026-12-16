#!/usr/bin/env bash
# Exercise the common PR producer without Nix builds or Forgejo access.
set -euo pipefail

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
export PATH="$work:$PATH"
export FORGEJO_OUTPUT="$work/output"
export FIXTURE_HEAD=0123456789abcdef0123456789abcdef01234567
producer="$(dirname "$0")/../../scripts/pr-matrix-entries.sh"

cat > "$work/nix" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
case "$*" in
  'eval --json .#ciMatrixLabels.x86_64-linux') printf '%s\n' "$FIXTURE_ORIGINAL" ;;
  "run --no-write-lock-file .#ci-matrix-gate -- $FIXTURE_HEAD")
    [[ $(cat) == "$FIXTURE_ORIGINAL" ]]
    printf '%s\n' "$FIXTURE_GATE_OUTPUT"
    exit "$FIXTURE_GATE_STATUS"
    ;;
  *) echo "unexpected nix command: $*" >&2; exit 99 ;;
esac
EOF
chmod +x "$work/nix"

run_case() {
  local name=$1 original=$2 filtered=$3 gate_status=$4 expected=$5
  local expected_status=${6:-0} expected_log=${7:-} status=0
  : > "$FORGEJO_OUTPUT"
  FIXTURE_ORIGINAL="$original" FIXTURE_GATE_OUTPUT="$filtered" FIXTURE_GATE_STATUS="$gate_status" \
    bash "$producer" "$FIXTURE_HEAD" > "$work/stdout" 2> "$work/stderr" || status=$?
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

run_case all-hit "$original" '[]' 0 "[$marker]"
run_case swl-miss "$original" "[$swl_wrapper]" 0 "[$swl_wrapper]"
run_case other-miss "$original" "[$other]" 0 "[$other,$marker]"
run_case no-swl "[$other]" '[]' 0 '[]'
run_case gate-fallback "$original" "$original" 0 "$original"
run_case unavailable "$original" '[]' 127 "$original" 0 'gate unavailable (exit 127)'
run_case source-leak "$original" '[]' 3 '' 3 'confirmed source leak'
run_case malformed-output "$original" '[] []' 0 "$original" 0 'cannot use gate output'
run_case changed-label "$original" '[{"name":"test-swl","label":"t:other"}]' 0 "$original" 0 'not an ordered subset'
run_case duplicate-miss "$original" "[$other,$other]" 0 "$original" 0 'not an ordered subset'
run_case reordered-misses "$original" "[$swl,$other]" 0 "$original" 0 'not an ordered subset'
run_case forged-marker "$original" "[$marker]" 0 "$original" 0 'not an ordered subset'
run_case forged-original-flag "[$marker]" '[]' 0 '' 5 'invalid original matrix labels'
collision_name='{"name":"__swl_gate_result","label":"t:ordinary"}'
collision_label='{"name":"test-swl-gate-result","label":"t:swl gate result"}'
run_case name-collision "[$swl,$collision_name]" '[]' 0 "[$swl,$collision_name]" 0 'reserved gate marker collision'
run_case label-collision "[$collision_label]" '[]' 0 "[$collision_label]" 0 'reserved gate marker collision'
