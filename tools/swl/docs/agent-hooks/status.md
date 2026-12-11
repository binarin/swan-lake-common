# Status and ls

## `swl status [<workspace>] [--no-fetch]`, `swl status <consumer>#<MR>`

Where the change stands: a tree per consumer, its shared checkouts and
`swl.toml` entries below it by input path. Each row is a checkout or MR
with its stage, `waits: <who>` and `next: <step>`; detail lines below it
give the local facts (HEAD, branch, clean or dirty, the rev each consumer
locks and HEAD ahead/behind of it, the MR and its CI). It fetches first.
`--no-fetch` uses the refs already known and does not look up the
consumers' MRs (the shared and `swl.toml` MRs are still read from the
forge): a pushed consumer shows `pushed`, next `rerun without --no-fetch`.
`swl status swan-lake#12` (or `--from swan-lake#12`) reads a published
change without a workspace. Exit 0 unless it cannot run at all.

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
- `local`: the branch is not on the remote. Next: `swl publish`. A
  checkout with changes but no topic branch (detached) is `local` too; the
  next step names the `git -C <checkout> switch …` that puts it on the
  workspace's branch, and whether the remote has that branch; or, when
  another checkout has that branch, which one.
- `needs publish`: unpushed commits, no `swl.toml` entry yet, or the MR
  closed. Also a branch that diverged from or is behind its remote
  branch: merge or rebase onto it, then publish.
- `MR force-pushed elsewhere; behind` / `; superseded`: the MR moved on
  without your local commits; the next step names the `git` command
  (`swl start <consumer>#<MR>` does it too).
- `pushed`: pushed, no MR yet or it cannot be read.
- `MR open`, `MR open (draft)`, then `CI pending`, `CI failing`,
  `CI green`: CI failing is yours to fix.
- `merged`, `promoted`: the shared MR merged, then reached the declared
  branch (`swan-lake-current` for common).
- `landing pushed`: the consumer's lock commit is pushed; the owner's.
- `obsolete: its change is in <base>`: close the MR.
- `experiment (<input> of <consumer>, ...)`: common's MR of a running
  experiment (`swl agent-hooks show-document experiment`).
- `landed`: done; the workspace can go (`swl ws remove`).

Also: `no MR needed` (a shared checkout at what the consumers lock),
`no change` (a consumer branch with nothing new), `not a change (detached
at origin/master)` (a consumer added with `ws add --detached`),
`unknown (<reason>)` (the forge or a ref could not be read; a rejected
login says `run fj auth login`). A misnamed checkout is noted on its row,
with the fix on stderr.

After the rows, a consumer of the change whose base locks common behind
its promotion branch is listed (`consumers behind swan-lake-current …`):
a landed change of common that `swl bump`, the owner's, has not moved it
to yet; and `swan-lake-current … is behind common's master …` when master
has commits not promoted: `(swl bump promotes them)` for a bump stopped
before its promotion, `not promoted (swl promote …)` for others (both the
owner's). A workspace's status then names the running swl and the one its
wrappers exec; when they differ, a warning says to rerun `swl env`.

## `swl ls [--no-fetch]`, `swl ls --local`

All work in progress, from anywhere:
- a line per workspace below `workspaces/`: the stage, waits and next step
  of its least advanced row, then its open MRs; `removable` marks one that
  `swl ws prune` would remove (all landed, nothing local);
- consumers whose locked experiment of common is behind their locked
  common;
- consumers whose base locks common behind its promotion branch
  (`swan-lake-current`): promoted, not bumped yet (`swl bump`, the
  owner's);
- the forge's open MRs that no workspace holds, grouped by ticket, each
  group with the `swl start --from <consumer>#<MR>` that joins it (the
  same as `swl start <consumer>#<MR>`).

It fetches every source and asks the forge, reading the workspaces side by
side (the output is the same as one after another); `--no-fetch` reads
only the local workspaces and refs. A forge that cannot be reached makes
its rows `unknown`, every line still printed, and a last line on stderr
says to try `swl ls --no-fetch`. Exit 0, also with `unknown` lines.

`swl ls --local` (`-l`) is the quickest: local git only, no forge, no
fetch, no stage. A line per workspace with each checkout's repo and branch
(or `(detached)`), `+N` for its commits on no branch of its remote, and
`dirty` for uncommitted changes:

```
  SL-0060-foo  swan-lake sl-0060-foo +1 dirty  swan-lake-common sl-0060-foo +2
```

Use `swl ls` (or `swl status`) for where a change stands.

Output without colour (a pipe) ends each MR line with its URL.
