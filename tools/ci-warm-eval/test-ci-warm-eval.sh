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
  rm -f "$LOG"
  set +e
  out=$(PATH="$stubs:$PATH" "$tool" "$@" 2>&1)
  status=$?
  set -e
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

STUB_OUTPUT='' STUB_STATUS=1 run
[[ $status == 1 ]] || fail "evaluation error: exit $status: $out"

STUB_VERSION='nix (Nix) 2.31.2' STUB_OUTPUT='{}' run
[[ $status == 1 && "$out" == *'expected Determinate Nix'* ]] || fail "stock client: exit $status: $out"
[[ ! -e "$LOG" ]] || fail "stock client was used"

rm "$stubs/determinate-nix"
STUB_OUTPUT='{}' run
[[ $status == 1 && "$out" == *'needs the runner-provided determinate-nix'* ]] ||
  fail "no client: exit $status: $out"

[[ -z "$(ls -A "$work/tmp")" ]] || fail "temporary directory left behind"
echo ok
