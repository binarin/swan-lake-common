#!/usr/bin/env bash
# test-ci-warm-eval CI_WARM_EVAL: runs ci-warm-eval against stub
# determinate-nix and ci-gcroot, which record how they were called.
set -euo pipefail

tool=$1
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
stubs=$work/stubs
mkdir -p "$stubs" "$work/tmp"
export TMPDIR=$work/tmp LOG=$work/log

stub() {
  { echo "#!$BASH"; cat; } >"$stubs/$1"
  chmod +x "$stubs/$1"
}

stub determinate-nix <<'EOF'
if [[ "$1" == --version ]]; then
  echo "${STUB_VERSION:-nix (Determinate Nix 3.25.0) 2.33.0}"
  exit 0
fi
echo "client $(basename "$0") NIX_REMOTE=$NIX_REMOTE $*" >>"$LOG"
printf '%s\n' "$STUB_OUTPUT"
if [[ -n "${STUB_ERROR:-}" ]]; then
  echo 'evaluating derivation...' >&2
  echo "$STUB_ERROR" >&2
fi
exit "${STUB_STATUS:-0}"
EOF
# ci-gcroot runs the nix on PATH: the alias of determinate-nix.
stub ci-gcroot <<'EOF'
echo "ci-gcroot $*" >>"$LOG"
[[ "$1 $2 $3 $4" == "nix --name warm-eval --" ]] || exit 99
shift 4
exec nix "$@"
EOF

fail() {
  echo "FAIL: $*" >&2
  [[ ! -e "$LOG" ]] || cat "$LOG" >&2
  exit 1
}

run() {
  rm -f "$LOG" "$work/summary"
  set +e
  out=$(PATH="$stubs:$PATH" FORGEJO_STEP_SUMMARY=$work/summary "$tool" "$@" 2>&1)
  status=$?
  set -e
}

summary() {
  [[ ! -e "$work/summary" ]] || cat "$work/summary"
}

STUB_OUTPUT='{}' run
[[ $status == 0 ]] || fail "no entries: exit $status: $out"
[[ "$out" == *'ci-warm-eval: no warm entries'* ]] || fail "no entries: $out"
grep -qx 'ci-gcroot nix --name warm-eval -- eval --option eval-cores 4 --no-write-lock-file --json .#ciMatrixWarm.x86_64-linux --apply builtins.mapAttrs (_: output: output.drvPath)' "$LOG" ||
  fail "ci-gcroot call"
grep -q '^client nix NIX_REMOTE=daemon eval ' "$LOG" || fail "client call"

STUB_OUTPUT='{"warm-common-next-a":"/nix/store/a.drv","warm-common-next-b":"/nix/store/b.drv"}' run ./flake aarch64-linux
[[ $status == 0 ]] || fail "entries: exit $status: $out"
[[ "$out" == *$'warm-common-next-a /nix/store/a.drv\nwarm-common-next-b /nix/store/b.drv'* ]] || fail "entries: $out"
grep -q ' ./flake#ciMatrixWarm.aarch64-linux ' "$LOG" || fail "flake and system arguments"

[[ ! -e "$work/summary" ]] || fail "entries: summary written: $(summary)"

# An evaluation error is reported, and the job succeeds.
error="error: The option \`services.new' does not exist."
STUB_OUTPUT='' STUB_STATUS=1 STUB_ERROR=$error run
[[ $status == 0 ]] || fail "evaluation error: exit $status: $out"
[[ "$out" == *"$error"* ]] || fail "evaluation error log: $out"
grep -q '^### Warm evaluation failed' "$work/summary" || fail "evaluation error summary: $(summary)"
grep -q '^This does not fail the merge request' "$work/summary" || fail "evaluation error summary: $(summary)"
grep -qxF "$error" "$work/summary" || fail "evaluation error summary: $(summary)"
! grep -q 'evaluating derivation' "$work/summary" || fail "evaluation error summary has progress: $(summary)"

# Without a summary file, the error is in the log only.
set +e
out=$(PATH="$stubs:$PATH" STUB_OUTPUT='' STUB_STATUS=1 STUB_ERROR=$error "$tool" 2>&1)
status=$?
set -e
[[ $status == 0 && "$out" == *"$error"* ]] || fail "no summary file: exit $status: $out"

# A failure without an evaluation error is the tool's, and fails.
STUB_OUTPUT='' STUB_STATUS=2 run
[[ $status == 2 ]] || fail "ci-gcroot failure: exit $status: $out"
[[ ! -e "$work/summary" ]] || fail "ci-gcroot failure: summary written: $(summary)"

STUB_VERSION='nix (Nix) 2.31.2' STUB_OUTPUT='{}' run
[[ $status == 1 && "$out" == *'expected Determinate Nix'* ]] || fail "stock client: exit $status: $out"
[[ ! -e "$LOG" ]] || fail "stock client was used"

mv "$stubs/ci-gcroot" "$work/ci-gcroot"
STUB_OUTPUT='{}' run
[[ $status == 1 && "$out" == *'needs the runner-provided ci-gcroot'* ]] ||
  fail "no ci-gcroot: exit $status: $out"
mv "$work/ci-gcroot" "$stubs/ci-gcroot"

rm "$stubs/determinate-nix"
STUB_OUTPUT='{}' run
[[ $status == 1 && "$out" == *'needs the runner-provided determinate-nix'* ]] ||
  fail "no client: exit $status: $out"

[[ -z "$(ls -A "$work/tmp")" ]] || fail "temporary directory left behind"
echo ok
