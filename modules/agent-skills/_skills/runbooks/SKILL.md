---
name: runbooks
description: Write a procedure the human runs by hand as an Org runbook that they run step by step in Emacs (runbook-mode), instead of commands in chat. Use when the human has to run more than about 3 commands, anything interactive (PIN, key touch, passphrase, browser or dashboard step), the same steps per key or host, or a deploy or cutover; and to read or fix a runbook in progress.
---

# Runbooks

A runbook is an Org file holding a procedure and its execution state. The
human runs it in Emacs with `runbook-mode`: a preview shows what runs and
where, a fresh terminal runs it, and the results go back into the file.
You write the file and read the results from it. The file is the shared
state; don't repeat it in chat.

Also read, when you need them:
- `patterns.md` (next to this file): copy-ready steps for manual
  confirmation, retries, DNS, commits, deploys, libraries, one-use ids,
  landing and build-ahead.
- `reading-state.md`: keywords, properties, logs, blocking, fixing a
  `FAIL`, late steps and placeholder phases.

## When to use one

Write a runbook when the human has to run more than about 3 commands,
anything interactive (PIN, key touch, passphrase, browser or dashboard),
the same steps for several keys or hosts, or any deploy or cutover. A
single command stays a fenced block in chat.

## Where it lives

`~/runbooks/<ticket>-<topic>/<topic>.org` on your host, such as
`~/runbooks/SL-304-tofu-rollout/tofu-rollout.org`; not `/tmp`, not a
worktree. Runs write their logs to `<topic>.d/` next to it. Finished
runbooks stay there.

Write it atomically: write `<topic>.org.tmp` in the same directory, then
`mv` it over the runbook; the human's Emacs reloads it. The runner writes
into the file after every run, so read it again right before each edit.

## File skeleton

```org
# -*- mode: org; mode: runbook -*-
#+TITLE: Deploy the pins to temporal and headscale
#+TODO: TODO NEXT FAIL AGNT | DONE CNCL

One or two sentences: the goal, and what "done" means.

* Preconditions
Tools, reachability, keys and builds are in place before anything changes.

** TODO Check jq on sitri
:PROPERTIES:
:ID: jq-on-sitri
:END:
The later checks parse the daemon's JSON there.
#+begin_src bash :expect contains "/jq"
ssh sitri.home.binarin.info 'command -v jq'
#+end_src

* Deploy temporal
Temporal accepts the worker by its pinned node key.

** TODO ...
```

## Core rules

- **Phases** are top-level headings without a keyword: a one-line goal and
  at most 7 steps. The first is always *Preconditions*: tools on the
  targets *and on the Emacs host* (`dig` was missing on furfur),
  reachability, keys plugged in, the right checkout, and a
  build-ahead step.
- **Steps** are headings with `TODO`, a unique `:ID:` (a short kebab slug
  that survives title changes), an imperative title and one sentence of
  *why*.
- **Blocks:** a step holds `bash` src blocks, run in order. One block is
  one command (a pipeline, heredoc or `\` continuation counts as one), at
  most about 5 lines. Related commands go in separate blocks of one step,
  unrelated ones in separate steps.
- **Every changing step ends with its own check block**, with `:expect`,
  right after the change; not in a check phase at the end. A deploy is
  followed by a health check of what it deployed.
- **Expect** states success: `contains "..."`, `not_contains "..."`,
  `regex "..."` (Emacs regexp, backslashes doubled), `lines ">=1"`. A
  failed expect fails the step even with exit 0.
- **Errexit:** blocks run with `set -euo pipefail`. No `|| true` to hide
  failures; `:errexit no` only when a non-zero exit is expected and
  checked.
- **Idempotent:** a re-run, or a step the human already did by hand, must
  pass, e.g. `git diff --cached --quiet || git commit ...`.
- **Eventually consistent checks** (DNS, a service coming up) use a retry
  loop with a timeout, never one lookup. Never query a DNS name before the
  record exists (see `patterns.md`).
- **Log checks** judge the state after the change: query the current
  state, or read only the log lines after a marker the same block wrote;
  never a time window.
- **Sensitive:** `:sensitive t` on any block that may print a secret,
  token or key; its output is never stored.
- **Where:** blocks run on the human's Emacs host, even when the file is
  opened over TRAMP. For another host write `ssh host '...'` in the
  command; `$x` inside single quotes expands remotely. Host deploys use
  `deploy -s` (CI ran the checks).
- **No state between blocks:** each block starts in a fresh shell, in the
  runbook's directory, or in the human's home when the file is remote.
  Use absolute paths; `cd` inside the block where needed. Files that must
  outlive a block go under `~/runbooks/<ticket>-<topic>/` on the Emacs host.
- **No placeholders:** never `<...>`, `XXX` or "fill in". A value known
  only at run time gets its own step that prints it; then write the
  literal value into the later steps.
- **Long prefixes** go into a shell function in a `* Library` heading
  tagged `:library:`, pulled in with `<<name>>` on its own line. No noweb
  inside a line, no `<<name(args)>>`.
- **Manual steps** (browser, dashboard, hardware): the why sentence says
  what to do; the block is a `read -rp ... yes` confirmation, followed by
  a check where possible.
- **Plan phase by phase:** write every phase heading and goal up front,
  full steps only for phases whose inputs are known. A phase waiting on
  earlier results holds one `AGNT` stub step (see `reading-state.md`).
- **Not supported yet:** `:var`, `:where`, `:dir`, `#+CALL`, and runners
  other than ghostel are refused. Don't use them.

## In chat

- Name the file once when you create it, with its host and path, as a
  TRAMP path if the human's Emacs is elsewhere
  (`/ssh:HOST:/home/USER/runbooks/...`).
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
   `.d/` stay in `~/runbooks/` (archiving them is SL-390).
2. If the procedure is likely to be repeated, offer to save a copy with
   its results cleared.
