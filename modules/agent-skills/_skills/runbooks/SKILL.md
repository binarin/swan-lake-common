---
name: runbooks
description: Write an Org runbook for a human-run exploratory or verification demo, or for a procedure with significant privileged or manual involvement. The human runs it step by step in Emacs (runbook-mode). Also use to read or fix a runbook in progress.
---

# Runbooks

A runbook is an Org file holding a procedure and its execution state. The
human runs it in Emacs with `runbook-mode`: a preview shows what runs and
where, a fresh terminal runs it, and the results go back into the file.
You write the file and read the results from it. The file is the shared
state; don't repeat it in chat.

Also read, when you need them:
- `patterns.md` (next to this file): copy-ready steps for variables and
  slots, `:extract`, input steps, manual steps, other hosts, `$sl_tmp`,
  preflight probes, retries, delayed evidence, DNS, commits, deploys,
  libraries, one-use ids and build-ahead.
- `reading-state.md`: the `runbook` command and `runbook check`'s codes,
  keywords, properties, slots and masked values, logs, blocking, fixing a
  `FAIL`, review points, late steps and phase checkpoints.

Project instructions may add conventions; follow them.

## When to use one

Write one for a human-run demo (exploration or verification), or a
procedure with significant privileged or manual involvement, such as an
owner-only cutover, hardware interaction or dashboard work. Command
count alone is not a reason to write one.

Don't rehearse a runbook in a nested or throwaway environment before
handing it over unless the human asks: their run is the test, and a
failed step is fixed in place.

## Make it standalone

Declare the starting state, goal and success criteria (or what to
observe in an exploratory demo). Name the execution hosts, access,
tools, inputs and where to find the evidence. The human should be able
to start from that state without the chat or your shell, checkout or
cached credentials. Distinguish prerequisites, actions and evidence
that the intended result actually happened.

Read project guidance first and, if you need an example, use one relevant,
checked example; don't trawl old runbooks. Learn the interfaces and expected
behavior you need to write the steps, and test examples offline. Put access,
tools, credentials and other conditions that depend on the real execution
host into runnable, non-changing Preconditions there. Don't pre-run the
step the demo is meant to exercise. Record what you checked, where,
against which input or revision, and the result or log path; that's not
evidence from the human's run. Leave owner-only actions to the human;
don't invent UI navigation.

## Where it lives

`~/runbooks/<ticket>-<topic>/<topic>.org` on your host, such as
`~/runbooks/OPS-12-db-move/db-move.org`; not `/tmp`, not a worktree.
Runs write their logs to `<topic>.d/` next to it. Finished runbooks stay
there.

Write it atomically: write `<topic>.org.tmp` in the same directory, then
`mv` it over the runbook; the human's Emacs reloads it. The runner writes
into the file after every run, so read it again right before each edit.
Coordinate with the human: don't edit a running step until its attempt
has been recorded. This is coordination, not a runner safeguard.

## Checking it

