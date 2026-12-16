#!/usr/bin/env bash
set -euo pipefail

# Only the producer can add the status-only flag; ordinary labels are unflagged.
original=$(nix eval --json .#ciMatrixLabels.x86_64-linux)
original=$(jq -ces '
  if length == 1 and (.[0] | type == "array" and all(.[];
    type == "object" and keys == ["label", "name"] and
    (.name | type == "string") and (.label | type == "string")
  ) and (map(.name) | length == (unique | length)))
  then .[0] else error("invalid original matrix labels") end
' <<< "$original")

if filtered=$(nix run --no-write-lock-file .#ci-matrix-gate -- "$1" <<< "$original"); then
  # Forgejo requires `*/ ?:swl* (pull_request)`. Keep a matching status only
  # when the original had matches and the gate verified every one of them.
  if ! entries=$(jq -cne --argjson original "$original" --argjson filtered "$filtered" '
    def swl: .label | test("^.:swl");
    {name: "__swl_gate_result", label: "t:swl gate result", gateResult: true} as $marker
    | if ($original | any(.[]; .name == $marker.name or .label == $marker.label))
      then error("reserved gate marker collision")
      elif ($filtered | type) != "array" or
           $filtered != [$original[] | select(. as $entry | $filtered | index($entry) != null)]
      then error("gate output is not an ordered subset of the original labels")
      elif ($original | any(.[]; swl)) and ($filtered | all(.[]; swl | not))
      then $filtered + [$marker]
      else $filtered end
  '); then
    echo "pr-matrix-entries: cannot use gate output; queueing the original matrix" >&2
    entries=$original
  fi
else
  status=$?
  if (( status == 3 )); then
    echo "pr-matrix-entries: confirmed source leak; refusing to schedule the matrix" >&2
    exit "$status"
  fi
  echo "pr-matrix-entries: gate unavailable (exit $status); queueing the original matrix" >&2
  entries=$original
fi

printf 'entries=%s\n' "$entries" | tee -a "$FORGEJO_OUTPUT"
