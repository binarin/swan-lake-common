# swl

Cross-repo workspaces for Swan Lake. `swl` puts the checkouts of one change
side by side, points the consumers' flake inputs at them with
`--override-input … git+file://…`, and wraps `nix`, `nh` and `deploy` so that
builds and deploys from the dev shell use the same overrides.

The consumers (swan-lake, nixos-config, beaking-cove) declare
swan-lake-common as their input `common`, at its `master`. zwanenzang is an
input of common.

## How a change lands

Changes land by the merge button of the forge. swl prepares the MRs so that
each one merges unchanged:

1. `swl start SL-0060-foo swan-lake swan-lake-common@common` makes the
   workspace. Edit and commit in its checkouts; builds in `swan-lake` use the
   workspace's common.
2. `swl publish swan-lake` opens common's MR, commits swan-lake's
   `flake.lock` with `common` at the head of that MR, and opens swan-lake's
   MR, which depends on common's.
3. CI builds swan-lake's MR with that commit of common, taken from the forge.
   Its landing check stays red until common's `master` has the commit.
4. The owner merges common's MR. Common takes no squash or rebase merges, so
   its `master` then has the very commit that swan-lake locks, and the landing
   check of swan-lake's MR runs again by itself.
5. The owner merges swan-lake's MR.