Run `runbook check FILE` after every edit, and before you tell the human
a runbook is ready. Fix every error (it exits 1): the problems `status`
and `preview` report, undeclared `$x`, placeholders, a duplicate `:ID:`,
a step heading run into the text before it.
Fix a warning or leave it, as you judge, with no explanation needed; a
block that keeps one on purpose says `:nocheck CODE[,CODE]` (only block
warnings; errors can't be silenced). Codes: `reading-state.md`.

## Reading its state

`runbook status FILE` gives each step's keyword, attempts, exit, verdict
and blockers, and which steps are next; `--json` adds the last lines of
results, log paths, variables and problems. `runbook preview FILE
[ID[@ROW]]` shows, as JSON, what running a step would do: its commands
expanded, where, its variables and what blocks it. Use them instead of
parsing the Org yourself; open the file or a log when they don't say
enough. After an edit, verify affected step IDs and effective execution
locations with status and a targeted preview when available (see
`reading-state.md`). Values kept or generated only on the Emacs host
(sensitive ones, `$sl_tmp`) aren't resolved on your host; that's normal.
`runbook review` settles a review point (below); it is the command's
only write and is atomic too.

## Where it runs

The Emacs host is where the human's Emacs process runs. Blocks default
to that host, even if the file is opened over TRAMP. `WHERE` can put a
block elsewhere (see below); the effective execution location, not the
file's host, determines which paths, tools and devices it can use.
`$sl_tmp` exists on the Emacs host only. A check in your own shell only
proves what happened there.

## File skeleton

```org
# -*- mode: org; mode: runbook -*-
#+TITLE: Verify the app is active on web1
#+TODO: TODO NEXT FAIL AGNT | DONE CNCL
#+PROPERTY: WHERE /rpc:web1:

Start with app installed and TRAMP access to web1, which needs bash and
systemctl. No inputs or changes are needed. Success is an active result
from systemctl on web1; see the result under the final block.

* Preconditions
Confirm the status tool is available on web1.

** TODO Find systemctl on web1
:PROPERTIES:
:ID: systemctl-on-web1
:END:
The next step uses it to read the app's state.
#+begin_src bash
command -v systemctl
#+end_src

* Verify the app
Check the service manager's current state.

** TODO Check the app is active
:PROPERTIES:
:ID: app-active
:END:
An installed but inactive service does not pass.
#+begin_src bash :expect regex "^active$"
systemctl is-active app
#+end_src
```

## Core rules

- **Phases** are top-level headings without a keyword: a one-line goal and
  at most 7 steps. Start with *Preconditions*: check the applicable
  access, tools on the Emacs host and targets, keys, checkout and builds
  before any changes.
- **Steps** are headings with `TODO`, a unique `:ID:` (a short kebab slug
  that survives title changes), an imperative title and one sentence of
  *why*.
- **Blocks:** a step holds `bash` src blocks, run in order. One block is
  one command (a pipeline, heredoc or `\` continuation counts as one), at
  most about 5 lines. Related commands go in separate blocks of one step,
  unrelated ones in separate steps.
- **Removing a block** removes its `#+RESULTS:` with it; left behind, its
  old output stays in the step and misleads the human and you.
- **Every changing step ends with its own check block**, with `:expect`,
  right after the change; not in a check phase at the end. A deploy is
  followed by a health check of what it deployed.
- **Expect** states success: `contains "..."`, `not_contains "..."`,
  `regex "..."` (Emacs regexp, backslashes doubled), `lines ">=1"`. A
  failed expect fails the step even with exit 0. A count (`grep -c`,
  `wc -l`) prints one line: expect `regex "^N$"`, not `lines "N"`. List
  files one per line with `ls -1`: plain `ls` may print columns.
- **Errexit:** blocks run with `set -euo pipefail`. No `|| true` to hide
  failures; `:errexit no` only when a non-zero exit is expected and
  checked.
- **Idempotent:** a re-run, or a step the human already did by hand, must
  pass, e.g. `git diff --cached --quiet || git commit ...`.
- **Eventually consistent checks** (DNS, a service coming up) bound both
  each probe and the whole retry loop. Never query a DNS name before the
  record exists (see `patterns.md`).
- **Evidence** must match the change. Check the exact returned ID when
  there is one. Tie log evidence to the real event (e.g. an invocation
  ID or a marker the block wrote), not just a time window. Don't change
  the state you mean to observe. For delayed checks, verify the required
  date or event has actually passed before observing the result.
- **Sensitive:** `:sensitive t` on any block that may print a secret,
  token or key; its output is never stored.
- **Where:** set `:WHERE:` on a step or ancestor, or `#+PROPERTY: WHERE`
  for the file. The nearest wins; a block's `:where` overrides it, but
  all blocks in a step must run in the same place. A local path such as
  `~/` returns execution to the Emacs host. For a remote location use a
  TRAMP name supported by the human's Emacs, e.g. `/rpc:host:dir`;
  `host:dir` means `/ssh:host:dir`. No variables in `WHERE`.
  A command can also call `ssh` explicitly (see `patterns.md`). A block
  that feeds ssh's stdin (`ssh host cmd <file`, a pipe) must not use
  `ssh -n`, nor a helper that adds it: the command would read nothing.
- **Fresh shell per block:** shell-local assignments are fine within a
  block; they don't carry to the next one. The default directory is the
  runbook's directory, or the human's home when the file is remote. Use
  absolute paths; `cd` inside the block where needed. Files that must
  outlive a block go into `$sl_tmp`, a directory on the Emacs host kept
  until the runbook is finished (not on a remote `:where`), instead of
  `mktemp`. Results and logs are best effort: output that must be kept,
  to read later or as evidence, the block `tee`s to a file under
  `$sl_tmp` or the runbook's `.d/`.
- **Variables, not placeholders:** never `<...>`, `XXX` or "fill in". A
  value known up front is a `:VAR-x:` property on the phase (or
  `#+PROPERTY: VAR-x value` for the file); a value known only at run time
  fills an empty slot, `:VAR-x:` declared on the heading above both the
  step that produces it and the steps that use it, by an `:extract`
  block or an input step (`:INPUT: x`). The runner resolves references
  to declared slots before Bash, so a block can't supply its own empty
  slot by assigning to that name. Commands use `"$x"`. Names are lowercase;
  nothing passes between sibling phases. See `patterns.md`.
- **Secrets** (PIN, token, passphrase) go into `:VAR-x+sensitive:` slots,
  filled by `:INPUT: x+sensitive` or an `:extract` on a `:sensitive t`
  block. The file shows `••••`; the value never reaches you. Never write
  a real secret into the file yourself. A secret the human types or
  pastes (a key from a web console, a password to hash) is such an input
  step, feeding the block that writes it; not a manual step whose pasted
  output an `:expect` judges.
- **Long prefixes** go into a shell function in a `* Library` heading
  tagged `:library:`, pulled in with `<<name>>` on its own line. No noweb
  inside a line, no `<<name(args)>>`.
- **Manual steps** (browser, dashboard, hardware, another device):
  `:RUNNER: manual` on the step. Without a block it is a checklist of
  `- [ ]` items the human ticks; with blocks, the human copies the
  commands (with their variables) from the preview, runs them elsewhere
  and pastes the output, which `:expect` and `:extract` judge. Follow it
  with a check where possible. Never a `read -rp ... yes` block.
- **Review points**, sparingly: `:REVIEW: agent` on a step (or its phase)
  only where its output needs your interpretation before anything goes
  on, such as a diff or a plan to judge. A run that passes leaves it
  `AGNT`, blocking later steps, until you read it and run `runbook review
  FILE ID --accept` (`ID@ROW` for a matrix cell), or `--reject "reason"` (then `FAIL`; fix it as for
  any `FAIL`). Never for what `:expect` can check.
- **Plan phase by phase:** write every phase heading and goal up front.
  Make runnable phases complete. A later phase that needs unknown
  results holds one `AGNT` checkpoint naming the required evidence;
  stop there until the agent fills it in (see `reading-state.md`).
- For steps repeated per key or host, use a `:MATRIX: t` phase with one
  heading per row. Give each row a stable `:ID:`; `$sl_row` contains that
  ID. Reuse named blocks under `* Library :library:` with `#+CALL`. Use
  `:var` only for library parameters. `:dir` and choice steps are not
  supported.

## In chat

- Name the file once when you create it, as its absolute path on your
  host, printed plain (`/home/USER/runbooks/<ticket>-<topic>/<topic>.org`):
  pi links it, and the human opens it in Emacs from there. Never a TRAMP
  name or a bare `~` path.
- Then keep replies short and name step ids ("fixed `make-cred`, re-run
  it"). Don't paste commands that are in the file.
- After adding or rewriting steps once the human has started, list the
  new step ids in chat in the order to run them.
- Answer side questions in chat; change the file only when the plan
  changes.

## Finishing

When every step is `DONE` or `CNCL`, read the file once more, check that
no sensitive output got into it, and re-check or ask about any `DONE` set
by hand (`:SET_BY: hand`). Then:
1. Post the outcome comment on the ticket; name the host and the path of
   the runbook. Don't attach it as a tracker document: the file and its
   `.d/` stay in `~/runbooks/`.
2. If the procedure is likely to be repeated, offer to save a copy with
   its results cleared.
