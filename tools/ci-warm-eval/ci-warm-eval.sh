# ci-warm-eval [--base REV] [FLAKE [SYSTEM]]: evaluates the derivation of
# every entry of FLAKE's ciMatrixWarm.SYSTEM (default . and x86_64-linux).
# Builds nothing.
#
# An evaluation error fails the job only when HEAD moves an experiment: it
# changes flake.lock's common-next* inputs or common-sets.toml against its
# merge base with REV (a merge request's base, a commit of the repository in
# the working directory). Otherwise the error goes to the log and the job
# summary and the job succeeds: the common-next* inputs lack the change's
# own common until the next bump, whose merge request is where an
# incompatibility blocks (ADR-0037). Without --base, or when REV's history
# is missing, every error fails.
#
# All entries share one Determinate Nix process, an exception to one system
# per process that the nix-eval runners are sized for. The runner's
# determinate-nix is aliased as nix only for ci-gcroot, which roots what
# evaluation imports from derivations; the daemon and the job's other nix
# calls stay stock. Under `swl ci env`, determinate-nix is swl's wrapper, so
# the job's input overrides still apply.
set -euo pipefail

base=
if [[ "${1:-}" == --base ]]; then
  base=${2:?--base needs a revision}
  shift 2
fi
flake=${1:-.}
system=${2:-x86_64-linux}
summary=${FORGEJO_STEP_SUMMARY:-${GITHUB_STEP_SUMMARY:-/dev/null}}

if ! client=$(type -P determinate-nix); then
  echo 'ci-warm-eval: needs the runner-provided determinate-nix on PATH' >&2
  exit 1
fi
version=$("$client" --version)
if [[ "$version" != *' (Determinate Nix '* ]]; then
  echo "ci-warm-eval: expected Determinate Nix, got: $version" >&2
  exit 1
fi
echo "ci-warm-eval client: $version"

tmp=$(mktemp -d "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/ci-warm-eval.XXXXXX")
trap 'rm -rf -- "$tmp"' EXIT
[[ "$client" = /* ]] || client="$PWD/$client"
ln -s -- "$client" "$tmp/nix"

# The common-next* root inputs of the flake.lock at $1, each resolved to its
# lock node with the nodes it refers to inlined, so that renumbered node
# names (nixpkgs_2) compare equal. A missing flake.lock has none.
experiment_inputs() {
  { git show "$1:flake.lock" 2>/dev/null || echo '{"nodes":{"root":{}}}'; } | jq -cS '
    .nodes as $nodes
    | def resolve: $nodes[.]
        | .inputs |= ((. // {}) | map_values(if type == "string" then resolve else . end));
      $nodes[.root // "root"].inputs // {}
      | with_entries(select(.key | startswith("common-next")))
      | map_values(if type == "string" then resolve else . end)
  '
}

# Why an evaluation error fails the job, or nothing when it does not.
blocking_reason() {
  if [[ -z "$base" ]]; then
    echo 'no merge request base was given'
    return
  fi
  local merge_base
  if ! merge_base=$(git merge-base "$base" HEAD 2>/dev/null); then
    echo "the history to the merge request base $base is missing"
    return
  fi
  if [[ "$(experiment_inputs "$merge_base")" != "$(experiment_inputs HEAD)" ]]; then
    echo "this change moves a common-next* input of flake.lock"
  elif ! git diff --quiet "$merge_base" HEAD -- common-sets.toml; then
    echo 'this change edits common-sets.toml'
  fi
}

reason=$(blocking_reason)
if [[ -n "$reason" ]]; then
  echo "ci-warm-eval: an evaluation error fails the job: $reason"
else
  echo 'ci-warm-eval: an evaluation error is reported only: this change does not move an experiment'
fi

status=0
PATH="$tmp:$PATH" NIX_REMOTE=daemon ci-gcroot nix --name warm-eval -- \
  eval --option eval-cores 4 --no-write-lock-file --json \
  "$flake#ciMatrixWarm.$system" \
  --apply 'builtins.mapAttrs (_: output: output.drvPath)' \
  >"$tmp/drvs.json" 2> >(tee "$tmp/stderr" >&2) || status=$?
# Waits for tee, so that the error is complete.
wait

if ((status != 0)); then
  {
    if [[ -n "$reason" ]]; then
      printf '### Warm evaluation failed\n\nIt fails the merge request: %s.\n\n' "$reason"
    else
      printf '### Warm evaluation failed\n\n'
      printf 'It does not fail the merge request: this change does not move an experiment, '
      printf 'whose common-next* inputs lack its common changes until the next bump.\n\n'
    fi
    printf '```\n'
    # The error itself, without the progress lines before it.
    { sed -n '/^error:/,$p' "$tmp/stderr" | grep . || tail -n 20 "$tmp/stderr"; } | head -n 60 || true
    printf '```\n'
  } >>"$summary" || true
  if [[ -n "$reason" ]]; then
    exit "$status"
  fi
  echo "ci-warm-eval: evaluation failed with exit $status; reported only, as this change does not move an experiment"
  exit 0
fi

jq -r '
  if length == 0 then "ci-warm-eval: no warm entries"
  else to_entries[] | "\(.key) \(.value)" end
' "$tmp/drvs.json"
