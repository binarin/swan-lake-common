# Reading a runbook's state

The runner writes everything into the file and next to it. Read the file
again before you answer about it or edit it.

## The runbook command

```sh
runbook status FILE            # n/m done, next steps, a line per step
runbook status FILE --json     # also results, logs, variables, problems
runbook preview FILE [ID[@ROW]]  # JSON: what running it would do
runbook review FILE ID[@ROW] --accept | --reject "reason"
runbook check FILE [--json]      # authoring errors and warnings
```

- It runs on your host, from the file as it is on disk. `next` lists the
  unfinished steps nothing earlier blocks, leaving out `FAIL` and `AGNT`
  ones; a matrix cell is `ID@ROW` (`primary-inspect@primary`: the cell
  `primary-inspect` in the row whose `:ID:` is `primary`).
- Sensitive values kept on the human's Emacs host show as `"••••"` with
  `"resolvable_here": false`, and `$sl_tmp` as `"generated":
  "emacs-host"`: that is expected, not a problem. Such a block has no
  `hash`. A local execution location is reported as `"emacs-host"`;
  its directory resolves only in the human's Emacs.
- `review` is its only write: atomic (a temporary file renamed over the
  runbook), refused for a step that is not `AGNT` and for an `AGNT` step
  without `:REVIEW: agent` (a phase checkpoint). Exit 1 is a refusal,
  with nothing written; exit 2 a usage error.

## runbook check

One line per finding, `ID[@ROW] block N: error|warning CODE: message`
(`line N` off a step); `--json` gives `{errors, warnings, findings:
[{id, row, block, line, level, code, message}]}`. Exit 1 when there is
an error, 0 with warnings alone. Library blocks are checked in the
steps that call them.

Errors, never silenced:
- `problem`: what `status`/`preview` report (no `:ID:`, matrix rows, an
  unknown `#+CALL` or `:REVIEW:`, `:where`, mixed runners,
  declarations); not blockers or slots still empty.
- `undeclared-variable`: a lowercase `$x` that is no runbook variable in
  scope, not `sl_*`, and not assigned earlier in the block (`x=`, `for x
  in`, `read x`, `local`, `export`, ...). Declare it, or fix the typo.
- `placeholder`: `<word>` outside quotes, `XXX`, `TODO`, `FIXME`,
  `CHANGEME`, `# ←` or a lone `...` in a command or a `:VAR-x:` or
  `:WHERE:` value; any but `<word>` in an `:expect` value.
- `duplicate-id`; `displaced-step`, a step heading run into the text
  before it, which Org does not see; `bad-nocheck`, a `:nocheck` naming
  no block warning.

Warnings; a block silences the first six with `:nocheck CODE[,CODE]`:
- `quoted-variable`: an undeclared `$x` in single quotes or a quoted
  heredoc, so not this shell's: fine for a remote shell's own variable.
- `placeholder-quoted`: a `<word>` in quotes in a command, or in
  `:expect`: a placeholder, or literal text such as `'<title>'`.
- `empty-slot-assignment`: the block assigns a declared, still empty
  slot (`x=...`) and reads it; that fills no slot, and the step is
  refused while it is empty. Drop the declaration for the block's own
  variable, or fill the slot by `:extract` or `:INPUT` earlier.
- `long-block`: more than 5 lines.
- `manual-commands`: several commands in a manual step's block, copied
  without errexit.
- `no-expect`: a step's last block has no `:expect` (not input, manual
  or Preconditions steps, nor an `:extract` block).
- `agnt-stub` (a phase checkpoint), `long-phase` (more than 7 steps),
  `first-phase` (not Preconditions), `orphan-result` (a `#+RESULTS:`
  marker no block claims: delete it).

## Verify after editing

Reopen the saved file. When the CLI is available, run `runbook check
FILE` and fix its errors, then use `runbook status FILE` to confirm
affected and neighboring step IDs are still present and in order. Use
`runbook preview FILE ID` (or `ID@ROW`) on the affected steps to
confirm the commands and effective hosts/directories, including
inherited `WHERE`. Otherwise check the Org heading boundaries,
IDs and location properties in the file, and use Emacs preview if
available. Preview verifies the plan, not that it ran successfully.

## Keywords

| Keyword | Means |
|---|---|
| `TODO` | not run yet |
| `NEXT` | running, or some of its blocks are done |
| `FAIL` | the last run failed, or a block's latest state is `FAIL` |
| `AGNT` | waiting on the agent: a review point that passed, or a phase checkpoint (below) |
| `DONE` | every block's latest state is `DONE` |
| `CNCL` | skipped on purpose |

The keyword is recomputed only when a run ends: editing a block of a
`DONE` step leaves it `DONE` until it runs again. Don't treat the old
attempt as proof for the new block; re-run the changed check before
relying on it.

## Properties

On each step heading:
- `:ATTEMPTS:`: runs so far, one per run whatever it covered.
- `:EXIT:`: exit status of the last block that ran (128+N for a signal).
  A step run by hand (`:RUNNER: manual`) has none.
- `:VERDICT:`: `pass` or `fail: ...` (`block N: ...` with several
  blocks), when a block that ran has `:expect` or `:extract`, or was run
  by hand. `extract: no match for x` means the output had no value for
  `x` and the human typed none; `marked failed by hand` means the human
  finished a manual step as failed.
- `:BLOCKS:`: each block's latest state, keyed by a hash of what it runs,
  such as `3f2a1b9c=DONE 9d0e11aa=FAIL`. A block you edited gets a new
  hash and reads as `TODO`.
