# Status and ls

## `swl status [<workspace>] [--no-fetch]`, `swl status <consumer>#<MR>`

Where the change stands: a tree per consumer, its shared checkouts and
`swl.toml` entries below it by input path. Each row (checkout or MR) has
its stage, `waits: <who>` and `next: <step>`; detail lines give local
facts (HEAD, branch, clean/dirty, the rev each consumer locks and HEAD
ahead/behind it, the MR and its CI). It fetches first; `--no-fetch` uses
known refs and skips the consumers' MRs (the forge still gives the
shared and `swl.toml` MRs): a pushed consumer shows `pushed`, next `rerun
without --no-fetch`. `swl status swan-lake#12` (`--from swan-lake#12`) reads a
published change without a workspace. Exit 0 unless it cannot run.

```
swan-lake                          CI green  waits: owner  next: wait for swan-lake-common#24 (merge swan-lake-common#24)
│  HEAD 1c0ffee  sl-0060-foo  clean
└─ common: swan-lake-common@common  CI green  waits: owner  next: merge swan-lake-common#24
```

Who a row waits for:
- `anyone`: whoever works on the change, you. Do the `next:` step.
- `owner`: merging, promoting, landing. Not yours: report and stop.
- `nobody`: CI, a mirror or the forge is working, or nothing is left;
  check again later.

The stages, from least to most advanced:
- `local`: the branch is not on the remote; next `swl publish`. Also a
  detached checkout with changes: the next step names the `git -C
  <checkout> switch …` onto the workspace's branch, saying whether the
  remote has it or which checkout does.
- `needs publish`: unpushed commits, no `swl.toml` entry yet, or the MR
  closed; or the branch diverged from or is behind its remote one: merge
  or rebase onto it, then publish.
- `MR force-pushed elsewhere; behind` / `; superseded`: the MR moved on
  without your local commits; the next step names the `git` command
  (`swl start <consumer>#<MR>` does it too).
- `pushed`: pushed, no MR yet or it cannot be read.
- `MR open`, `MR open (draft)`, then `CI pending`, `CI failing`,
  `CI green`: CI failing is yours to fix (`swl ci log <repo>#<MR>`).
- `merged`, `promoted`: the shared MR merged, then reached the declared
  branch (`swan-lake-current` for common).
- `landing pushed`: the consumer's lock commit is pushed; the owner's.
- `obsolete: its change is in <base>`: close it (or `swl land`
  does); then `landed`.
- `experiment (<input> of <consumer>, ...)`: common's MR of a running
  experiment (`swl agent-hooks show-document experiment`).
- `landed`: done; the workspace can go (`swl ws remove`).

Also: `no MR needed` (a shared checkout at what the consumers lock),
`no change` (a consumer branch with nothing new), `not a change (detached
at origin/master)` (a consumer added with `ws add --detached`),
`unknown (<reason>)` (the forge or a ref unreadable; a rejected login
says `run fj auth login`). A misnamed checkout is noted on its row,
the fix on stderr.

After the rows: consumers whose base locks common behind its promotion
branch (`consumers behind swan-lake-current …`), a landed change of
common that `swl bump` has not moved them to; `swan-lake-current … is
behind common's master …` for unpromoted commits: `(swl bump promotes
them)` after a stopped bump, else `not promoted (swl promote …)` (all the
owner's). Then, for a workspace, the running swl and its wrappers' one;
if they differ, a warning says to rerun `swl env`.

## `swl ls [--no-fetch] [--width N]`, `swl ls --local`

All work in progress, from anywhere:
- a line per workspace below `workspaces/`: the stage, waits and next step
  of its least advanced row, then its open MRs; `removable` marks one that
  `swl ws prune` would remove (all landed, nothing local);
- consumers whose locked experiment of common is behind their locked
  common;
- consumers whose base locks common behind its promotion branch
  (`swan-lake-current`): promoted, not bumped (`swl bump`, the owner's);
- the forge's open MRs that no workspace holds, grouped by ticket, each
  group with the `swl start --from <consumer>#<MR>` that joins it (as `swl
  start <consumer>#<MR>`);
- the owner's lander queue (`swl land`): each change's stage, such as
  `in train` or `stopped (owner)`. Any swl command may start the lander for it; fine.

It fetches every source and asks the forge, workspaces read side by side;
`--no-fetch` reads local workspaces and refs only. An unreachable forge
makes its rows `unknown`, all lines still printed, and a last stderr line
says to try `swl ls --no-fetch`. Exit 0, also with `unknown` lines.

`swl ls --local` (`-l`) is quickest: local git only (no forge, fetch or
stage). A line per workspace: each checkout's repo and branch (or
`(detached)`), `+N` for commits on no branch of its remote, `dirty` for
uncommitted changes:

```
  SL-0060-foo  swan-lake sl-0060-foo +1 dirty  swan-lake-common sl-0060-foo +2
```

Use `swl ls` or `swl status` for where a change stands. Output without
colour (a pipe) ends each MR line with its URL.

## `--follow`

`swl status … --follow` and `swl ls --follow` keep watching, read-only;
agents may run them: `swl agent-hooks show-document follow`.
