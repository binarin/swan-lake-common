# Workspaces

A workspace is one change: a directory below the umbrella's `workspaces/`,
named after the ticket (`SL-0123-short-name`), holding one git worktree
per repo, each on the branch `sl-0123-short-name`. `swl start` makes it
(`swl agent-hooks show-document start`).

## Layout

```
SL-0123-short-name/
  swan-lake/                consumer: a flake, no @ in its name
  nixos-config/             another consumer
  swan-lake-common@common/  shared checkout: <repo>@<input>
  zwanenzang@zwanenzang/    nested: common/zwanenzang, through common
  .swl/bin/                 the nix, nh and deploy wrappers
```

- Every direct subdirectory with a `flake.nix` is a checkout. Each
  consumer builds against the shared checkouts: `swl env` writes its
  `.envrc.local` with an `--override-input` per overridden input, and the
  wrappers in `.swl/bin` add the same overrides to `nix`, `nh` and
  `deploy` (`swl agent-hooks show-document testing`).
- Only a `<repo>@<input>` checkout overrides anything: the input of that
  name that a consumer's `flake.lock` locks to that repo. So beside a
  consumer, common is `swan-lake-common@common`, never `swan-lake-common`.
  `start` and `ws add` refuse a misnamed checkout; `env` and `status` warn
  of one with the fix.
- Nested inputs override through their parent's checkout: to work on
  zwanenzang for a consumer, check out `swan-lake-common@common` too.
- To work on common alone, start it as the only consumer:
  `swl start SL-0123-x swan-lake-common`.

## Selecting a workspace

`status`, `publish`, `env`, `refresh`, `ws add` and `ws remove` act on the
enclosing workspace when run anywhere inside it, a checkout included.
From elsewhere, pass `--workspace <name|ticket|path>`; `status`, `env`,
`refresh` and `ws remove` also take it as their argument. A name is looked
up below `workspaces/`, ignoring case and leading zeros: `sl-123` finds
`SL-0123-short-name`. Several matches are an error listing them. For
`status` and `land` (and `start`), an argument `<consumer>#<MR>`, e.g.
`swan-lake#12`, is a published consumer MR, as with `--from`, never a
workspace. A script that starts or joins a workspace should capture its
actual root with `swl start --print-workspace`, not construct it from
one of these selectors (`swl agent-hooks show-document start`).

## Commands

- `swl ws add <consumer>` or `swl ws add <repo>@<input>` adds a checkout,
  fetching first, on the workspace's branch (the one its checkouts are
  on, else `sl-0123-short-name`; also with `--workspace` from elsewhere):
  the local branch, else one tracking the remote's, else a new one at the
  base. `--branch <branch>` picks another branch the same way;
  `--detached` leaves the checkout detached at the base, for one that is
  only built against. Then it runs `swl env`. It refuses a branch checked
  out in another worktree, naming that worktree and the command that
  frees it. A second checkout of the same repo (two `<repo>@<input>` of
  one repo) meets that refusal: add it with `--detached`, or with
  `--branch <other>`, as the refusal says.
- `swl env` rewrites each consumer's `.envrc.local` and the wrappers.
  Rerun it after adding or removing a checkout by hand, or when a
  checkout's `flake.lock` changes. It refuses to replace a `.envrc.local`
  it did not write, unless `--force`.
- `swl ws remove [<workspace>] [--force] [--no-fetch]` drops a workspace
  that is abandoned or to be joined afresh: each checkout's worktree, its
  branch when the branch's commits are pushed (or merged rebased), then
  the directory. Never `rm -rf` a workspace: the sources keep the
  worktrees registered and the branches.
- `swl ws prune [--dry-run]` removes every workspace whose checkouts hold
  nothing that is not in their bases (`removable` in `swl ls`). It covers
  all workspaces, not only yours.
- `swl ws clone [<repo>...]` makes missing sources and views from
  `repos.toml`, and repairs a source's fetch refspec, git config and
  `master`'s upstream (for `git pull` in a view).
  `start`, `ws add` and `bump` refuse a source set up wrong, naming it as
  the fix.

## What `ws remove` does and says

- It checks every checkout first. One with uncommitted or untracked files,
  or commits on no remote branch, is listed (`keeping <checkout>: ...`);
  then nothing is removed and it exits 2. Commit and push (or publish),
  or pass `--force` to remove it anyway.
- With `--force`, a branch whose commits are on no remote branch is kept
  in the source and said so: `kept the branch <branch> of <repo>, which
  has commits on no remote branch`, with the `git branch -D` that drops
  it. That is a warning, not a failure.
- It exits 0 when it removed the workspace, warnings or not; the last line
  of the workspace's section is `removed <dir>` (or `kept <dir>, which has
  other files`). It exits 2 when it removed nothing, or stopped at a
  checkout (`stopped at <checkout>`: what is not said removed is kept).
- Run from inside the workspace, it ends by saying to `cd` out of it.
- Ignored files (build outputs) do not keep a checkout; they are deleted
  and listed.