Each push to common's `master` also refreshes one MR per consumer, "update
common", which moves that consumer to it. Nothing waits for it; when it is
red, the consumer does not work with common's `master` yet. A running
[experiment](#experiments) gets the same push merged into its branch, and has
an MR of its own, "update common-next".

A change of one repo is one MR. A change of zwanenzang lands first. Each push
to its `master` refreshes one MR of common, "update zwanenzang", in the same
way. `swl bump` moves all of common's inputs, zwanenzang included.

`swl status` says where a change stands and who has the next step, `swl ls`
the same for all work in progress. `swl experiment` tries new versions of
common's inputs on some machines, on a branch of common; `swl fork` moves the
branches of the owner's GitHub forks that common's inputs point at.

## Commands

`swl <command> -h` lists the arguments and flags.

```sh
# Workspaces
swl start SL-0060-foo swan-lake swan-lake-common@common   # a workspace for one change
swl start swan-lake#12                    # join a published consumer MR (or --from swan-lake#12)
swl ws add swan-lake-common@common        # another checkout, on the workspace's branch
swl ws add swan-lake --detached           # one that is only built against, at its base
swl ws remove [sl-60] [--force]           # drop a workspace: worktrees, pushed branches, the directory
swl ws prune [--dry-run]                  # drop every landed workspace with nothing local in it
swl ws clone [REPO...]                    # the missing sources and views, made from the config
swl env                                   # .envrc.local per consumer, and the wrappers
swl views                                 # the umbrella's master checkouts fast-forwarded
swl cd [sl-60 [swan-lake]]                # the shell to a workspace or checkout; fzf picks without arguments

# Changes
swl publish swan-lake                     # push, open the MRs, lock common's MR
swl status [sl-60|swan-lake#12] [--follow]   # where a change stands, and the next step
swl ls [--local] [--follow]               # every workspace, and the open MRs in none
swl bump [--dry-run]                      # common's inputs forward, as one MR of common

# Experiments and forks
swl experiment start swan-lake [<machine>...] [--input common-next-<label>]   # run the workspace's common branch in an idle slot
swl experiment opt-in|opt-out swan-lake <machine>...   # machines onto a running experiment, or back
swl experiment abandon [<experiment>]     # give it up: slots idle again, branches cleaned up
swl fork set <fork> <branch> <upstream-ref>[@rev]   # a fork branch created or fast-forwarded
swl fork set --auto [<fork>...] [--apply] # the fork branches that common declares
swl fork promote <common-rev>             # an experiment's swan-lake-next/<X> branches as swan-lake-current/<X>
swl fork cleanup <fork>:<branch>...       # branches that no base lock references deleted

# CI
swl check                                 # the gate of flake.lock, on MRs and on master
swl ci env                                # the job's nix, with the MR's common from the forge
swl ci snapshot                           # the commits for that, once for all jobs
swl ci landing-check                      # common's master has the commit that the MR moves common to
swl ci lock-check                         # flake.lock's entry of common is what its commit gives
swl ci link                               # the MR depends on the common MR that it locks
swl ci override --by <user>...            # the label override-checks: an MR's failed required checks pass
swl ci rerun-landing swan-lake            # on common's master: the landing checks that waited for it
swl ci start-updates swan-lake            # in an upstream's CI: start the named repos' update MRs
swl ci update-common                      # in a consumer: its "update common" and "update common-next" MRs, refreshed
swl ci merge-experiments                  # on common's master: merge it into the experiment/* branches
swl ci update-zwanenzang                  # in common: its "update zwanenzang" MR, refreshed
swl ci log swan-lake#12 [JOB] [--full]    # why CI failed, from anywhere

# Plumbing
swl hook zsh|bash                         # the shell function swl, which cds: eval "$(swl hook zsh)"
swl shim nix --workspace <ws> -- ARGS…    # what the wrappers run
swl agent-hooks show-document overview    # the agents' guide; init: the paragraph for AGENTS.md
swl merge-driver version %O %A %B         # git's merge driver for tools/swl/version.nix
```

### Selecting a workspace

`status`, `publish`, `env`, `ws add` and `ws remove` act on the enclosing
workspace when run anywhere inside it, a checkout included. From elsewhere
they take `--workspace NAME|TICKET|PATH`; `status`, `env` and `ws remove`
take the same as their argument.

Names are looked up directly below the config's `workspaces` directory,
case-insensitively and ignoring leading zeros in ticket numbers: `sl-88`
finds `SL-0088-swl-version`, as does `sl-88-SWL-VERSION`. A ticket alone
matches any suffix, not a numeric prefix (`sl-8` does not match `sl-88`).
Several matches are an error that lists them. Absolute paths, `~/…`, `./…`
and paths with a `/` are paths; a bare name that matches no workspace may
still be a relative directory.

For `start` and `status`, an argument `CONSUMER#MR` (`swan-lake#12`) is a
published consumer MR, as with `--from`, and never a workspace. `start`
refuses a name or `--branch` with a `#`.

In a directory that was removed, every command but the shims, `hook`, `cd`
and `agent-hooks` refuses at once (exit 2) and says to `cd` out of it.

### Exit status

0 is done, 2 an error or a refusal. The checks and commands for CI exit 1
when a check fails or something is left undone, and so do the wrappers when
they refuse a call. The commands that go step by step
(`experiment`, `fork`) and `--follow` also use 3 (the next step waits for the
owner), 4 (for anyone) and 5 (for nobody: CI, a mirror, the forge; rerun
later). A dry run exits 0.

### Colour and links

The global `--color auto|always|never` colours the output. `auto`, the
default, colours a terminal only, never with `NO_COLOR` set, and always with
`CLICOLOR_FORCE` set (and no `NO_COLOR`). What waits for the owner is
magenta, for anyone yellow, for nobody cyan, done green. Without colour the
text is the same, without escape codes.

With colour on both stdout and stderr, every MR reference `<repo>#<N>` is a
terminal hyperlink (OSC 8) to the MR's page. Without colour the plain URL is
printed instead: at the end of a listing line about the MR, or after the
first mention of the MR in any other message.

A workspace that a message is about is linked too, with colour: its name to
`file://<hostname><root>#cd`, and a ` [tab]` after it to the same with
`#tab`. A terminal that handles these links (herdr-app, with the `swl-links`
mod of `modules/herdr-app`; its `link.js` documents the format) changes the
clicked shell into the workspace, or opens a new tab there. Another terminal
opens the directory.

### Progress output

The commands that act print a tree as they go: a section per repo, MR or
workspace, headed `swl <cmd>: <name>`, its steps below it.

```
swl bump: common
├─ up to date: disko, emacs-overlay, flake-parts, home-manager, nixpkgs, sops-nix
├─ zwanenzang 11a574392516 -> e40d4498c7c3 (the default branch)
├─ pushed swl-bump (8ab4ff130b05)
└─ opened MR swan-lake-common#201 (https://…/swan-lake-common/pulls/201): swl: bump zwanenzang
```

- `├─ ` is a step, `│  ` a detail of the step above it.
- `└─ ` is the section's final outcome: its result, what it waits for
  (`waits for the owner|anyone|nobody: …`), or what a dry run would do next.
- `╵` closes a section that has no final outcome of its own.

Lines are printed as the steps happen, also into a pipe. Errors and
`warning:` lines go to stderr, prefixed `swl <cmd>:`.

## Workspaces

```
<ws>/
  swan-lake/                 consumer checkout: a flake whose directory name has no @
  nixos-config/              another consumer
  swan-lake-common@common/   shared checkout <repo>@<input>
  zwanenzang@zwanenzang/     <input> is the input name in the flake that consumes it directly
  .swl/bin/{nix,nh,deploy}   generated wrappers
  .swl/gcroots/swl           GC root of the swl the wrappers exec
```

Every direct subdirectory with a `flake.nix` is a checkout; dot directories
are skipped. Each input name can be overridden by only one checkout per
workspace.

Only a shared checkout overrides anything (see [Overrides](#overrides)); the
name decides. So a checkout is misnamed, and overrides nothing it is meant
to, when:

- it has no `@` (a consumer by name), and another checkout's `flake.lock` has
  its repo as a root input, not a `follows`, that no shared checkout
  overrides: `swan-lake-common/` beside a `nixos-config/` that locks it as
  `common`;
- it is a shared checkout `<repo>@<input>` and no other checkout's
  `flake.lock` has a root input `<input>` locked to `<repo>` (a typo such as
  `@comon`). Judged only once the workspace has a consumer.

`start` and `ws add` refuse such a layout, naming the checkout to give; `env`
and `status` warn of one made by hand, with the `git worktree move` that
fixes it. swl never renames a checkout itself. To work on common alone, start
it as the only consumer: `swl start X swan-lake-common`.

### `swl start NAME CHECKOUT...`

Makes `<workspaces>/NAME` (or `--workspace DIR`) with each checkout, at least
one of them a consumer, on the branch `--branch B` (default `NAME`
lower-cased), as `ws add` does. The sources are fetched once (`--no-fetch`
skips that). Then `env`, and `direnv allow` for each consumer with an
`.envrc`. It ends with the checkouts and a `cd` hint; the shell function (see
[`swl hook`](#swl-hook-and-swl-cd)) changes to the first consumer.
`--print-workspace` prints the workspace's absolute root alone on stdout, for
scripts.

It is rerunnable: existing checkouts are kept as they are, one on another
branch is reported, and missing ones are added. Refused, before anything is
added: a name that differs from an existing workspace's only in case or
zero-padding, a directory that is not a worktree of the repo's configured
source, a misnamed checkout, and a branch checked out in another worktree.

### `swl start CONSUMER#MR`

Joins a published change, for example on another machine. It finds the branch
at `refs/pull/MR/head` with git (an AGit MR's topic from the forge), and makes
`<workspaces>/<branch>`, or reuses the workspace of that name:

- the consumer on its branch, tracking the remote's;
- `swan-lake-common@common` on the branch of the open common MR that the
  consumer's MR depends on, or else of the open one with the same branch
  name. Once common's MR has merged, the consumer is joined alone.

An AGit MR's checkout goes on a local branch named after its topic, without
an upstream; `publish` pushes to the MR again. A merged MR, whose branch is
gone, is refused, and so is a head that several branches share.

A rerun moves a clean checkout without commits of its own to the MR's current
head: a fast-forward, or a reset when the MR was force-pushed. One that is
dirty, holds commits of its own or is on another branch stops the run,
nothing changed, with how to keep or drop them.

**A running experiment.** `swl start swan-lake-common#<MR>` of an
experiment's MR (see [Experiments](#experiments)) gives each consumer whose
base locks it, on the workspace's branch, and one `swan-lake-common@<input>`
checkout on the experiment's branch, so that the consumers' machines build
against it. The workspace is for building and inspecting: fixes go to master.

### `swl ws add NAME`

Runs `git worktree add` in the repo's configured source, after fetching the
remote that its `base` names (`--no-fetch` skips that), and then `env`
(`--no-env` skips that).

- The branch is `--branch B`, else the one that the workspace's checkouts are
  on, else the directory's name lower-cased. An existing local B is checked
  out, fast-forwarded when it is behind `<remote>/B`; else B is created at
  `<remote>/B`, tracking it; else at the base. `--detached` leaves the
  checkout detached at the base instead.
- A checkout whose branch is behind its base is added with a warning.
- A local B that diverged from `<remote>/B` (left at its old head when the MR
  was force-pushed) is reset to it only when none of its commits would be
  lost: each is on a remote branch, or the same patch as one on
  `<remote>/B`, or in the commit recorded for B (see [Where a checkout came
  from](#where-a-checkout-came-from)). Otherwise it is refused, naming the
  commits and how to keep or drop them.
- A branch checked out in another worktree is refused, naming that worktree,
  its state and the command that frees the branch.
- A worktree registration that stands in the way and whose directory is gone
  is dropped first. Commits of a detached one that were pushed nowhere are
  kept on the branch `swl-kept/<workspace>-<checkout>`.

### `swl ws remove [WORKSPACE]`

Drops a workspace that is abandoned, or that is to be joined afresh. Use it
rather than `rm -rf`, which leaves the worktrees registered in the sources,
and the local branches.

It fetches, and checks every checkout before it removes any. Each must be a
linked worktree of its repo's configured source, not locked. A checkout with
uncommitted or untracked files, or with commits pushed nowhere, is listed
with why, and then nothing is removed. A commit is pushed when it is:

- on a branch of the base remote that this run fetched;
- the same patch as one on the checkout's remote branch;
- in the remote commit recorded for the checkout's branch;
- on a branch that merged rebased: its MR merged, its branch is gone from the
  remote, and the base has the same patch of each of its commits.

Ignored files do not keep a checkout: they are deleted, and named. Then each
checkout's worktree is removed, and its branch when all its commits are
pushed. A checkout that changed after it was checked is kept and stops the
run. Last the directory goes, unless it has other files.

`--force` removes dirty and unpushed checkouts too. A branch with commits
pushed nowhere is still kept in the source, with the `git branch -D` that
drops it, and so are a detached checkout's, on
`swl-kept/<workspace>-<checkout>`. `--no-fetch` judges by the refs the source
has, and does not ask the forge.

### `swl ws prune`

Removes every workspace that holds nothing which is not in its bases, and
says of each other one why it is kept. `swl ls` marks the same workspaces
`removable`. A workspace goes when each of its checkouts:

- is a linked worktree of its repo's configured source, not locked, and not
  reached through a symbolic link;
- has no changes and no untracked files. Ignored files are deleted, and
  named, but an ignored directory with a git repository keeps the checkout;
- has landed: its HEAD is in its base and its branch is in the base or gone
  on the remote; or the branch merged rebased, as for `ws remove`; or it is
  at a remote commit recorded for its branch, whose MR merged.

A forge that cannot be asked keeps a workspace whose HEAD is not in its base.
A checkout is judged once more right before it is removed, and a branch is
deleted only at the commit that was judged. A directory with other files is
kept.

Last, worktrees of a workspace that was moved are reattached, and
registrations whose directories are gone are dropped, as by `ws add`.
`--dry-run` removes nothing.

### `swl ws clone [REPO...]`

Sets up the sources and views of the named repos of the [config](#config), or
of all of them: a new machine needs only `repos.toml`. For each repo:

- a missing source is cloned from `remote_url`, bare, with `master` as its
  only local branch;
- the source gets the fetch refspec `+refs/heads/*:refs/remotes/origin/*`,
  `origin/HEAD`, the repo's `git_config`, and an upstream for `master`;
- a missing `view` is made as a worktree of the source on `master`.

What is set up already is left alone, so a second run changes nothing.
`start`, `ws add` and `bump` check the sources they use, and refuse one that
`ws clone` would change.

### `swl env`

Writes each consumer's `.envrc.local` and the wrappers (see [Generated
files](#generated-files)), and prints the overrides. Files whose content is
the same are not touched, so that direnv does not reload. A `.envrc.local`
that swl did not write is replaced only with `--force`. Rerun it after adding
or removing a checkout by hand, or when a checkout's `flake.lock` changes.

### `swl views`

Fast-forwards the views, the read-only checkouts on `master` that the
config's `view` keys name, to their bases. Run it after a merge. A view on
another branch, with uncommitted changes or with commits of its own is
skipped with a warning. `swl experiment abandon` runs it at its end. It also sets swl's merge driver (see
[Version](#version)) in the git config of each repo's source.

### `swl hook` and `swl cd`

`eval "$(swl hook zsh)"` (or `bash`) in the shell's rc file defines the
function `swl`, which runs `command swl` and changes directory when the
command asks for it; `homeModules.swl` adds that line. The commands ask
through the file that `$SWL_CD_FILE` names, writing one absolute path to it
on success: `start` the first consumer's checkout, `cd` the directory it
selected, and `ws remove` and `ws prune`, when they removed the workspace
that held the current directory, the workspaces directory.

`cd [<workspace> [<checkout>]]` selects a workspace, or one of its checkouts
by name or unique prefix. Without arguments fzf picks; a cancelled pick exits
130. Without the function it prints the path, for `cd "$(command swl cd)"`.

### Where a checkout came from

swl records in the source which remote commit a branch came from, in the
config key `branch.<branch>.swlRemote`: when it creates, fast-forwards or
resets a branch to a remote one, after each push it makes, and after the
fetch of `start`, `ws remove` and `ws prune` for a branch that its remote
branch contains. So a branch whose MR was rebased and force-pushed from
elsewhere is not taken for work pushed nowhere, although neither its commits
nor their patches are on the remote any more.

A commit counts as pushed when the recorded one contains it. Commits on top
of the recorded one are the checkout's own, and are held:

```sh
git -C <checkout> rebase --onto <remote>/<branch> <recorded> <branch>   # keep them on the MR head
swl publish <consumer>
swl ws remove --force; git -C <source> branch -D <branch>              # or drop them
```

A branch without a record that holds superseded commits is held or refused.
Check that it has nothing of your own, then drop it:

```sh
git -C <source> log --oneline <branch> --not --remotes=<remote>   # its commits on no remote branch
git -C <source> branch -D <branch>                                # once no worktree has it checked out
```

## Publishing

### `swl publish <consumer>`

In a workspace, for the consumer checkout `<consumer>`:

1. Each shared checkout that overrides one of the consumer's inputs, and
   whose HEAD differs from the rev that the consumer locks, is pushed to
   `origin`, and its MR into the base is found or opened. One whose HEAD is
   in its base already is skipped: that is a move of the lock, not an MR, and
   the `lock-entry write` command for it is printed.
2. The consumer's `flake.lock` is committed with `common` at the head of
   common's MR (`flake.lock: common at <rev>`).
3. The consumer's branch is pushed, and its MR found or opened, with the MRs
   it depends on in its body.
4. The consumer's MR is made to depend on common's. When the login may not do
   that, it says so, and CI's `swl ci link` does it.

Rerun it after new commits: it pushes what is new and moves the lock to
common's new head. Common alone is published with `swl publish
swan-lake-common`.

MRs are opened ready to merge. A new MR is titled by its first commit's
subject, its body lists the commits, and both name the ticket ID of the
branch (`sl-0123-x`: `SL-123: <subject>`, `Ticket: SL-123`), unless the repo's
[config](#config) has `ticket_ids = false`. The title and
body of an existing MR are left as they are.

**zwanenzang.** With a `zwanenzang@zwanenzang` checkout, its MR is opened
too, and common's lock stays as it is: common moves to the change once it has
merged, by the "update zwanenzang" MR.

Everything is checked before anything is pushed. Refused are:

- a detached HEAD, the base branch itself, and uncommitted changes to tracked
  files;
- a remote branch that HEAD does not contain: `publish` never force-pushes,
  so fetch, and rebase or merge;
- a common checkout without the commit that the consumer's base locks, or a
  consumer that declares `common` elsewhere than at common's `master`;
- a branch whose MR merged without these commits: put new work on a new
  branch;
- a branch whose open MR merges into another branch (a stacked MR): retarget
  it by hand once its parent has merged;
- a checkout of common with local work on an experiment's branch, or on a
  branch made from one: fixes go to master;
- a repo with a file `swl.toml`.

It needs fj's login (see [Forge access](#forge-access)).

#### Without write access: AGit

A user who may not push branches (a bot's read-only account) publishes
through Forgejo's AGit flow. When the forge refuses the push of a branch,
HEAD is pushed to `refs/for/<base>/<branch>`, with the title and body as push
options, and the forge opens the MR. Its head is its pull ref alone, and its
topic is the branch.

A branch that is not on `origin` and has an open AGit MR with that topic is
published to that MR's pull ref, by fast-forward. Forgejo takes that push
from the MR's author, or from a user with write access. swl records the
pushed head, so that `ws remove`, `ws prune` and `ls --local` count those
commits as pushed.

## Status

`swl status [WORKSPACE]` shows a workspace's change, `swl status
CONSUMER#MR` a published one without a workspace. A tree per consumer has a
row per checkout or MR, with its stage, who it waits for and the next step:

```
swan-lake                              CI green  waits: owner  next: wait for swan-lake-common#24 (merge swan-lake-common#24)
│  HEAD 1c0ffee  sl-0060-foo  clean
│  flake.lock: common at 72f1eec824d6, swan-lake-common#24
│  swan-lake#31: open, sl-0060-foo at 1c0ffee00000, CI green  https://…/swan-lake/pulls/31
└─ common: swan-lake-common@common     CI green  waits: owner  next: merge swan-lake-common#24
      input common  HEAD 72f1eec  sl-0060-foo  clean
      swan-lake: common locked 72f1eec, ahead 0, behind 0
      swan-lake-common#24: open, sl-0060-foo at 72f1eec824d6, CI green  https://…/swan-lake-common/pulls/24
```

`waits` is `owner` (merging), `anyone` (whoever works on the change) or
`nobody` (CI, a mirror, or nothing is left to do).

| stage | meaning | next |
|---|---|---|
| `local` | the branch is not on the remote, or the checkout is detached with changes | `swl publish` (after the `git switch` that it names) |
| `needs publish` | unpushed commits, a changed shared checkout that the consumer does not lock, or a closed MR; also a branch that diverged from its remote one, or is behind it | `swl publish`, after a merge or rebase when it says so |
| `MR force-pushed elsewhere` | `behind` or `superseded`: the remote branch moved on, and HEAD has no commits of its own (see [Where a checkout came from](#where-a-checkout-came-from)) | the `git` command it names |
| `pushed` | pushed, and there is no MR yet, or it cannot be read | `swl publish`, or look at the forge |
| `MR open (draft)` | a `WIP:` title or a draft | mark it ready |
| `DO NOT LAND` | the title of the MR, or of the common MR it waits for, says so | remove the marker |
| `CI pending`, `CI failing`, `CI green` | the combined commit status of the MR's head | wait; fix it; the owner merges |
| `merged` | the branch's MR merged without HEAD's commits | remove the workspace, or put new work on a new branch |
| `landed` | merged, or its commits are in the base | `swl ws remove`, `swl ws prune` |
| `obsolete` | the base has the change already: merging the MR changes nothing | close it |
| `MR stacked onto <branch>` | its MR merges into another branch than the base | merge the parent, then retarget by hand |
| `experiment (<input> of <consumer>)` | common's MR or checkout of an [experiment](#experiments) | the owner's; with local work, fix it on master instead |
| `no MR needed`, `no change`, `not a change` | nothing here to land | |
| `unknown (<reason>)` | the forge or a ref cannot be read | |

- **A consumer waits for its common MR**: while that is open, the consumer's
  next step is `wait for swan-lake-common#24 (…)`. Its landing check, a CI
  job with `landing` in its name, fails until then. When only that job fails,
  the stage is not `CI failing`; once common's MR has merged, the next step is
  to rerun the job, which common's CI does by itself.
- **CI that fails on the base's account**: when every failing job of an MR is
  a CI matrix entry whose derivation is the same at the merge base, the step
  is to merge the base once it is fixed there. `status` evaluates the entries
  for this; `ls` and `--follow` do not.

The detail lines are facts: HEAD and whether the checkout is clean (tracked
files only), the rev that each consumer locks and how far HEAD is ahead of it
and behind, how far the branch is behind its base and whether the base moved
`flake.lock` since, a locked experiment that is behind the locked common, and
the MR with its CI. A misnamed checkout is noted, with the fix on stderr.
Last come the running swl and the one that the wrappers run; when that one is
older, rerun `swl env`.

`status` fetches each checkout's remote first. `--no-fetch` uses the refs
already known, and does not look up the consumers' MRs. What cannot be read
makes its row `unknown`, never an error. A host that cannot be reached is not
asked again in the run.

## Ls

`swl ls` shows all work in progress, from anywhere:

```
workspaces in /home/binarin/personal-workspace/swan-lake-umbrella/workspaces:
  SL-0060-foo                     CI green  waits: owner   next: wait for swan-lake-common#24 (merge swan-lake-common#24)
    swan-lake#31         open  sl-0060-foo  foo: use it  https://…/swan-lake/pulls/31
    swan-lake-common#24  open  sl-0060-foo  foo  waits: owner  https://…/swan-lake-common/pulls/24
  SL-0088-swl-version  removable  landed    waits: nobody  next: -
  SL-0094-swl-ls                  local     waits: anyone  next: swl publish swan-lake

experiments behind common, at the consumers' bases:
  swan-lake origin/master: common-next locked f1e12d5 is behind common locked 8327d67 by 3

open on the forge, in no workspace:
  SL-0042
    swan-lake#5         open (draft)  sl-0042-a  WIP: a  https://…/swan-lake/pulls/5
    swan-lake-common#7  open          sl-0042-a  a  https://…/swan-lake-common/pulls/7
    swl start --from swan-lake#5
```

- A workspace's line has the stage, waits and next step of its least advanced
  row, and names the other rows that have a next step at another stage. Its
  open MRs follow; those that wait for the owner are marked. `removable`
  marks what `swl ws prune` would remove.
- The second part lists the consumers whose base locks an experiment that
  lacks commits of their locked common.
- The third lists the open MRs of every configured repo that no workspace
  holds, grouped by the ticket ID in their branch, else by branch, each group
  with the command that joins it. A workspace holds an MR when a checkout is
  on its branch, or when it is on the workspace's branch in one of its
  consumer repos.

On a terminal the titles wrap at its width, or at `--width N`. `--no-fetch`
shows the workspaces and experiments from the refs already known, without
the forge. A forge that cannot be reached leaves its rows `unknown`.

`swl ls --local` (`-l`) is quickest, from local git only: each workspace's
checkouts with their branch, `+N` for commits on no remote branch, and
`dirty`:

```
  SL-0060-foo     swan-lake sl-0060-foo +1 dirty  swan-lake-common sl-0060-foo +2
  SL-0094-swl-ls  swan-lake (detached)
```

### Following: `status --follow`, `ls --follow`

With `--follow` (`-f`) both read again every `--interval` seconds and show
what changed as CI, the mirror and the forge move. They act on nothing. On a
terminal they redraw until Ctrl-C, `--timeout` seconds, or, with
`--until-settled`, until no row waits for nobody. Without a terminal
`--until-settled` is implied, with a deadline of 3600 seconds unless
`--timeout`, and they print a line per change.

A look that fails is tried again; a first look that fails, three failures in
a row, or one at the deadline end the run with exit 2. A followed workspace
that is gone ends `status --follow` with 0.

A run that stops by itself exits with the most actionable of its rows: 0
when nothing waits, 3 when one waits for the owner, else 4 for anyone, else 5
when the deadline came while a row waited for nobody.

## CI

A consumer's CI runs these. The job gets swl from the forge, at the commit of
common that the checkout locks when that is in common's `master`, else at
`master`. For `swl ci link`, `swl ci override`, `swl ci update-common`,
`swl ci update-zwanenzang` and `swl ci merge-experiments`, whose jobs have a
token, it is always `ref=master`. `--refresh` makes nix ask the forge for the
branch each time; otherwise it reuses an answer for up to an hour.

```sh
forge=https://forgejo.lynx-lizard.ts.net
common=binarin/swan-lake-common
rev=$(jq -r '.nodes[.nodes[.root].inputs.common].locked.rev' flake.lock)
at='ref=master'
if [ "$(curl -fsS "$forge/api/v1/repos/$common/compare/master...$rev" | jq .total_commits)" = 0 ]; then
  at="rev=$rev"
fi
nix run --refresh --no-write-lock-file "git+$forge/$common?$at&shallow=1#swl" -- ci env
```

### `swl check [DIR] [--event mr|master] [--base REV]`

The gate of `flake.lock`, for every repo, common and zwanenzang included. The
event comes from the CI environment, or from `--event`.

On an MR, `flake.lock` is compared with the one merge base of HEAD and the
target branch (`--base`, else `origin/$GITHUB_BASE_REF`, fetched). Unchanged
is fine. Of a changed one, each root input must be one of:

- **a forward move**: the same source, and a new rev that descends from the
  old one and is in the branch that `flake.nix` declares;
- **an experiment's retarget**: `common-next` or `common-next-<label>`, whose
  declaration changed with it, at a branch or rev of swan-lake-common, or
  following `common` (the idle slot). One with a label may also be added or
  removed;
- **an experiment's fork**: an input moved from `swan-lake-current[/<X>]` to
  `swan-lake-next[/<X>]` of the same fork, with its declaration, at a rev in
  that branch;
- **a consumer's `common`**, moved to any commit: `swl ci landing-check` and
  `swl ci lock-check` judge that commit.

Besides, no other root input is added or removed, nothing else in the lock
differs, and what lies below a moved input is exactly what nix locks there: a
relock from the old lock must give the same file. Ancestry is asked of
GitHub's compare API, with a GitHub token when there is one, else of git.
Inputs that are neither on GitHub nor `https://` git sources cannot be moved
by an MR.

On an MR and on master, the pins of a consumer must hold: `common` declared
exactly at common's `master` and locked there, each experiment input at a URL
of swan-lake-common that its lock matches, or following `common`. On master,
no root input declares a `swan-lake-next…` fork branch. A repo with a file
`swl.toml` is refused.

It guards against mistakes, not against a hostile author: the MR's own
workflow runs it.

### `swl ci env [DIR] [--snapshot FILE|-]`, `swl ci snapshot [DIR]`

GitHub, where the consumers declare common, has no commit of an open MR. So
`ci env` puts a `nix` wrapper on `$GITHUB_PATH` (and a `determinate-nix` one
where the job has it) that overrides `common`, and its zwanenzang, with
commits from the forge:

- on an MR that moves `common`, the locked commit merged into common's
  current `master`, as both will be once merged; the newer of the two when
  one contains the other; on a conflict the locked commit alone, said so;
- otherwise the locked commit.

The input of a running experiment comes from the forge too, at the commits
that the lock has for it. The wrapper applies to the checked-out flake only,
adds `--no-write-lock-file`, and refuses the commands that write a lock.

`swl ci snapshot` reads the commits once and prints them as one JSON line,
which the other jobs of the workflow pass to `ci env --snapshot`, so that all
build the same. Pass it through the step's environment, not into shell code:

```json
{"version":2,"checkout":"<HEAD>","locked":"<commit>","tested":"<commit>","master":"<commit>","zwanenzang":"<commit>"}
```

`tested` is what the jobs build. `master` is there only when `tested` is a
merge commit, which each job makes again from `master` and `locked`, with a
fixed identity and dates. `SWL_COMMON` in `$GITHUB_ENV` is the flake of
`tested`, for later steps that run common's tools:

```sh
nix run --no-write-lock-file "$SWL_COMMON#ci-matrix-gate" -- "$PR_HEAD_SHA"
```

### `swl ci landing-check [DIR] [--base REV]`

When the MR moves `common`: common's `master` on the forge has the new
commit, and that one contains the commit locked at the merge base with the
consumer's `master`, whatever branch the MR targets. It fails until common's
MR has merged, so it has a job of its own that nothing needs, with `landing`
in its name.

### `swl ci lock-check [DIR]`

The entry of `common` in `flake.lock` is the one that its commit on the forge
gives (`lock-entry check`). For MRs and for master.

### `swl ci link [<repo>#<MR>]`

For a `pull_request_target` job. It makes the MR depend on the open common MR
that has the locked commit (of several, the one with the fewest commits after
it). An MR that targets a branch other than `master` also depends on that
branch's open MR, and so merges after it. If that branch has no open MR, the
command exits 1: retarget the MR to `master`. It needs `SWL_FORGE_TOKEN`,
whose user may write to the consumer's repo (scopes `write:issue`,
`read:repository`), and no checkout: it reads the MR's `flake.lock` through
the API, as data.

### `swl ci override --by <user> [--by <user>]...`

For a `pull_request_target` job on `labeled`. When one of the users that
`--by` names adds the label `override-checks` to an MR, its failed required
checks get the status `success`, "overridden by" that user, and the MR can
merge. The label has to exist in the repo.

- The required checks are those of the branch that the MR targets. A pattern
  there passes only when every check that it matches does, so each failed one
  is overridden under its own name.
- Checks that are pending or not reported yet stay as they are.
- It holds only for the commit that the MR had when the label was added. If
  the MR has moved on by the time the job runs, the override is refused.
- Conflicts, drafts and open dependencies still block the MR.

A comment says what was overridden, or why nothing was, and the label is
removed in either case, so that it can be added again. A refusal and a write
that failed exit 1; the other writes are still done. It needs
`SWL_FORGE_TOKEN`, whose user may write to the repo (scopes
`write:repository`, `write:issue`), and no checkout.

### `swl ci rerun-landing <consumer>... [--dry-run]`

Reruns the landing checks of the consumers' MRs once common's `master` has
the commit they wait for. Common's `consumers.yaml` runs it on each push
to `master`; by hand it does the same, with fj's login when `SWL_FORGE_TOKEN`
is not set. The user needs write access to the consumers (scope
`write:repository`).

It takes each open MR whose head locks a commit that common's `master` has,
and in the newest run of each workflow there, the jobs with `landing` in
their name:

- one that failed is rerun when it started before the push that brought the
  commit; the failure of a later one stands;
- one that was running at that push is waited for, up to `--timeout` seconds,
  and rerun if it fails;
- one that has not started will read the new `master`.

What cannot be read or rerun is a warning, the rest is still done, and the
exit status is 1. As common's CI log is public, the output names only repos,
MR numbers and jobs; run it by hand with `SWL_LOG=debug` to see the errors.

### `swl ci start-updates <repo>...`

Starts a workflow on each repo's `master`: `update-zwanenzang.yaml` in common,
`update-common.yaml` in the others. Common's `consumers.yaml` runs it for the
consumers on each push to `master`, its `experiments.yaml` on each push to an
`experiment/*` branch, and zwanenzang's `update-common.yaml` for common. It
takes the same login as `rerun-landing`, and its output is as fit for a public
log. A repo without the workflow is a warning. When one cannot be started, the
others still are, and the exit status is 1.

### `swl ci update-common [<consumer>] [--dry-run] [--timeout <s>] [--interval <s>]`

Refreshes the consumer's "update common" MR, and one "update common-next" MR
for each experiment that it runs. The consumer's
`update-common.yaml` runs it, with a swl from common's `master`, and can also
be started by hand on the forge's Actions page. It needs `SWL_FORGE_TOKEN`
(scopes `write:repository`, `write:issue`) and git's identity in the
environment (`GIT_AUTHOR_NAME` and the like), but no checkout.

The branch `update-common` gets one commit on the consumer's `master`, with
`common` at the tip of common's `master` (`lock-entry write`), and one open MR.
The next run replaces the commit, by a force-push with a lease on the commit
that it read. When the consumer's `master` locks the tip already, it pushes
nothing and closes an open MR.

It leaves alone a branch with any other commit, such as a fix of the consumer,
until its MR has merged or the branch is deleted. The command's own commit is
one that comes out the same, message and files, when it is made again from its
parent.

An experiment's input, `common-next` or `common-next-<label>`, gets the same on
a branch `update-<input>`, at the tip of the branch that it is declared at. As
`swl check` reads that branch from GitHub, the push waits until the mirror has
the commit, up to `--timeout` seconds. When the experiment ends (the input is
idle, or common no longer has the branch), its MR is closed and its branch
deleted. The MRs are independent: each is done whatever becomes of the others,
and the exit status is 2 when one failed.

### `swl ci merge-experiments [--dry-run]`

Merges common's `master` into each `experiment/*` branch that lacks it, and
pushes the merge, never by force. Common's `experiments.yaml` runs it on each
push to `master`. It needs `SWL_FORGE_TOKEN`, whose user may push to those
branches, and git's identity, but no checkout.

`flake.lock` is merged by root input, never as text:

- an input that one side changed is taken from that side;
- one that both changed is the experiment's if the experiment changed its
  declaration to one unlike `master`'s, else `master`'s;
- nix then locks the merged `flake.nix` from that, which settles nested inputs
  and `follows`.

Any other conflict, `flake.nix` included, leaves the branch as it is, and so
does a branch that moved meanwhile. Each is a warning, with the files of a
conflict; the other experiments are still merged, and the exit status is 1.

After a conflict, merge `master` into that branch by hand, and look at the
inputs in `flake.lock` that both sides changed: git's text merge may combine one
side's declaration with the other's commit without a conflict. `nix flake lock
--override-input <input> <flake ref at the commit>` puts one right.

A branch that `master` contains, such as one that has landed, is left alone.

### `swl ci update-zwanenzang [--dry-run] [--timeout <s>] [--interval <s>]`

The same for common's "update zwanenzang" MR, on the branch
`update-zwanenzang`; common's `update-zwanenzang.yaml` runs it.

Common's CI and `swl check` read zwanenzang from GitHub, so before the push it
waits until the mirror has the commit, up to `--timeout` seconds. When the
mirror is later than that, it pushes nothing and the exit status is 2; start
the workflow again once GitHub has the commit.

### `swl ci log <repo>#<MR>|<repo>@<commit>|<url>|<repo> --run <id> [JOB] [--full]`

Reads why CI failed, from anywhere (no config or workspace needed), with
fj's login as `status` reads (see [Forge access](#forge-access)): the
token goes to curl on stdin and never into the output. Read-only, so
agents may run it.

The runs it reads:

- `<repo>#<MR>`: every run at the MR's head (`GET
  /repos/{owner}/{repo}/pulls/{n}`, then `GET .../actions/runs?head_sha=`),
  of any workflow and event;
- `<repo>@<commit>`: every run at a commit, a full sha, or a short one or
  a branch that the forge resolves (`GET .../git/commits/{rev}`);
- `<url>`: one run by its web URL,
  `https://<forge>/binarin/<repo>/actions/runs/<n>` (http too, a trailing
  slash or not), which names it by its number in the repo (`GET
  .../actions/runs?run_number=<n>`). Another host or owner is an error.
  With `/jobs/<j>` it prints that job's log alone, as if it were given as
  JOB (giving JOB too is an error): `<j>` counts the run's jobs from 0, in
  the order `GET .../actions/runs/{id}/jobs` lists them. With
  `/attempt/<m>` after it (and `/logs`, as the web UI's log link has),
  the log of that attempt (`GET .../actions/jobs/{id}/logs?attempt=<m>`),
  also when the job has been rerun since; without it, the latest.
- `<repo> --run <id>`: one run by its API id (`GET .../actions/runs/{id}`),
  as `swl ci log` lists it, not the number in the run's web URL (the URL
  form above takes that).

Without JOB it prints a line per run (id, workflow, event and ref,
status, web page) with a line per job below it (`GET
.../actions/runs/{id}/jobs`; of a job rerun, its latest attempt only):
status, name and job id. Then the log of each failed job (status
`failure`; `GET .../actions/jobs/{id}/logs`), or, when none failed, `no
failed job`.

```
swan-lake-common#169 (https://…/pulls/169) at a821ee8e63d5: 4 runs
run 13193 common-workflow.yaml (pull_request #169): failure  https://…/actions/runs/1480
  failure  common-workflow  job 106990
…
swl ci log: job 106990 common-workflow of run 13193 common-workflow.yaml: failure
swl ci log: lines 1-81 of 141 left out (--full prints them); no failing lines among them
swl ci log: lines 82-141:
…
```

With JOB it prints that job's log alone. JOB is a job id, a job's name,
a matrix job's name without its values in parentheses (`t:swl` for `t:swl
(map[label:t:swl name:test-swl])`), or a part of the name that only one
job has; one that names several jobs or none is an error, which lists
the ones it names.

A log is printed as the forge gives it, but trimmed: a log of more than
60 lines is its last 60, after the lines before them that have `error`,
`fail` or `panicked` (in any case; at most the last 30 of them, each with
its line number), with a `swl ci log:` line saying what was left out.
`--full` prints the whole log.

Exit status: 0 when printed, also when CI failed; 2 on errors (no such
MR, commit, run or job; a job that is not unique; the forge).

## Bump

`swl bump [--dry-run]` moves common's inputs forward, as one MR of common. It
works in a scratch worktree of common's source and needs no workspace.

1. For each root input of common's `flake.lock` it reads the head of the
   declared branch (a fork's `swan-lake-current…`, zwanenzang's `master`). An
   input whose head descends from the locked rev moves there. One whose head
   does not (a rebased fork), or that cannot be judged, is left and reported.
2. It relocks those inputs as `swl check` does, commits `swl: bump <inputs>`
   on the branch `swl-bump`, its body listing the moves and what was left,
   and publishes that as `swl publish` does, through AGit when the login may
   not push branches.

Run it again to update the open MR. It goes on from the MR's head, so that
commits that others added stay, and it merges a `master` that moved on into
it. A conflict in `flake.lock` alone is resolved by taking master's and
moving the inputs again; any other stops the run, to be merged by hand. The
branch only moves forward.

The owner merges the MR. The consumers follow with their "update common" MRs
([`swl ci update-common`](#swl-ci-update-common-consumer---dry-run---timeout-s---interval-s)) or their
next change of common. For new upstream versions, move the forks first:
`swl fork set --auto --apply`, then `swl bump`.

```
swl bump: common
├─ up to date: disko, emacs-overlay, flake-parts, home-manager, nixpkgs, sops-nix
├─ zwanenzang 11a574392516 -> e40d4498c7c3 (the default branch)
└─ dry run, nothing was written; it would commit "swl: bump zwanenzang" and open an MR of swan-lake-common
```

## Experiments

An experiment runs a branch of common, `experiment/<name>`, on some machines
before it lands, for example with new versions of its inputs. The consumer has
a second input of common for it, the slot `common-next` (or
`common-next-<label>`), idle as `common-next.follows = "common"`. While the
experiment runs, the slot is declared at the branch, and the machines on it are
the lines `<machine> = "common-next"` of the consumer's `common-sets.toml`. The
branch's own inputs may point at the forks' `swan-lake-next/<X>` branches (see
[Forks](#forks)).

Each command reads the state afresh, does what it can, and stops at the first
step it cannot do, saying who it waits for (see [Exit
status](#exit-status)). It changes a consumer by an MR, which the owner
merges; rerun the command then. `--dry-run` prints the plan and the first
write, and writes nothing.

The branch holds only its input declarations, its `flake.lock` and merges of
master. A fix for what the new versions break goes to master, written so that
it works with both (a version check, an option probe): `swl publish` refuses
local work on an experiment's branch. CI merges each push to master into the
branch ([`swl ci merge-experiments`](#swl-ci-merge-experiments---dry-run)), and
keeps the consumer's "update common-next" MR at the branch's tip. `swl ls` lists
the experiments that are behind common. To build or inspect one, join it:
`swl start swan-lake-common#<MR>`.

### `swl experiment start <consumer> [<machine>...] [--input common-next-<label>]`

In a workspace whose common checkout is on the experiment's branch, clean and
with commits that master lacks (`swl start NAME swan-lake-common --branch
experiment/<name>` makes one):

1. It checks that the slot is idle or runs this branch already. A slot that
   runs another experiment is refused, and so are an input that `flake.nix`
   does not declare and a machine without a line in `common-sets.toml`.
2. It pushes the branch, and waits until GitHub's mirror has it.
3. It opens the consumer's start MR, from `swl-experiment-start-<input>`: the
   slot declared at the branch, relocked, and the machines' lines set to it.
4. It opens common's draft MR (`WIP: …`) of the branch.

Once the start MR has merged, a rerun says that the experiment runs. While
the start MR is open its branch marks common's MR as a starting experiment:
end that with `swl experiment abandon`, not by hand.

### `swl experiment opt-in|opt-out <consumer> <machine>... [--input I]`

Moves machines onto the running experiment, or back to `common`: one MR of
`common-sets.toml` alone. Deploying them is the owner's.

### Landing an experiment

An experiment that works lands with the merge button:

1. `swl fork promote origin/<branch>` creates or moves the forks'
   `swan-lake-current/<X>` branches to what the experiment locks.
2. On the branch, declare those inputs at `swan-lake-current/<X>` again and
   relock them; if CI could not merge master, merge it. Push the branch with
   git. Until then its MR passes `swl check`, which refuses `swan-lake-next…`
   only on master, after a merge.
3. Mark common's MR ready, and merge it.
4. An MR of the consumer moves `common` to the merged commit, restores
   `common-next.follows = "common"`, and puts the machines back on `common`.
5. `swl fork cleanup` deletes the branches that nothing references any more.

### `swl experiment abandon [<experiment>]`

Gives up a running or starting experiment, named by `swan-lake-common#<MR>`
or its branch; without a name, the one that runs.

1. It closes common's MR. The branch stays until step 3.
2. In each consumer: an open start MR is closed and its branch deleted. Where
   the base locks the experiment, it opens an MR from
   `swl-experiment-abandon-<input>` that makes the slot idle and puts the
   machines back on `common`.
3. It deletes the experiment's branch, and the `swan-lake-next/<X>` fork
   branches that only it used, once no base lock references them.

## Forks

Common's inputs point at branches of the owner's GitHub forks:
`github:binarin/nixpkgs/swan-lake-current/nixos-26.05`,
`…/swan-lake-current/nixpkgs-unstable`,
`github:binarin/home-manager/swan-lake-current/release-26.05`, and a bare
`swan-lake-current` for disko, sops-nix, flake-parts and the others; an
experiment's at `swan-lake-next/<X>`. `swl bump` moves common to whatever
these branches have; `swl fork` moves the branches. It needs no workspace. A
fork is named `<owner>/<repo>` (`binarin/nixpkgs`), or by its repo name alone
when only one of the forks that common declares has it.

Rules for every command:
- A fork branch is written with GitHub's git-refs API, never forced:
  created with `POST /repos/{owner}/{repo}/git/refs`, moved with `PATCH
  /repos/{owner}/{repo}/git/refs/heads/{branch}` and `force: false`, which
  GitHub refuses for a move that is not a fast-forward. No history is
  fetched: a fork has its parent's commits (GitHub keeps a fork network's
  objects together), so a branch of the fork can point at any upstream
  commit. A commit outside that network (an `upstream` from the config
  that is not the fork's parent, say) GitHub refuses (`Object does not
  exist`): that waits for the owner, to push it with git from a clone
  that has it (the command is given).
- Writing needs `SWL_GITHUB_TOKEN`, a token with contents write access to
  the forks (a fine-grained token with "Contents: read and write", or a
  classic one with `repo`). It is sent only to `https://api.github.com`
  (or a loopback test server), as for the compare API. Without it, or when
  GitHub refuses the write (401, 403, 404, or 422 for a move that is not a
  fast-forward), the step waits for the owner, with the command: `gh api
  -X POST repos/binarin/nixpkgs/git/refs -f ref=refs/heads/<branch> -f
  sha=<rev>` to create, `gh api -X PATCH
  repos/binarin/nixpkgs/git/refs/heads/<branch> -f sha=<rev> -F
  force=false` to fast-forward; or rerun with the token set.
- After a write, `git ls-remote` must show the branch at the new rev; when
  it does not yet, it is read once more 2 s later, then the step fails.
- Ancestry is asked of GitHub's compare API in the fork (`GET
  /repos/{owner}/{repo}/compare/{head}...{rev}`, which sees the parent's
  commits); the heads are read with `git ls-remote` of
  `https://github.com/<owner>/<repo>.git`. The upstream is the fork's
  GitHub parent (`GET /repos/{owner}/{repo}`), unless the config names
  another (see [Config](#config)).
- The API is read anonymously unless there is a GitHub token
  (`SWL_GITHUB_TOKEN`, else nix's `access-tokens`, as for `swl check`), and
  anonymous reads are limited to 60 an hour. A run asks about one request per
  fork (its parent) and one per branch whose upstream moved (the
  compare). Set the token for reads too (any token will do for public forks)
  when running it often.
- Each fork branch is one section of the output. One that cannot move (it
  waits for the owner) or fails does not stop the others. The exit status
  is 0 when everything is done or there is nothing to do (and for a dry
  run), 3 when a step waits for the owner, 5 for nobody (a branch moved
  since it was read: rerun), 2 on errors (also when one branch failed and
  the others went on). `--dry-run` reads as a run does and writes nothing.
- `SWL_GITHUB_API` (default `https://api.github.com`) and `SWL_GITHUB_GIT`
  (default `https://github.com`, the base of the git URLs) redirect them,
  for tests.

### `swl fork set <fork> <branch> <upstream-ref>[@rev]`

Creates `<branch>` of the fork at the head of `<upstream-ref>` (an upstream
branch, else a tag, peeled to its commit), or at `<rev>` (a full
revision), which must be in that ref; or fast-forwards it there when it
exists. Anything else is refused: a rev outside the ref is an error, and a
branch with commits that the new rev lacks is left for the owner, with
both revs. `<branch>` is one that `--auto` would cover: `swan-lake-current`,
`swan-lake-current/<X>`, `swan-lake-next` or `swan-lake-next/<X>`; others
are an error. Used at an experiment's start:

```sh
swl fork set binarin/nixpkgs swan-lake-next/nixos-26.11 nixos-26.11
swl fork set home-manager swan-lake-next/master master@<rev>
```

### `swl fork set --auto [<fork>...] [--apply]`

Fast-forwards each fork branch that common declares to the head of what it
follows upstream. Common declares the fork branches of its master's
`flake.nix` and of each running experiment branch's, as their `flake.lock`
records them (each root input's `original`: a GitHub repo at a
`swan-lake-current…` or `swan-lake-next…` ref). A running experiment is a
branch of common that a consumer's base locks as `common-next…`. By name:
- `swan-lake-current/<X>` and `swan-lake-next/<X>` follow upstream `<X>`;
- a bare `swan-lake-current` (or `swan-lake-next`) follows upstream's
  default branch (its `HEAD`);
- the config's `forks` table names exceptions: another upstream repo,
  another ref, or the highest tag matching a glob (see [Config](#config)).
  Tags sort by version: runs of digits compare as numbers, the
  pre-release suffixes `-pre`, `-alpha`, `-beta`, `-rc` in that order, the
  rest by bytes; a tag that extends another sorts after it, but for an
  extension starting with `-` (a pre-release), which sorts before it. So
  `26.11-pre`, `26.11-beta`, `26.11`, `26.11.1`, as `git tag
  --sort=version:refname` sorts them with
  `versionsort.suffix=-pre,-alpha,-beta,-rc`: `tag:26.05*` follows `26.05`
  once nixpkgs tags it, and `26.11-beta` until then.

With no fork named it is a dry run: it prints the plan and writes nothing,
unless `--apply` is given. Naming forks (`swl fork set --auto nixpkgs
home-manager`) covers only theirs, and writes. It moves by fast-forward
only and never creates a branch: a declared branch missing on the fork
waits for the owner (`swl fork set <fork> <branch> <upstream-ref>`
creates it); one whose upstream head does not descend from it (patches on
top) is left and reported with both revs, and waits for the owner; the
others still move. Rebasing a fork's patches is not done. The
routine is `swl fork set --auto --apply`, then `swl bump`.

### `swl fork promote <common-rev>`

The fork step of [landing an experiment](#landing-an-experiment): for each
root input that `<common-rev>` (a commit of common's source after a fetch,
such as `origin/<experiment branch>`) declares at `swan-lake-next/<X>`,
`swan-lake-current/<X>` of that fork is created at the rev that
`<common-rev>`'s lock pins (not the next branch's head, which may have
moved), or fast-forwarded there when it exists and is an ancestor of it; one
that has the rev already (`swl fork set --auto` moved it on) is left, done.
Else (the current branch has commits that the rev lacks, and lacks the rev)
it waits for the owner. Two inputs that lock the same next branch at
different revs are an error. The next branches are left; `cleanup` deletes
them once nothing references them.

### `swl fork cleanup [<fork>:<branch>...] [--common-branch <branch>...]`

Deletes each named branch that no base branch's lock references. The
locks read, listed first under `references`, are common's master
`flake.lock`, each consumer's base `flake.lock`, and common's own
`flake.lock` at each rev that a consumer's base locks common at (`common`,
`common-next…`), and common's own `flake.lock` at the head of each running
experiment's branch: so a fork branch that a running experiment declares
counts as referenced also when a consumer's lock lacks common's nested node
for it (a `follows`), or locks an older rev of the experiment that does not
declare it yet. A branch is referenced by any node whose `original`
is that fork at that ref, or common at that ref. A referenced branch is
reported with the locks (and nodes) that reference it, and left for a
later run; that is not a wait (exit 0). The consumers are the config's
repos, so the config must list every one: a configured
repo whose base cannot be read (it names no remote) is an error, as is a
rev of common that a base locks and common's source lacks, and nothing is
deleted. A repo without a `flake.lock` locks nothing and does not count.
The locks are read once, at the start: one that lands during the run is
not seen.

Fork branches are `<owner>/<repo>:<branch>`, of `swan-lake-next/*` or
`swan-lake-current/*` only; `--common-branch` names a branch of common (an
experiment's), not its `master` or `swan-lake-current`, and not the head of
an open MR on the forge (from the list of open MRs, as `ls` reads it; one
that cannot be listed is an error). A branch is deleted with a lease on the
head just read, from common's source, never prompting for credentials: `git
-C <source> push --force-with-lease=refs/heads/<branch>:<head> <url> --delete
refs/heads/<branch>`, with the fork's GitHub URL, or common's remote. A
deletion that fails waits for the owner, with that command; one whose branch
moved meanwhile waits for nobody: rerun. A branch that is gone already is
reported. Common's branch is deleted on its forge only (its source's remote).

A fork branch just set for an experiment (`swl fork set
swan-lake-next/<X>`, before the experiment's start MR lands in a consumer)
is referenced by no base lock yet: do not name it to `cleanup` until then.

## Config

The repos config is `--config FILE`, else `$SWL_CONFIG`, else
`$XDG_CONFIG_HOME/swl/repos.toml` (`~/.config/swl/repos.toml`). A missing file
at the default location means an empty config: the shim and `env` still work,
but `ws add` needs the repos listed. A file named by `--config` or
`$SWL_CONFIG` must exist. When `env` runs with one of them, the wrappers pass
it on as `--config <absolute path>`, so the shim uses the same config as the
`.envrc.local` files.

```toml
# Optional; this is the default. ~/ is expanded using HOME.
workspaces = "~/personal-workspace/swan-lake-umbrella/workspaces"

# Optional. Flake URLs that name the repo {repo}; these are the defaults.
url_patterns = [
  "github:binarin/{repo}",
  "git+https://forgejo.lynx-lizard.ts.net/binarin/{repo}",
  "git+ssh://forgejo.lynx-lizard.ts.net/binarin/{repo}",
]

[repos.swan-lake-common]
source = "/home/binarin/personal-workspace/bare-repos/swan-lake-common.git"
base = "origin/master"        # optional; the default

[repos.zwanenzang]
source = "/home/binarin/personal-workspace/swan-lake-umbrella/zwanenzang"
urls = ["git+https://example.org/mirror/zwanenzang"]   # optional extra forms
view = "/home/binarin/personal-workspace/swan-lake-umbrella/zwanenzang"   # optional

[repos.nixos-config]
source = "/home/binarin/personal-workspace/bare-repos/nixos-config.git"

remote_url = "https://forgejo.lynx-lizard.ts.net/binarin/nixos-config"   # optional, for `swl ws clone`

[repos.beaking-cove]
source = "/home/binarin/personal-workspace/bare-repos/beaking-cove.git"
remote_url = "https://forgejo.lynx-lizard.ts.net/binarin/beaking-cove"
view = "/home/binarin/personal-workspace/swan-lake-umbrella/beaking-cove"
ticket_ids = false            # optional: its MRs name no ticket
[repos.beaking-cove.git_config]   # optional: repo-local git config of the source
user.name = "…"
user.email = "…"

# Optional: exceptions to what `swl fork set --auto` follows (see Forks).
[forks."binarin/nixpkgs"]
upstream = "NixOS/nixpkgs"            # optional; default: the fork's GitHub parent
[forks."binarin/nixpkgs".branches."swan-lake-next/nixos-26.11"]
follow = "tag:26.11*"                 # the highest tag matching the glob
[forks."binarin/home-manager".branches."swan-lake-next/release-26.11"]
ref = "master"                        # another upstream branch (or tag)
upstream = "nix-community/home-manager"   # optional, for this branch only
```

`forks` is optional, and only for exceptions: a fork branch without one
follows the upstream branch of its name (see [Forks](#forks)). Its keys are
GitHub repos, `<owner>/<repo>`, compared case-insensitively; under a fork,
`upstream` replaces its GitHub parent for all its branches, and each
`branches."<branch>"` table may set `upstream` (for that branch), and
either `ref` (an upstream branch, else a tag, of that name) or `follow =
"tag:<glob>"` (the highest upstream tag matching `<glob>`, `*` any run of
characters and `?` one), not both.

`ticket_ids = false` leaves the ticket ID of the branch out of the title and
the text of the MRs that `swl publish` opens in the repo.

The key `cancel_after_merge` of a repo is accepted and has no effect. Any
other unknown key is an error; workspace wrappers run the swl they were made
with, so rerun `swl env` in existing workspaces before adding a new one.

`source` is the repo that swl makes worktrees from, usually a bare clone.
Make it with `swl ws clone`: a plain `git clone --bare` sets no fetch
refspec, so that `origin/master` is not known and its copies of the remote's
branches go stale. The commands that need a source refuse one set up
otherwise, naming the fix.

`remote_url` is optional: the git URL that `swl ws clone` clones a missing
source from; only that needs it. `git_config` is optional: repo-local git
config that `ws clone` sets in the source, where every worktree of it
reads it (an identity of its own, such as beaking-cove's), and that
`start`, `ws add` and `bump` require. Its keys are git config keys;
nested tables flatten into dotted keys, so `user.email = "…"` under it is
`"user.email" = "…"`, and values are strings, booleans or integers. Other
repos use the global git config.

`view` is optional: a read-only checkout of the repo on `master`, which
`swl views` fast-forwards to the repo's base. It is usually a worktree of
`source`, or `source` itself, as for zwanenzang. Repos without it have no
view; swl does not look for one among the source's worktrees.

`workspaces` may be absolute or relative to the config file's directory; `~`
and `~/…` expand to `$HOME`. It need not exist yet: `start` creates it. This
setting does not relocate or rename existing workspaces; use explicit paths
for workspaces outside it.

URLs are compared after lower-casing and after dropping the query, a trailing
`/` or `.git`, and the user in `scheme://user@host`. So, for example,
`git+https://forgejo.lynx-lizard.ts.net/binarin/zwanenzang` matches
the default ssh pattern.

## Overrides

To find the overrides for a flake in the workspace, swl reads the flake's
`flake.lock`. A root input gets an override when:
- it is not a `follows`;
- it is named like a shared checkout's `<input>`;
- it is locked (`original` or `locked`) to that checkout's repo.

swl then continues in the checkout's own `flake.lock`, which Nix uses below
an override. Its inputs get the prefix `<input>/`. For example,
`zwanenzang@zwanenzang` becomes `common/zwanenzang` for swan-lake. Root
inputs that follow an overridden input, such as swan-lake's `zwanenzang`
(follows `common/zwanenzang`), are covered by the follows. So are inputs made
to follow by the outer flake. The walk goes only through checkouts in the
workspace: to work on zwanenzang for a consumer, check out common too. Other
inputs of the same repo, such as `common-next`, are left alone unless a
`swan-lake-common@common-next` checkout exists.

## Generated files

The consumer's `.envrc.local` follows swan-lake's `.envrc` contract: it is
sourced before `use flake`, appends to the bash array `use_flake_args`, and
may call `watch_file` and `PATH_add`.

```sh
# Generated by `swl env` for the workspace /ws; rerun it rather than editing.
use_flake_args+=(
  --override-input common git+file:///ws/swan-lake-common@common
  --override-input common/zwanenzang git+file:///ws/zwanenzang@zwanenzang
  --no-write-lock-file
)
shopt -s globstar
watch_file /ws/swan-lake-common@common/flake.nix /ws/swan-lake-common@common/flake.lock /ws/swan-lake-common@common/**/*.nix
watch_file /ws/zwanenzang@zwanenzang/flake.nix /ws/zwanenzang@zwanenzang/flake.lock /ws/zwanenzang@zwanenzang/**/*.nix
PATH_add /ws/.swl/bin
export SWAN_LAKE_OVERRIDES='common←swan-lake-common@common common/zwanenzang←zwanenzang@zwanenzang'
```

Each wrapper is one `exec` of this `swl` by its absolute path, so the
consumers' dev shells need no change (with `--config FILE` before `shim`
when the config was chosen explicitly). That `swl` is the package's wrapper
that `SWL_SELF` names, else the running executable; see
[Version](#version):

```sh
#!/bin/sh
# Generated by `swl env`; rerun it rather than editing.
exec /nix/store/…-swl-0.0.0/bin/swl shim nix --workspace /ws -- "$@"
```

When that `swl` is in the Nix store (`$NIX_STORE_DIR`, default
`/nix/store`), `env` makes `<ws>/.swl/gcroots/swl` an indirect GC root for
its store path, with the real `nix` (`nix build --out-link`), so that a
garbage collection does not remove what the wrappers exec. It skips the call
when the link already points there, and does nothing for a swl outside the
store (a cargo build). Deleting the workspace drops the root. A failure is a
warning: the files are written anyway.

## Shim rules

The shim finds the real tool on `PATH`. It skips the workspace's `.swl/bin`
and any other file that carries the generated marker. It prints nothing on
stderr except when it refuses a call (exit 1) or fails (`swl: …`, exit 2), or
when `SWL_LOG` asks for diagnostics (see [Diagnostics](#diagnostics)). Set
`SWL_SHIM_LOG=FILE` to append one line per call: the tool, the action and the
arguments.

`nix`:
- Subcommands that take installables and lock flags get the overrides,
  inserted right after the subcommand words:
  - `build`, `eval`, `develop`, `print-dev-env`, `run`, `shell`, `path-info`,
    `log`, `why-depends`, `copy`, `repl`, `bundle`, `search`, `edit`;
  - `env shell` and `derivation show`;
  - `flake check|show|archive|metadata|info|prefetch-inputs`.

  Everything else passes through unchanged.
- Calls whose installables are all store paths pass through untouched. This
  covers `/nix/store/…`, `…^out`, and `./result` links into the store. So do
  `--expr` and `--file` calls.
- Overrides apply only when an installable is a local flake reference (`.`,
  a path, `path:` or `git+file:`) whose flake directory is a checkout of the
  workspace. With no installable, the flake is the one at or above the
  current directory. If several installables name workspace checkouts, the
  overrides are joined.
- With overrides, `--no-write-lock-file` is added. Overrides the caller
  already passes are not repeated, so nix-direnv's own calls stay as they
  are.
- While overrides apply, the shim refuses `nix flake lock`, `nix flake update`,
  `--commit-lock-file`, `--recreate-lock-file`, `--update-input` and
  `--output-lock-file`. Outside the workspace these pass through. Options are
  read up to `--`, also after the installable of `nix run`, as Nix does;
  only the positional words after it belong to the program.

`nh` passes through, except that nh 4.4.2's lock-update flags are refused:
`-u/--update`, `-U/--update-input`, `--recreate-lock-file` and
`--commit-lock-file`. nh's own nix calls go through the `nix` wrapper.

`deploy` passes through. Its nix calls go through the `nix` wrapper. A policy
for deploying overrides to a real host is for later.

## Forge access

swl talks to the forge through its REST API with curl, and never runs `fj`:
it needs fj only for its login (`fj auth login`), the token for
`forgejo.lynx-lizard.ts.net` in fj's `keys.json`
(`~/.local/share/forgejo-cli/keys.json`; `SWL_FJ_KEYS` overrides the path).

- **Reading** (`status`, `ls`, `start`, `ws remove`, `ws prune`, `bump`,
  `ci log`) uses that login when there is one, else reads anonymously. What
  cannot be seen is `unknown`. A login that the forge rejects, or an expired
  one, is one warning, and the run goes on anonymously.
- **Writing** needs the login: `publish`, `bump` and `experiment` open MRs,
  `experiment abandon` closes one, `publish` sets dependencies. Without a
  usable login they refuse before anything is pushed. Dry runs need none.
- **CI** reads common anonymously, so common and zwanenzang must be public.
  `ci link`, `ci override`, `ci rerun-landing`, `ci start-updates`, `ci
  update-common`, `ci update-zwanenzang` and `ci merge-experiments` take a
  token from `SWL_FORGE_TOKEN`.

The token goes to curl on stdin, and to git in the environment, never on a
command line or into the output.
It is sent only to `https://` on the forge's host, and follows no redirect.
Each URL is asked once per run by `status`, `ls` and `ws prune`, and curl
gives up connecting after 5 s.

`SWL_FORGE_API` and `SWL_FORGE_GIT` (the base of the git URLs) redirect swl
to a test server.

## Diagnostics

`SWL_LOG` sets what swl logs on stderr, as a `tracing` filter: `debug`,
`swl::forge=trace`, `swl::cmd=debug`. The default is `warn`. At debug: every
external command with its arguments, exit status and duration (`swl::cmd`);
each forge or GitHub request with its method, URL and HTTP status
(`swl::forge`; the answer's body at trace); and the decisions of `status`.
Tokens never appear: arguments that look like credentials are scrubbed. The
shims log nothing unless `SWL_LOG` is set; `SWL_SHIM_LOG` is separate.

## Version

`swl --version` prints one line: `swl change 12 (2026-12-12T10:31:52Z)`,
swl's change number and its time (UTC) from `tools/swl/version.nix`. A change
of swl's user-visible behaviour (commands, flags, output, the documents of
`swl agent-hooks`) bumps that file by hand: `changeNumber` by one,
`changeTimestamp` to `date -u +%Y-%m-%dT%H:%M:%SZ`. The version in
`Cargo.toml` stays `0.0.0`.

Two bumps that meet in a merge or rebase are merged by git's merge driver
`swl-version`, which common's `.gitattributes` names for the file. It is
interim until SL-493, which ends the bumps by hand. A side that did not bump
takes the other's values; two different bumps give the larger `changeNumber`
plus one and the later `changeTimestamp`, so that the same merge always gives
the same file. A file that does not parse, or other changes on both sides,
are left as a conflict. `swl views` sets the driver in each repo's git
config, and `swl bump` passes it to its own merge of master. The forge's own
merges use it too where the forge has it configured. Without it, resolve the
conflict by hand in the same way.

`modules/swl.nix` builds the binary as `packages.swl-unwrapped`, from the
paths that `tools/swl/src-fileset.json` lists. `packages.swl`, which the dev
shell, `homeModules.swl` and `nix run .#swl` use, wraps it with
`SWL_CHANGE_NUMBER`, `SWL_CHANGE_TIMESTAMP` and `SWL_SELF`, the wrapper's own
path. So a commit of common that touches neither swl's sources nor
`version.nix` leaves both store paths as they are, and a bump remakes only
the wrapper. Without the wrapper the version is `swl (unknown)`. swl removes
the three variables from its environment when it starts.

## Testing

From a checkout of swan-lake-common:

- `nix build -L .#swl`: the build runs the unit tests in `src/`.
- `nix build -L .#legacyPackages.x86_64-linux.tests.swl`: `cargo fmt
  --check`, `cargo clippy --all-targets -- -D warnings`, then every
  integration test in `tests/`. CI runs it as the job `test-swl`.
- `nix flake check` only evaluates common's outputs and tests.

The default dev shell has no Rust toolchain. The integration tests run
offline, against a fake forge and a fake GitHub in `tests/support/`.

The agents' documents in `docs/agent-hooks/` are bundled into the binary, so
that they match the swl that runs. A test caps their sizes and checks that every `show-document` they
mention exists.

## Limits

- Only checkouts directly in the workspace count. An input that is in
  `flake.nix` but not yet in the lock gets no override.
- `git+file:` sees tracked files only. Use `git add -N` for new files.
- Only `.nix` files and the lock of overridden checkouts are watched. After
  changing other sources (a Rust tool in common, say), run
  `nix-direnv-reload`.
- The wrappers run the swl that ran `swl env`. Rerun `swl env` after updating
  swl.
- The nix option table is finite. The value of an unknown option can be taken
  for an installable, so the shim may then add overrides to a store-path call
  (harmless) or miss the default `.`.
- `nix profile`, `nix fmt` and the legacy `nix-*` commands pass through.
- Not verified: `nh os switch/boot/test` activation, `--build-host`,
  `--target-host`, and deploy-rs `--remote-build`.
- A squash-merged MR is not recognised as merged from git alone: its commits
  are not in the base.
- The forge's lookup of a branch's MR answers with one MR of that name, for a
  name used again possibly an older one.
- `ls` lists up to 20 pages of 50 open MRs per repo.
