# Reading a runbook's state

The runner writes everything into the file and next to it. Read the file
again before you answer about it or edit it.

## Keywords

| Keyword | Means |
|---|---|
| `TODO` | not run yet |
| `NEXT` | running, or some of its blocks are done |
| `FAIL` | the last run failed, or a block's latest state is `FAIL` |
| `AGNT` | waiting on you: a placeholder stub (below) |
| `DONE` | every block's latest state is `DONE` |
| `CNCL` | skipped on purpose |

The keyword is recomputed only when a run ends: editing a block of a
`DONE` step leaves it `DONE` until it runs again.

## Properties

On each step heading:
- `:ATTEMPTS:`: runs so far, one per run whatever it covered.
- `:EXIT:`: exit status of the last block that ran (128+N for a signal).
- `:VERDICT:`: `pass` or `fail: ...` (`block N: ...` with several
  blocks), when a block that ran has `:expect`.
- `:BLOCKS:`: each block's latest state, keyed by a hash of what it runs,
  such as `3f2a1b9c=DONE 9d0e11aa=FAIL`. A block you edited gets a new
  hash and reads as `TODO`.
- `:SET_BY: hand`: the human set the keyword by hand (with the time); the
  next run clears it.

## Results and logs

- Each block that ran has a `#+RESULTS:` with the last 20 lines of its
  output. A longer output starts with `[... N earlier lines in
  <topic>.d/<id>.log]`.
- The full output is in `<topic>.d/<id>.log`, one section per block with
  its shell, exit, verdict and command; earlier attempts are kept as
  `<id>.N.log`. Read the log when the 20 lines don't explain a failure.
- Blocks run with `NO_COLOR=1` and `CLICOLOR=0`, and escape codes are
  stripped from results and logs.
- A `:sensitive t` block stores no output, only its exit code and
  verdict; a run of only sensitive blocks writes no log.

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
why. A step that creates a one-use resource (a workflow id) must not be
re-run unchanged; derive the id in the block (see `patterns.md`).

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
** TODO Deploy temporal                                               :new:
```

## Placeholder phases

A phase whose steps depend on results not known yet holds one `AGNT`
stub step without blocks. It blocks every later step, so the human can't
skip ahead by accident.

```org
* Deploy the pins
Filled in once tofu's node key is known (step =tofu-node-key=).

** AGNT Fill in this phase once tofu's node key is known
:PROPERTIES:
:ID: pins-stub
:END:
The agent replaces this step with the real ones.
```

When the inputs are known, replace the stub with the real steps, tag them
`:new:`, and rename the phase for what remains to do (if the human did
part of it by hand, the phase names only the rest). Then list the new
steps in chat.
