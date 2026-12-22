# ci-warm-eval [FLAKE [SYSTEM]]: evaluates the derivation of every entry of
# FLAKE's ciMatrixWarm.SYSTEM (default . and x86_64-linux) and fails on any
# evaluation error. Builds nothing.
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

PATH="$tmp:$PATH" NIX_REMOTE=daemon ci-gcroot nix --name warm-eval -- \
  eval --option eval-cores 4 --no-write-lock-file --json \
  "$flake#ciMatrixWarm.$system" \
  --apply 'builtins.mapAttrs (_: output: output.drvPath)' >"$tmp/drvs.json"

jq -r '
  if length == 0 then "ci-warm-eval: no warm entries"
  else to_entries[] | "\(.key) \(.value)" end
' "$tmp/drvs.json"
