#!/usr/bin/env bash
# The matrix of a merge request's CI, as the step output `entries`: the
# checkout's ciMatrixLabels without the entries that ci-matrix-gate verified,
# or all of them when the gate cannot tell.
# modules/ci-matrix-gate.nix packages it with the gate; nix is the caller's.
set -euo pipefail

swl_status=false
if [[ "${1:-}" == --swl-status ]]; then
  swl_status=true
  shift
fi
if (( $# != 1 )); then
  echo 'usage: pr-matrix-entries [--swl-status] <expected-head-sha>' >&2
  exit 2
fi
head_sha=$1

original=$(nix eval --json .#ciMatrixLabels.x86_64-linux)
original=$(jq -ces '
  if length == 1 and (.[0] | type == "array" and length > 0 and all(.[];
    type == "object" and keys == ["label", "name"] and
    (.name | type == "string" and test("\\A[A-Za-z0-9_-]+\\z")) and
    (.label | type == "string")
  ) and (map(.name) | length == (unique | length)))
  then .[0] else error("invalid original matrix labels") end
' <<< "$original")
entries=$original

if [[ ! "$head_sha" =~ ^[0-9a-f]{40}$ || "$head_sha" != "$(git rev-parse --verify HEAD)" ]]; then
  echo 'pr-matrix-entries: checkout SHA mismatch; queueing the original matrix' >&2
elif filtered=$(ci-matrix-gate "$head_sha" <<< "$original"); then
  # With --swl-status, common's required status `*/ ?:swl* (pull_request)`
  # gets an entry of its own when the gate verified every entry that matches
  # it. Only that entry has gateResult: the check above accepts just name and
  # label.
  if ! entries=$(jq -cne --argjson original "$original" --argjson filtered "$filtered" \
    --argjson swl_status "$swl_status" '
    def swl: .label | test("^.:swl");
    {name: "__swl_gate_result", label: "t:swl gate result", gateResult: true} as $marker
    | if $swl_status and ($original | any(.[]; .name == $marker.name or .label == $marker.label))
      then error("reserved gate marker collision")
      elif ($filtered | type) != "array" or
           $filtered != [$original[] | select(. as $entry | $filtered | index($entry) != null)]
      then error("gate output is not an ordered subset of the original labels")
      elif $swl_status and ($original | any(.[]; swl)) and ($filtered | all(.[]; swl | not))
      then $filtered + [$marker]
      else $filtered end
  '); then
    echo 'pr-matrix-entries: cannot use gate output; queueing the original matrix' >&2
    entries=$original
  fi
else
  status=$?
  if (( status == 3 )); then
    echo 'pr-matrix-entries: confirmed source leak; refusing to schedule the matrix' >&2
    exit "$status"
  fi
  echo "pr-matrix-entries: gate unavailable (exit $status); queueing the original matrix" >&2
fi

printf 'entries=%s\n' "$entries" | tee -a "$FORGEJO_OUTPUT"
