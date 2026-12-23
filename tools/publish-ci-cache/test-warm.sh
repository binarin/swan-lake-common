#!/usr/bin/env bash
# test-warm PUBLISH LOCKED_TREE: runs publish-ci-cache's warm-inputs and
# warm-build against stub nix, nix-store, ci-gcroot and niks3, which answer
# from a fixture store and record how they were called. LOCKED_TREE is a
# repository tree with one git-crypt file, in ciphertext.
#
# The fixture's entry warm-common-next-m builds top.drv, which needs app.drv
# and broken.drv, both built with lib.drv, and sub.drv, whose output is
# substituted. app.drv also builds with tool.drv, whose output is fetched.
# Neither lib-out nor tool-out is in a runtime closure.
set -euo pipefail

tool=$1
locked=$2
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
stubs=$work/stubs
store=$work/store
mkdir -p "$stubs" "$store"/{requisites,outputs,references} "$work/tmp"
export TMPDIR=$work/tmp LOG=$work/log STORE=$store

s=/nix/store
for name in top app lib broken sub tool; do
  echo "$s/$name-out" >"$store/outputs/$name.drv"
  echo "$s/$name-out" >"$store/requisites/$name-out"
done
printf '%s\n' "$s/app.drv" "$s/broken.drv" "$s/sub.drv" "$s/patch" >"$store/references/top.drv"
printf '%s\n' "$s/lib.drv" "$s/tool.drv" >"$store/references/app.drv"
echo "$s/lib.drv" >"$store/references/broken.drv"
: >"$store/references/lib.drv"
: >"$store/references/sub.drv"
: >"$store/references/tool.drv"
echo "$locked" >"$store/requisites/$(basename "$locked")"
echo "$s/top.drv" >"$store/drv"

stub() {
  { echo "#!$BASH"; cat; } >"$stubs/$1"
  chmod +x "$stubs/$1"
}

stub ci-gcroot <<'EOF'
echo "ci-gcroot $*" >>"$LOG"
echo 'ci-gcroot: eval cache off for this call' >&2
command=$1
shift
case "$command" in
  build)
    installable=$1
    [[ "$2" == --name ]] || exit 99
    slot=$CI_GCROOT_DIR/master/repo/$3/run-1
    shift 3
    mkdir -p "$slot"
    exec nix build "$installable" --out-link "$slot/result" "$@"
    ;;
  nix)
    [[ "$1 $3" == "--name --" ]] || exit 99
    shift 3
    exec nix "$@"
    ;;
esac
exit 99
EOF

stub nix <<'EOF'
echo "nix $*" >>"$LOG"
case "$*" in
  'eval --no-write-lock-file --raw .#ciMatrixWarm.x86_64-linux.warm-common-next-m.drvPath')
    [[ "${STUB_EVAL_FAIL:-}" != silent ]] || exit 1
    [[ -z "${STUB_EVAL_FAIL:-}" ]] || { printf '%s\n' 'evaluating...' 'error: evaluation failed' >&2; exit 1; }
    cat "$STORE/drv"
    ;;
  'eval --no-write-lock-file --json .#ciMatrixWarmLabels.x86_64-linux')
    printf '%s\n' "$STUB_WARM_LABELS"
    ;;
  'build --dry-run /nix/store/top.drv^*')
    if [[ -e "$STORE/built" ]]; then cat "$STORE/dry-run" >&2; else cat "$STORE/dry-run-before" >&2; fi
    ;;
  'build /nix/store/top.drv^* --out-link '*' --keep-going -L')
    touch "$STORE/built"
    if [[ "$(<"$STORE/build-status")" == 0 ]]; then
      ln -s /nix/store/top-out "$4"
    else
      echo "error: Cannot build '/nix/store/broken.drv'." >&2
    fi
    exit "$(<"$STORE/build-status")"
    ;;
  'run --no-write-lock-file .#check-no-flake-source-leak -- '*)
    exit "${STUB_LEAK_STATUS:-0}"
    ;;
  'flake archive --no-write-lock-file --json')
    printf '{"path":"%s"}\n' "$STUB_SOURCE"
    ;;
  *) exit 99 ;;
esac
EOF

stub nix-store <<'EOF'
echo "nix-store $*" >>"$LOG"
case "$1 $2" in
  '--query --requisites')
    shift 2
    [[ "$1" != -- ]] || shift
    for path in "$@"; do cat "$STORE/requisites/$(basename "$path")"; done
    ;;
  '--query --outputs')
    shift 2
    for path in "$@"; do cat "$STORE/outputs/$(basename "$path")"; done
    ;;
  '--query --references')
    cat "$STORE/references/$(basename "$3")"
    ;;
  '--query --graph')
    echo 'digraph G {'
    cat "$STORE/edges"
    echo '}'
    ;;
  '--check-validity --print-invalid')
    shift 2
    for path in "$@"; do grep -qxF "$path" "$STORE/valid" || echo "$path"; done
    ;;
  '--add-root '*)
    link=$2
    [[ "$3" == --realise ]] || exit 99
    shift 3
    n=1
    for path in "$@"; do
      grep -qxF "$path" "$STORE/valid" || exit 98
      if (( n == 1 )); then ln -s "$path" "$link"; else ln -s "$path" "$link-$n"; fi
      n=$((n + 1))
    done
    ;;
  *) exit 99 ;;
