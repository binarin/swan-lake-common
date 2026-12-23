#!/usr/bin/env bash
# test-ci-warm-eval CI_WARM_EVAL: runs ci-warm-eval against stub
# determinate-nix and ci-gcroot, which record how they were called, in a
# fixture repository whose commits change or keep the experiment.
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
if [[ -n "${STUB_STATUS:-}" ]]; then
  echo 'evaluating derivation...' >&2
  echo "error: The option \`services.new' does not exist." >&2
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
  out=$(cd "$work/repo" && PATH="$stubs:$PATH" FORGEJO_STEP_SUMMARY=$work/summary "$tool" "$@" 2>&1)
  status=$?
  set -e
}

summary() {
  [[ ! -e "$work/summary" ]] || cat "$work/summary"
}

# A repository whose flake.lock locks common and common-next, each with a
# nixpkgs input, and commits that change it: rev sets the given input's rev,
# and a relock may rename common-next's nixpkgs node, which is no change.
lock() {
  jq -n --arg common "$1" --arg next "$2" --arg nixpkgs "${3:-nixpkgs_2}" '{
    nodes: {
      root: {inputs: {common: "common", "common-next": "common-next"}},
      common: {inputs: {nixpkgs: "nixpkgs"}, locked: {rev: $common}},
      "common-next": {inputs: {nixpkgs: $nixpkgs}, locked: {rev: $next}},
      nixpkgs: {locked: {rev: "n1"}},
      ($nixpkgs): {locked: {rev: "n2"}}
    },
    root: "root", version: 7
  }' >"$work/repo/flake.lock"
}
git() { command git -C "$work/repo" -c user.name=t -c user.email=t@t "$@"; }
commit() {
  git add -A
  git commit -qm "$1"
  git rev-parse HEAD
}
mkdir "$work/repo"
git init -q
lock c1 x1
echo 'm = "common"' >"$work/repo/common-sets.toml"
base=$(commit base)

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
[[ $status == 1 ]] || fail "no base: exit $status: $out"
grep -q '^It fails the merge request: no merge request base was given' "$work/summary" ||
  fail "no base summary: $(summary)"

# A change to common alone: the error is reported, and the job succeeds.
git checkout -q -b change "$base"
lock c2 x1 nixpkgs_3
commit common >/dev/null
STUB_OUTPUT='' STUB_STATUS=1 run --base "$base"
[[ $status == 0 ]] || fail "advisory: exit $status: $out"
[[ "$out" == *"error: The option \`services.new' does not exist."* ]] || fail "advisory log: $out"
grep -q '^It does not fail the merge request: this change does not move an experiment' "$work/summary" ||
  fail "advisory summary: $(summary)"
grep -qx "error: The option \`services.new' does not exist." "$work/summary" || fail "advisory error: $(summary)"
! grep -q 'evaluating derivation' "$work/summary" || fail "advisory progress: $(summary)"

# Without an error, nothing goes to the summary; the base may have moved on
# with an experiment of its own, which this change does not move.
git checkout -q -b master-later "$base"
lock c1 x9
moved=$(commit bump)
git checkout -q change
STUB_OUTPUT='{"warm-common-next-a":"/nix/store/a.drv"}' run --base "$moved"
[[ $status == 0 ]] || fail "advisory, clean: exit $status: $out"
[[ ! -e "$work/summary" ]] || fail "advisory, clean summary: $(summary)"
STUB_OUTPUT='' STUB_STATUS=1 run --base "$moved"
[[ $status == 0 ]] || fail "advisory against a moved base: exit $status: $out"

# A relock of common-next moves the experiment.
git checkout -q -b relock "$base"
lock c1 x2
commit relock >/dev/null
STUB_OUTPUT='' STUB_STATUS=1 run --base "$base"
[[ $status == 1 ]] || fail "common-next moved: exit $status: $out"
grep -q '^It fails the merge request: this change moves a common-next\* input of flake.lock' "$work/summary" ||
  fail "common-next moved summary: $(summary)"
STUB_OUTPUT='{}' run --base "$base"
[[ $status == 0 ]] || fail "common-next moved, clean: exit $status: $out"

# So does an opt-in.
git checkout -q -b opt-in "$base"
echo 'm = "common-next"' >"$work/repo/common-sets.toml"
commit opt-in >/dev/null
STUB_OUTPUT='' STUB_STATUS=1 run --base "$base"
[[ $status == 1 ]] || fail "common-sets changed: exit $status: $out"
grep -q '^It fails the merge request: this change edits common-sets.toml' "$work/summary" ||
  fail "common-sets changed summary: $(summary)"

# And the start of a new experiment.
git checkout -q -b start "$base"
jq '.nodes.root.inputs["common-next-b"] = "common-next"' "$work/repo/flake.lock" >"$work/lock"
mv "$work/lock" "$work/repo/flake.lock"
commit start >/dev/null
STUB_OUTPUT='' STUB_STATUS=1 run --base "$base"
[[ $status == 1 ]] || fail "experiment started: exit $status: $out"

# A base that the checkout does not have.
git checkout -q change
STUB_OUTPUT='' STUB_STATUS=1 run --base 0123456789abcdef0123456789abcdef01234567
[[ $status == 1 ]] || fail "missing base: exit $status: $out"
grep -q 'history to the merge request base .* is missing' "$work/summary" || fail "missing base summary: $(summary)"

STUB_VERSION='nix (Nix) 2.31.2' STUB_OUTPUT='{}' run
[[ $status == 1 && "$out" == *'expected Determinate Nix'* ]] || fail "stock client: exit $status: $out"
[[ ! -e "$LOG" ]] || fail "stock client was used"

rm "$stubs/determinate-nix"
STUB_OUTPUT='{}' run
[[ $status == 1 && "$out" == *'needs the runner-provided determinate-nix'* ]] ||
  fail "no client: exit $status: $out"

[[ -z "$(ls -A "$work/tmp")" ]] || fail "temporary directory left behind"
echo ok
