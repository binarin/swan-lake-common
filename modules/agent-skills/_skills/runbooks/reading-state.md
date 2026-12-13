# Reading a runbook's state

The runner writes everything into the file and next to it. Read the file
again before you answer about it or edit it.

## The runbook command

```sh
runbook status FILE            # n/m done, next steps, a line per step
runbook status FILE --json     # also results, logs, variables, problems
runbook preview FILE [ID[@ROW]]  # JSON: what running it would do
runbook review FILE ID[@ROW] --accept | --reject "reason"
```

- It runs on your host, from the file as it is on disk. `next` lists the
  unfinished steps nothing earlier blocks; a matrix cell is `ID@ROW`.
- Sensitive values kept on the human's Emacs host show as `"••••"` with
  `"resolvable_here": false`, and `$sl_tmp` as `"generated":
  "emacs-host"`: that is expected, not a problem. Such a block has no
  `hash`. A step without a remote `:WHERE:` runs on `"emacs-host"`.
- `review` is its only write: atomic (a temporary file renamed over the
  runbook), refused for a step that is not `AGNT`. Exit 1 is a refusal,
  with nothing written; exit 2 a usage error.

## Keywords

| Keyword | Means |
|---|---|
| `TODO` | not run yet |
| `NEXT` | running, or some of its blocks are done |
| `FAIL` | the last run failed, or a block's latest state is `FAIL` |
| `AGNT` | waiting on you: a review point that passed, or a placeholder stub (below) |
| `DONE` | every block's latest state is `DONE` |
| `CNCL` | skipped on purpose |

The keyword is recomputed only when a run ends: editing a block of a
`DONE` step leaves it `DONE` until it runs again.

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
  variable for the steps under it. Empty, it is a slot not filled yet:
  steps that use `$x` are refused until it is.
- `:SET_BY-x: step-id` next to it names the step that filled the slot
  (an `:extract` block, or an input step with `:INPUT: x`). Read the
  value from the slot; a re-run fills it again.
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
2. Edit the failing block, or add a fix step before it (tagged `:new:`,
   below). Leave the keyword alone.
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
- `runbook review FILE ID --accept` when the output is what the step
  needed: the step becomes `DONE` and the next one can run. Tell the
  human in chat.
- `runbook review FILE ID --reject "what is wrong"` otherwise: the step
  becomes `FAIL`, with the reason as a line under it. Fix it as any
  `FAIL` (above).

Never edit the keyword of a review point yourself, and never accept one
you have not read.

## A DONE set by hand

`DONE` with `:SET_BY: hand` is unverified: the human did it outside the
runner, or just marked it. Its `:EXIT:` and results may be from an earlier,
failed run. Before relying on it, ask the human what they did, or add a
check step and have them run it.

## Steps added late

Any step you add or rewrite after the human has started gets the heading
tag `:new:`, and you list those step ids in chat in the order to run
them. The runner removes the tag on the step's first run.

```org
** TODO Deploy web1                                                   :new:
```

## Placeholder phases

A phase whose steps depend on results not known yet holds one `AGNT`
stub step without blocks. It blocks every later step, so the human can't
skip ahead by accident.

```org
* Point the app at db2
Filled in once db2's address is known (step =db2-address=).

** AGNT Fill in this phase once db2's address is known
:PROPERTIES:
:ID: point-app-stub
:END:
The agent replaces this step with the real ones.
```

When the inputs are known, replace the stub with the real steps, tag them
`:new:`, and rename the phase for what remains to do (if the human did
part of it by hand, the phase names only the rest). Then list the new
steps in chat.