esac
EOF

stub niks3 <<'EOF'
echo "niks3 $*" >>"$LOG"
EOF

fail() {
  echo "FAIL: $*" >&2
  [[ ! -e "$LOG" ]] || cat "$LOG" >&2
  exit 1
}

# Sets which outputs are valid, the edges between them, and what is left to
# build, as the store holds them after a build that exited with $1. Before
# the build, sub-out and tool-out are to be fetched and the rest built.
scenario() {
  echo "$1" >"$store/build-status"
  printf '%s\n' "${@:2}" | sed "s#^#$s/#" >"$store/valid"
  printf '%s\n' 'these 4 derivations will be built:' "  $s/top.drv" "  $s/app.drv" "  $s/broken.drv" \
    "  $s/lib.drv" 'these 2 paths will be fetched (1.00 MiB download, 4.00 MiB unpacked):' \
    "  $s/sub-out" "  $s/tool-out" >"$store/dry-run-before"
  : >"$store/edges"
  : >"$store/dry-run"
  case "$1" in
    0)
      printf '"%s" -> "%s" [color = "black"];\n' app-out top-out broken-out top-out sub-out top-out \
        >"$store/edges"
      ;;
    *)
      printf 'these 2 derivations will be built:\n  %s\n  %s\n' "$s/top.drv" "$s/broken.drv" >"$store/dry-run"
      ;;
  esac
}

repo() {
  rm -rf "$work/repo"
  if [[ "${1:-}" == locked ]]; then
    cp -r "$locked" "$work/repo"
    chmod -R u+w "$work/repo"
  else
    mkdir "$work/repo"
    printf '{ outputs = _: { }; }\n' >"$work/repo/flake.nix"
  fi
  git -C "$work/repo" init -q
  git -C "$work/repo" add -A
  git -C "$work/repo" -c user.name=t -c user.email=t@t commit -qm fixture
}

echo '{"value":"token"}' >"$work/token.json"
run() {
  rm -f "$LOG" "$work/output" "$work/summary" "$store/built"
  touch "$LOG"
  set +e
  out=$(cd "$work/repo" && PATH="$stubs:$PATH" GITHUB_REF=${REF:-refs/heads/master} \
    ACTIONS_ID_TOKEN_REQUEST_TOKEN=${TOKEN-request} \
    ACTIONS_ID_TOKEN_REQUEST_URL="file://$work/token.json?api-version=1" \
    FORGEJO_OUTPUT=$work/output FORGEJO_STEP_SUMMARY=$work/summary "$tool" "$@" 2>&1)
  status=$?
  set -e
}

pushed() {
  grep '^niks3 push ' "$LOG" | cut -d' ' -f3- | tr ' ' '\n' | sort | tr '\n' ' '
}

repo

# warm-inputs: entries when a set runs, none otherwise.
STUB_WARM_LABELS='[{"name":"warm-common-next-m","label":"w:m@common-next"}]' run warm-inputs
[[ $status == 0 ]] || fail "warm-inputs: exit $status: $out"
[[ "$(<"$work/output")" == 'entries=[{"name":"warm-common-next-m","label":"w:m@common-next"}]' ]] ||
  fail "warm-inputs output: $(cat "$work/output")"
! grep -q '^niks3' "$LOG" || fail "warm-inputs pushed"
STUB_WARM_LABELS='[]' run warm-inputs
[[ $status == 0 ]] || fail "warm-inputs without entries: exit $status: $out"
[[ ! -s "$work/output" ]] || fail "warm-inputs without entries: $(cat "$work/output")"
[[ "$out" == *'No warm entries'* ]] || fail "warm-inputs without entries: $out"

run warm-build heavy-x
[[ $status != 0 ]] || fail "a non-warm entry was accepted"

# A full build: the toplevel's result is published and leak-checked.
scenario 0 top-out app-out lib-out broken-out sub-out tool-out
run warm-build warm-common-next-m
[[ $status == 0 ]] || fail "full build: exit $status: $out"
[[ "$(pushed)" == "$s/top-out " ]] || fail "full build pushed: $(pushed)"
grep -qx "nix run --no-write-lock-file .#check-no-flake-source-leak -- --entry warm-common-next-m $s/top-out" "$LOG" ||
  fail "full build: no leak check"
grep -q -- '--keep-going' "$LOG" || fail "full build: no --keep-going"
[[ "$(<"$work/summary")" == '### warm-common-next-m: built' ]] || fail "full build summary: $(cat "$work/summary")"
[[ "$(tail -n 1 <<<"$out")" == '==== warm-common-next-m: built ====' ]] || fail "full build log: $out"

