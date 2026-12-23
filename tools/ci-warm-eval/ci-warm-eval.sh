# ci-warm-eval [FLAKE [SYSTEM]]: evaluates the derivation of every entry
# of FLAKE's ciMatrixWarm.SYSTEM (default . and x86_64-linux). Builds
# nothing.
#
# An evaluation error is reported in the log and the job summary, and never
# fails the job: a merge request's common-next* inputs lack its own common
# changes until the next bump, so an error there need not be the change's
# (ADR-0037). The job fails only when the tool cannot run.
#
# All entries share one Determinate Nix process, an exception to one system
# per process that the nix-eval runners are sized for. The runner's
# determinate-nix is aliased as nix only for ci-gcroot, which roots what
# evaluation imports from derivations; the daemon and the job's other nix
# calls stay stock. Under `swl ci env`, determinate-nix is swl's wrapper, so
# the job's input overrides still apply.
set -euo pipefail

flake=${1:-.}
system=${2:-x86_64-linux}
summary=${FORGEJO_STEP_SUMMARY:-${GITHUB_STEP_SUMMARY:-/dev/null}}

if ! type -P ci-gcroot >/dev/null; then
  echo 'ci-warm-eval: needs the runner-provided ci-gcroot on PATH' >&2
  exit 1
fi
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

status=0
PATH="$tmp:$PATH" NIX_REMOTE=daemon ci-gcroot nix --name warm-eval -- \
  eval --option eval-cores 4 --no-write-lock-file --json \
  "$flake#ciMatrixWarm.$system" \
  --apply 'builtins.mapAttrs (_: output: output.drvPath)' \
  >"$tmp/drvs.json" 2> >(tee "$tmp/stderr" >&2) || status=$?
# Waits for tee, so that the error is complete.
wait

if ((status != 0)); then
  # An evaluation error names itself; anything else is the tool's own.
  if ! grep -q '^error:' "$tmp/stderr"; then
    echo "ci-warm-eval: ci-gcroot failed with exit $status" >&2
    exit "$status"
  fi
  {
    printf '### Warm evaluation failed\n\n'
    printf 'This does not fail the merge request: warm evaluation only reports. '
    printf "The common-next* inputs get common's changes only from the next bump, "
    printf "so the error need not be this change's.\n\n"
    printf '```\n'
    # The error itself, without the progress lines before it.
    sed -n '/^error:/,$p' "$tmp/stderr" | head -n 60 || true
    printf '```\n'
  } >>"$summary" || true
  echo "ci-warm-eval: evaluation failed with exit $status; reported only"
  exit 0
fi

jq -r '
  if length == 0 then "ci-warm-eval: no warm entries"
  else to_entries[] | "\(.key) \(.value)" end
' "$tmp/drvs.json"