- `:SET_BY: hand`: the human set the keyword by hand (with the time); the
  next run clears it.
- `:REVIEW: agent` (on the step or an ancestor): a review point.
  `:REVIEWED_BY: agent` and `:REVIEWED_AT:` record your review; the next
  run clears them.

## Variables and slots

- `:VAR-x: value` on a heading (or `#+PROPERTY: VAR-x value`) is a
  variable for the steps under it. The runner resolves declared variables
  before Bash starts. A reference to an empty slot blocks the step even
  if the block assigns that name before using it. An undeclared shell
  local won't appear in preview's variables and lasts only for its block.
- `:SET_BY-x: step-id` next to it names the step that filled the slot
  (an `:extract` block, or an input step with `:INPUT: x`). For a changing
  action, verify the ID came from the intended attempt before acting on
  it; a slot may still hold the value from an earlier attempt.
- `••••` in a `:VAR-x+sensitive:` slot: the value is set, but kept only
  on the human's Emacs host; you can't read it, and you don't need to.
  After a reboot of that host it is gone, and the step that filled it
  must run again. `••••` in results or logs stands for a sensitive value
  that the output showed.
- A list under a block's results, after `#+attr_runbook: :extract x`,
  holds the values the block found for `x` when it found several: the
  ticked item (`- [X]`) is the one the human picked, and fills the slot.
  None ticked means the slot is still empty.
- A log starts with the values of the variables the run passed,
  sensitive ones as `••••`.

## Results and logs

- Each block that ran has a `#+RESULTS:` with the last 20 lines of its
  output. A longer output starts with `[... N earlier lines in
  <topic>.d/<id>.log]`.
- The full output is in `<topic>.d/<id>.log`, one section per block with
  its shell, exit, verdict and command; earlier attempts are kept as
  `<id>.N.log`. Read the log when the 20 lines don't explain a failure.
- In the log header, `on` names the Emacs host; `in` gives the runner's
  directory, which can be a remote TRAMP path. For a command that calls
  another host itself, read the command too. When host identity matters
  to the evidence, have the block report it from where the check runs.
- Results and logs hold what the terminal showed, as plain text. That is
  best effort: long output past the scrollback, cleared screens and
  full-screen programs can lose lines.
- A `:sensitive t` block stores no output, only its exit code and
  verdict; a run of only sensitive blocks writes no log.
- A step run by hand (`:RUNNER: manual`) keeps what the human pasted as
  its output, with the last block; its log says it was run by hand. A
  manual step without blocks is a checklist: its `- [X]` items are what
  the human ticked.

## Blocking

A step runs only when every earlier step is `DONE` or `CNCL`: a `TODO`,
`NEXT`, `FAIL` or `AGNT` step blocks all later ones. The human can
override that on purpose with `C-u C-c C-c`. Later steps `DONE` while
earlier ones are still `TODO` mean the human did so, or did the earlier
ones by hand: ask which before you rely on them.

## Fixing a FAIL

1. Read the step's results, `:VERDICT:` and, if needed, its log.
2. Don't edit a running step until its attempt is recorded. Re-read
   before editing the failing block or adding a fix step before it
   (tagged `:new:`, below). Leave the keyword alone, then verify the edit.
3. Tell the human in chat which step to re-run ("fixed `dns-commit`,
   re-run it"). A run from the heading runs every block again, which is
   why blocks are idempotent; the human can also run just the failed
   block and the ones after it with `C-c C-c` on each.

To give a step up, set it to `CNCL` and add a sentence to its body saying
why. A step that creates a one-use resource (a job name) must not be
re-run unchanged; derive the id in the block (see `patterns.md`).

## Review points

A step with `:REVIEW: agent` that passed is `AGNT`: the human's run
waits on you. Read its results (`runbook status FILE --json`, its
`result_tail` and `log`), then:
- `runbook review FILE ID --accept` (`ID@ROW` for a matrix cell, such as
  `primary-inspect@primary`) when the output is what the step needed: the
  step becomes `DONE` and the next one can run. Tell the human in chat.
- `runbook review FILE ID --reject "what is wrong"` otherwise: the step
  becomes `FAIL`, with the reason as a line under it. Fix it as any
  `FAIL` (above).

Never edit the keyword of a review point yourself, and never accept one
you have not read.

## A DONE set by hand

`DONE` with `:SET_BY: hand` is unverified: the human did it outside the
runner, or just marked it. Its `:EXIT:` and results may be from an earlier,
failed run. Ask the human what they did and get independent evidence before
counting it as proof. For a delayed check, verify the required time or
event had passed when the evidence was collected on the target host;
even a passing attempt collected too early needs a fresh check.

## Steps added late

Any step you add or rewrite after the human has started gets the heading
tag `:new:`, and you list those step ids in chat in the order to run
them. The runner removes the tag on the step's first run.

```org
** TODO Deploy web1                                                   :new:
```

## Phase checkpoints

A later phase that can't be written from known inputs holds one `AGNT`
checkpoint without blocks. It names the evidence needed and where it
comes from. Stop there; don't override the blocker or accept the
checkpoint as if it were a review point (`runbook review` refuses it).

```org
* Point the app at db2
The app connects to the new database.

** AGNT Wait for the db2 endpoint
:PROPERTIES:
:ID: wait-for-db2-endpoint
:END:
Stop here until the agent reads the endpoint recorded by =db2-address=
from the provider and replaces this checkpoint with the remaining steps.
```

When the evidence is available, replace the checkpoint with runnable
steps tagged `:new:`. If some actions were done by hand, verify them and
write the steps for what remains. Then list the new step IDs in chat.