# A partial build: the outputs it built are pushed, lib-out too, though the
# only derivation that refers to it failed; the substituted sub-out and the
# fetched tool-out are not. The failures are listed, and the job succeeds.
scenario 1 app-out lib-out sub-out tool-out
run warm-build warm-common-next-m
[[ $status == 0 ]] || fail "partial build: exit $status: $out"
[[ "$(pushed)" == "$s/app-out $s/lib-out " ]] || fail "partial build pushed: $(pushed)"
! grep -q 'check-no-flake-source-leak' "$LOG" || fail "partial build: leak check without a toplevel"
grep -qx -- "- \`$s/broken.drv\`" "$work/summary" || fail "partial build summary: $(cat "$work/summary")"
! grep -q "top.drv" "$work/summary" || fail "partial build summary lists the dependent: $(cat "$work/summary")"
grep -q '^1 more were not built because a dependency failed' "$work/summary" ||
  fail "partial build summary: $(cat "$work/summary")"
expected="==== warm-common-next-m: not built because a dependency failed ====
$s/top.drv
==== warm-common-next-m: derivations that failed to build ====
$s/broken.drv
==== warm-common-next-m: 1 failed, 1 not built after a failure ===="
[[ "$(tail -n 5 <<<"$out")" == "$expected" ]] || fail "partial build log: $out"

# Off master: the same, but a dry run that asks for no token.
REF=refs/heads/feature TOKEN='' run warm-build warm-common-next-m
[[ $status == 0 ]] || fail "dry run: exit $status: $out"
! grep -q '^niks3' "$LOG" || fail "dry run pushed"
[[ "$out" == *"Dry run on refs/heads/feature"*"$s/app-out"* ]] || fail "dry run: $out"
grep -q "broken.drv" "$work/summary" || fail "dry run summary: $(cat "$work/summary")"

# Infrastructure failures fail the job.
TOKEN='' run warm-build warm-common-next-m
[[ $status != 0 ]] || fail "no token: exit 0: $out"
! grep -q '^niks3' "$LOG" || fail "no token: pushed"

# An entry that fails to evaluate is reported, and the job succeeds.
STUB_EVAL_FAIL=1 run warm-build warm-common-next-m
[[ $status == 0 ]] || fail "evaluation failure: exit $status: $out"
! grep -q '^nix build' "$LOG" || fail "evaluation failure: built"
! grep -q '^niks3' "$LOG" || fail "evaluation failure: pushed"
expected='### warm-common-next-m: evaluation failed, nothing built

```
error: evaluation failed
```'
[[ "$(<"$work/summary")" == "$expected" ]] || fail "evaluation failure summary: $(cat "$work/summary")"
expected='==== warm-common-next-m: evaluation failed, nothing built ====
error: evaluation failed'
[[ "$(tail -n 2 <<<"$out")" == "$expected" ]] || fail "evaluation failure log: $out"

# A failure without an evaluation error is ci-gcroot's own, and fails.
STUB_EVAL_FAIL=silent run warm-build warm-common-next-m
[[ $status != 0 ]] || fail "evaluation without an error: exit 0: $out"

# A failure before anything built publishes nothing, and the job succeeds.
scenario 1 sub-out tool-out
printf '%s\n' 'these 4 derivations will be built:' "  $s/top.drv" "  $s/app.drv" "  $s/broken.drv" \
  "  $s/lib.drv" >"$store/dry-run"
run warm-build warm-common-next-m
[[ $status == 0 ]] || fail "nothing built: exit $status: $out"
! grep -q '^niks3' "$LOG" || fail "nothing built: pushed"
[[ "$out" == *'Nothing to publish'* ]] || fail "nothing built: $out"
grep -qx -- "- \`$s/lib.drv\`" "$work/summary" || fail "nothing built summary: $(cat "$work/summary")"

scenario 1 app-out lib-out sub-out tool-out
: >"$store/dry-run"
run warm-build warm-common-next-m
[[ $status != 0 ]] || fail "failed build with nothing unbuilt: exit 0: $out"
[[ "$out" == *'no derivation is left unbuilt'* ]] || fail "failed build with nothing unbuilt: $out"
! grep -q '^niks3' "$LOG" || fail "failed build with nothing unbuilt: pushed"

scenario 0 top-out app-out lib-out broken-out sub-out tool-out
STUB_LEAK_STATUS=1 run warm-build warm-common-next-m
[[ $status != 0 ]] || fail "source leak: exit 0: $out"
! grep -q '^niks3' "$LOG" || fail "source leak: pushed"

# With git-crypt files, the roots go through the audit, which refuses one
# that holds the repository's tree.
repo locked
echo "$locked" >>"$store/outputs/lib.drv"
scenario 1 app-out lib-out sub-out tool-out
echo "$locked" >>"$store/valid"
STUB_SOURCE=$locked run warm-build warm-common-next-m
[[ $status != 0 ]] || fail "audit: exit 0: $out"
[[ "$out" == *"a closure holds this repository's tree"* ]] || fail "audit: $out"
! grep -q '^niks3' "$LOG" || fail "audit: pushed"

echo 'publish-ci-cache warm: all passed'
