# swl

Cross-repo workspaces for Swan Lake. `swl` creates checkouts side by side,
points the consumers' flake inputs at them with
`--override-input … git+file://…`, and wraps `nix`, `nh` and `deploy` so that
builds and deploys from the dev shell use the same overrides. In a workspace
it never writes a `flake.lock`.

A consumer branch that depends on unmerged shared-repo changes names their
MRs in a manifest, `swl.toml`. `swl publish` pushes the work and writes the
manifest, CI builds against the MRs' heads (`swl ci env`) and gates MRs and
master (`swl check`), and `swl finalize` turns landed entries into a lock
bump. `swl start` sets up the workspace for a change, `swl status` shows
where it stands (and `swl ls` where all work in progress stands), `swl
refresh` rebases its MR branches onto their bases, and `swl land` takes it
to master. `swl bump` moves
common's inputs forward and the consumers after it; `swl promote` promotes
what reached common's master without a consumer; `swl fork` moves the
branches of the owner's GitHub forks that common's inputs point at. `swl views` keeps the
umbrella's `master` checkouts current. `plan` is not part of swl yet.

## Workspace layout

```
<ws>/
  swan-lake/                 consumer checkout: a flake whose directory name has no @
  nixos-config/              another consumer
  swan-lake-common@common/   shared checkout <repo>@<input>
  zwanenzang@zwanenzang/     <input> is the input name in the flake that consumes it directly
  .swl/bin/{nix,nh,deploy}   generated wrappers
  .swl/gcroots/swl           GC root of the swl the wrappers exec
```

Every direct subdirectory with a `flake.nix` is a checkout; dot directories are
skipped. Each input name can be overridden by only one checkout per workspace.

Only a shared checkout overrides anything (see [Overrides: hop
derivation](#overrides-hop-derivation)); the name decides. So a checkout is
misnamed, and overrides nothing it is meant to, when:
- it has no `@` (a consumer by name), and another checkout's `flake.lock` has
  its repo as a root input, not a `follows`, that no shared checkout
  overrides: `swan-lake-common/` beside a `nixos-config/` that locks it as
  `common` builds nixos-config from the locked common, not from the checkout;
- it is a shared checkout `<repo>@<input>` and no other checkout's
  `flake.lock` has a root input `<input>` locked to `<repo>`
  (`swan-lake-common@extra`, a typo such as `@comon`). Judged only once the
  workspace has a consumer.

Only root inputs count, as for the overrides: a nested input counts through
the lock of its parent's checkout (`zwanenzang@zwanenzang` through
`swan-lake-common@common`'s). A checkout with no `@` that no other checkout
locks is a plain consumer (`swl start X swan-lake-common` to work on common
alone). `start` and `ws add` refuse such a layout; `env` and `status` warn of
one made by hand, with the fix:

```
swl env: warning: nixos-config: input common is locked to swan-lake-common, which is checked out here as the consumer swan-lake-common, so it is not overridden. Fix: git -C /ws/swan-lake-common worktree move /ws/swan-lake-common /ws/swan-lake-common@common && swl env, then direnv reload in nixos-config
swl env: warning: swan-lake-common@extra overrides nothing: no checkout locks swan-lake-common as extra (nixos-config locks it as common). Fix: git -C /ws/swan-lake-common@extra worktree move /ws/swan-lake-common@extra /ws/swan-lake-common@common && swl env, then direnv reload in nixos-config
```

The name to give is the input that the repo is locked as, without an
override. A repo locked as several such inputs is listed (`inputs common,
common-next are locked to …`) and no name is suggested: the fix moves it to
`<repo>@<input>` (`Fix, <input> the input it is to override: …`). A shared checkout
whose repo no checkout locks without an override gets no fix. The fix
ends with `direnv reload` in the other consumers; with none (a plain
`zwanenzang/` locked only by `swan-lake-common@common`), with `swl env`. swl never
renames a checkout itself; the shims say nothing of this.

## Commands

```sh
swl start SL-0060-foo swan-lake swan-lake-common@common   # a workspace for one change
swl start swan-lake#12                    # join a published consumer MR (or --from swan-lake#12)
swl ws add swan-lake                      # fetch, worktree on the workspace's branch, then env
swl ws add swan-lake --detached           # a checkout only built against: detached at the base
swl ws add swan-lake-common@common --branch sl-0036-x
swl ws remove [sl-60] [--force]           # drop a workspace: its worktrees, pushed or rebased-landed branches, the directory
swl ws prune [--dry-run] [--no-fetch]     # drop every landed workspace with nothing local in it
swl ws clone [REPO...]                    # each repo's missing source and view made from the config; a source's fetch refspec, git config and master's upstream repaired
swl env                                   # .envrc.local per consumer, and the wrappers
swl status [sl-60|swan-lake#12]           # where the change stands, and the next step
swl ls [--no-fetch] [--width N]           # every workspace's stage, and the open MRs in none
swl ls --local                            # every workspace's checkouts, from local git only
swl shim nix --workspace <ws> -- ARGS…    # what the wrappers run
swl publish swan-lake                     # push, open MRs, write swl.toml
swl check                                 # CI: the MR or master gate
swl ci env                                # CI: nix wrapper with the MR overrides
swl ci landing-check                      # CI: a moved common is in common's master, and no step back
swl ci lock-check                         # CI: flake.lock's entry of common is what its commit gives
swl ci link                               # CI: the MR depends on the common MR it locks
swl ci rerun-landing swan-lake [--dry-run]   # CI on common's master: reruns the landing checks that waited for it
swl ci log swan-lake#12 [JOB] [--full]    # CI's runs and jobs at the MR's head, the failed jobs' logs (or JOB's); with fj's login, read-only
swl finalize [--wait]                     # landed entries -> one lock commit
swl land [sl-60|swan-lake#12...] [--keep]   # queued for the lander's merge train: a leg per repo, one CI round each, merge commits on master, consumers relocked, common promoted, running experiments levelled, no bump MRs; returns at once
swl land swan-lake#12 nixos-config#20     # a shared change (swan-lake#12 names swan-lake-common#5) and an unrelated MR: one train
swl land --direct [--force] swan-lake#12  # on its own: merges, promotes, finalizes, the owner pushing each MR to its base, first in its lane; --force implies --direct; cancels a running train not yet landing
swl land [swan-lake#12] --follow          # queued, then the lander's queue live until it has no work; -f for short; Ctrl-C ends only the view
swl land --all [--dry-run|--yes] [--follow] # every change that is ready (open MRs that wait only on the owner or CI, with what their swl.toml names): listed with what is left out and why, queued after y/N
swl land --drop swan-lake#12              # out of the lander's queue
swl land --log [swan-lake#12]             # the lander's newest log, or an entry's lines in every log
swl land --foreground [sl-60] [--dry-run] # in-process, one step at a time, as before the lander
swl land --foreground swan-lake#12 --follow   # the same, waiting in-process for CI, the mirror and the forge, a table on a terminal
swl land --foreground swan-lake-common#5 swan-lake#12 nixos-config#20   # several, common first, following them all, then swl bump if a consumer is behind
swl refresh [--dry-run]                   # the change's MR branches rebased onto their bases, pushed with a lease
swl bump [--dry-run] [--check] [--follow] # common's inputs forward, promoted, a bump MR per consumer; --follow (-f) waits in-process
swl promote [<rev>] [--dry-run]           # common's swan-lake-current fast-forwarded to master (or <rev> of it)
swl fork set <fork> <branch> <upstream-ref>[@rev] [--dry-run]   # a fork branch created or fast-forwarded to an upstream ref
swl fork set --auto [<fork>...] [--apply] [--dry-run]   # the fork branches common declares fast-forwarded to what they follow upstream
swl fork promote <common-rev> [--dry-run] # an experiment's swan-lake-next/<X> fork branches as swan-lake-current/<X>
swl fork cleanup [--dry-run] <fork>:<branch>... [--common-branch B]   # branches that no base lock references deleted
swl experiment start swan-lake [<machine>...] [--input common-next-<label>] [--dry-run]   # the workspace's common branch pushed, its draft MR, the consumer's MR retargeting its idle slot to it
swl experiment opt-in|opt-out swan-lake <machine>... [--input I] [--dry-run]   # machines on a running experiment, or back on common, by an MR
swl experiment promote [<experiment>] [--dry-run] [--direct]   # a running experiment landed, promoted, ended in the consumers, cleaned up
swl experiment abandon [<experiment>] [--dry-run]   # its MR closed, the consumers' slots idle again by MRs, its branches cleaned up
swl views [--no-fetch]                    # the configured views (master checkouts) fast-forwarded to their bases; swl's merge driver set in each source's git config
swl merge-driver version %O %A %B         # git's merge driver swl-version for tools/swl/version.nix (interim until SL-493)
swl cd [sl-60 [swan-lake]]                # the shell to a workspace or a checkout of it (name or unique prefix); fzf picks without arguments
swl hook zsh|bash                         # the shell function swl, which cds after start and cd (and out of a removed workspace): eval "$(swl hook zsh)"
swl agent-hooks show-document overview    # the agents' guide bundled with this swl; init: the paragraph for AGENTS.md
```

`agent-hooks` serves the agents' documentation, which is separate from this
README: topic documents in `tools/swl/docs/agent-hooks/`, bundled into the
binary at build time, so that they match the swl that runs. `show-document
<topic>` prints one (`overview` first; an unknown topic lists them, exit 2),
and `init` prints the paragraph that a project's `AGENTS.md` carries to
point agents at the overview. Neither needs a config or a workspace, and
neither writes anything. A test in `tests/` (run by `tests.swl`, not by
the build) caps their sizes (the overview at 3584 bytes, the others at
5120) and checks that every `show-document` they mention exists.

`start` creates workspaces below the repos config's `workspaces` directory,
regardless of the current directory (also with `--from`). Its default is
`~/personal-workspace/swan-lake-umbrella/workspaces`. `start --workspace DIR`
still creates or resumes an explicit directory instead.

`status`, `land`, `refresh`, `publish`, `env`, `ws add` and `ws remove` select
the enclosing workspace when run anywhere inside it, including inside a
checkout. They also accept `--workspace NAME|TICKET|PATH` from anywhere.
`status`, `land`, `refresh`, `env` and `ws remove` accept the same selector as
an optional positional argument; `publish` and `ws add` keep their existing
consumer/checkout positional argument. For `start`, `status` and `land`, a
positional argument of the form `CONSUMER#MR` (`swan-lake#12`) is a
published consumer MR, as with `--from`, and never a workspace: it is not
looked up, and a consumer that is not configured is the error `--from`
gives. `start` refuses a name or `--branch` with a `#`, which is reserved
for that. Given both ways, the MR is an error; otherwise the positional MR
combines with the other flags as `--from` does (`land swan-lake#12
--workspace DIR`):

```sh
swl status sl-88
swl status swan-lake#12
swl land swan-lake#12 --dry-run
swl env --workspace SL-0088-swl-version
swl refresh sl-88 --dry-run
swl publish swan-lake --workspace sl-88
swl ws add swan-lake-common@common --workspace sl-88
swl ws remove sl-88
```

Names are looked up directly below `workspaces`, case-insensitively and ignoring
leading zeros in ticket numbers: `sl-88` finds `SL-0088-swl-version`, as does
`sl-88-SWL-VERSION`. A ticket-only selector matches any suffix, not a numeric
prefix (`sl-8` does not match `sl-88`). Multiple matches are an error listing
all candidates, even when one has the exact requested spelling. A full name
can disambiguate different suffixes; an explicit path can disambiguate different
spellings of the same name.

Absolute paths, `~/…`, `./…` and paths containing `/` bypass name lookup.
Configured names take precedence over bare relative directories; if no name
matches, an existing bare relative directory still works for compatibility.
Outside a recognizable workspace, commands without a selector retain the old
current-directory behavior (so `ws add` can build up an empty directory).
The global `--config FILE` selects the repos config.

Started in a directory that was removed (a shell left in a workspace that
`land` or `ws remove` removed), every command but the shims, `hook`, `cd` and
`agent-hooks` refuses at once, exit 2: `the current directory is gone
(removed, as a landed workspace is): cd to a directory that exists, such
as the workspaces directory, and run swl again`. Git commands that need
no repository (`check-ref-format`, `ls-remote` of a URL) run in `/`, so
that they never depend on the current directory.

The global `--color auto|always|never` colours the output: the `swl <cmd>:`
prefix bold, errors red, warnings yellow, what waits for the owner magenta,
what is done green, the progress output's tree (see [Progress
output](#progress-output)), and `status` (see [Status](#status)). `auto`, the
default, colours a terminal only, never with `NO_COLOR` set, and always with
`CLICOLOR_FORCE` set (and no `NO_COLOR`). Without colour the text is the same
as with it, escape codes, MR links and workspace links aside. `--color` does
not reach the output of the argument parser itself (`--help`, usage errors),
which colours itself on a terminal.

Every MR reference that swl prints, `<repo>#<N>`, links to the MR's page
on the forge (`<SWL_FORGE_GIT>/binarin/<repo>/pulls/<N>`). With colour on
both stdout and stderr, the reference is a terminal hyperlink (OSC 8), the
URL not shown, and columns are measured on the text shown. Without colour
(a pipe, a file, CI, `NO_COLOR`, `--color never`) there are no escape bytes
at all, and the plain URL is printed near the reference instead: a listing
line about the MR (an MR line of `ls`, a `<repo>#<N>: open, …` or `merged
as …` detail line of `status`, an entry line of `finalize`) ends with it;
a column or a next step (`next: merge swan-lake#31`, the workspace lines of
`ls`, the `swl start --from` lines) has none, the MR's own listing line
having it; any other message has ` (<url>)` after its first mention of each
MR (`swl land: swan-lake#31 (https://…/swan-lake/pulls/31)`, `opened MR
swan-lake-common#24 (https://…): …`). Commits and branches are not links;
neither are commit messages and the texts of MRs, which spell `<repo>#<N>`
plainly.

With colour on both stdout and stderr too, a workspace that swl names as
the subject of a message (the workspace lines of `ls`, the `workspace
<root>` headings of `start`, `ws prune`, `ws remove` and `land`, the
workspaces that they keep or would remove, the workspace that `land` or
`refresh` has nothing to do in) is two terminal hyperlinks (OSC 8),
underlined: its name or path links to `file://<hostname><root>#cd`, and a
` [tab]` after it to the same URI with `#tab`. `<hostname>` is this
machine's, as `uname -n` prints it, so that a terminal on another machine
knows where the workspace is; `<root>` is the workspace's absolute
directory, percent-encoded. A terminal that handles these links (herdr-app,
with the `swl-links` mod of `modules/herdr-app`, which `programs.herdr-app.ui`
installs and its `main-hosts` layout turns on; its `link.js` documents the
link format for any program) changes the clicked shell into the workspace
on the name, and opens a new tab there on `[tab]`, when the link is from the
clicked terminal's machine (else a toast, as for a cd into a terminal
without a shell in front); another terminal opens the directory as any
`file:` link. Columns are measured on the text shown, `[tab]` included. Without colour there is neither link nor
`[tab]`. A workspace in a command to run (`swl env --workspace <root>`) is
not linked, so that the command copies as it is; neither is one that was
just removed.

- `start NAME CHECKOUT... [--workspace DIR] [--branch B] [--no-fetch]` sets up
  the workspace for one change: `DIR` (default `<workspaces>/NAME`) with each checkout
  (at least one consumer, plus `<repo>@<input>` shared checkouts) on branch
  `B` (default `NAME` lower-cased: workspace `SL-0060-foo`, branches
  `sl-0060-foo`), added as `ws add --branch B` does, fetching each source
  once. Then `env` once, and `direnv allow` for each consumer with an
  `.envrc` when `direnv` is on PATH (else a note to run it). It ends with the
  checkouts and a `cd` hint, and writes the directory the hint names to
  `$SWL_CD_FILE` when that is set (see `hook` below). Rerunnable: an
  existing checkout directory is kept, and reported when it is on another
  branch (never changed); missing ones are added. An interrupted `start` is
  finished by rerunning it. A differently spelled equivalent workspace name
  (case or ticket zero-padding) is refused with a hint to use the existing
  workspace, rather than creating a duplicate. This also applies to
  `start --from` and explicit directories' sibling names. An existing directory
  that is not a worktree of the repo's configured source is refused.
  Before it adds any checkout, it refuses a misnamed one (see [Workspace
  layout](#workspace-layout)) among the checkouts there and those it would
  add, these with their `flake.lock` at the revision each would start from
  (as `ws add` below picks it, from the refs after the fetch), naming the
  checkout to give: `swl: swan-lake-common would be a consumer, but
  nixos-config locks swan-lake-common as its input common, and nothing would
  override it; name the checkout swan-lake-common@common`. A misnamed
  checkout already there (a rerun, a layout made by hand) is refused with
  `env`'s warning and the move: `… Fix: git -C <ws>/<checkout> worktree
  move <ws>/<checkout> <ws>/<repo>@<input>, then rerun`.
- `start CONSUMER#MR [--workspace DIR] [--no-fetch]`, or with
  `--from CONSUMER#MR`, joins a
  published change, for example on another machine. With git (consumer repos
  are private), it reads `refs/pull/MR/head` from the consumer source's
  remote and the one branch at that head, other than the base branch and
  the merge train's (`swl-train*`, whose legs often sit at a branch's head
  after a train); with
  none (the MR was merged, its branch deleted, or the branch moved on) or
  several, it refuses, unless the forge says the MR is an open AGit MR at
  that head (see [publish](#without-write-access-agit)): its topic is then
  the branch. It
  fetches that head and reads its `swl.toml`. The workspace is `DIR`
  (default `<workspaces>/<consumer branch>`): the consumer on its branch, tracking the
  remote's, and for each entry `[inputs.<path>] repo, mr` the checkout
  `<repo>@<last segment of path>` (`common/zwanenzang` gives
  `zwanenzang@zwanenzang`): on an open MR's head branch, or detached at a
  merged MR's merge commit. A checkout of an AGit MR (the consumer's or an
  entry's) goes on a local branch named after its topic, at the MR head
  (fetched by its pull ref), without an upstream, so that `publish` pushes
  to the MR again; a rerun moves it to the MR's current head as for a
  branch. A closed or unknown MR is an error, before
  anything is added. A nested entry's override passes through its parent's
  checkout ([hop derivation](#overrides-hop-derivation)): for each input
  path above an entry (`common` above `common/zwanenzang`, and so on up)
  that has no entry of its own, it also adds `<repo>@<input>`, detached at
  the rev that the consumer's `flake.lock` at the MR head locks there, as
  CI (`swl ci env`), which overrides only the entries, leaves it; `<repo>`
  is the configured repo that the lock node's URLs name. It says so under
  the checkout's line: `added, as the override of common/zwanenzang passes
  through common, for which swan-lake#12 names no MR: detached at <rev>,
  the rev swan-lake locks, as in CI`. When it cannot (the repo is not
  configured, no URL pattern names one, or the lock has no rev there of
  its own), the layout's refusal (`zwanenzang@zwanenzang would override
  nothing: …`) is followed by the checkout the workspace needs: `the
  override of common/zwanenzang passes through common, for which
  swan-lake#12 names no MR: the workspace needs the checkout
  swan-lake-common@common, detached at <rev>, the rev swan-lake locks,
  which swl start adds once swan-lake-common is in the swl config (a
  [repos.swan-lake-common] table)`. When the layout passes all the same
  (the nested entry's checkout overrides another input too), the run goes
  on with that as a warning, `swl start: warning: the override of …`: the
  workspace is not as in CI. Such a checkout, with no MR, is in the
  rev the consumer locks: `status` shows `no MR needed`, `land` leaves it
  alone, and `ws remove` and `ws prune` drop it like any detached
  checkout, its rev recorded ([Where a checkout came
  from](#where-a-checkout-came-from)). A merge commit or locked rev that
  the repo's source does not have after the fetch stops the run before
  anything is added: `<checkout>: the rev <rev> that swan-lake locks is not
  in <source> yet; rerun without --no-fetch` with `--no-fetch`, else `…,
  nor on a branch of <remote>: fetch it there, then rerun` (for a merged
  MR, `the merge commit <rev>`). Then `env`, `direnv allow`, the `cd` hint and
  `$SWL_CD_FILE` as above; rerunnable likewise, but an existing checkout
  is kept only when it is at the MR head (or ahead of it), and else moved
  there or refused:
  - One on the MR's branch, or detached for a merged MR, whose HEAD does
    not contain the MR head (`<remote>/<branch>` after the fetch, or the
    merge commit),
    with no uncommitted or untracked files and no commits of its own (each
    on a branch of the base remote, the same patch as one on its remote
    branch, or in the remote commit it came from, see [Where a checkout
    came from](#where-a-checkout-came-from)), is moved to it and said so:
    a fast-forward when it is only behind (`<checkout>: moved from <old> to
    <new>, a fast-forward`), else a reset (`moved from <old> to <new>: the
    MR was force-pushed`; for a detached one, `…, the MR's merge commit`,
    or `…, the rev the consumer locks` for a parent's checkout added as
    above); the MR head is recorded for it.
  - One that is dirty, or holds commits of its own, stops the run, nothing
    changed, naming them with how to keep or drop them. When its MR was
    force-pushed from elsewhere (the recorded commit is not in
    `<remote>/<branch>`), only the commits not in that recorded commit are
    named: keep them with `git -C <checkout> rebase --onto
    <remote>/<branch> <recorded> <branch>`, then `swl publish`; drop them
    with `swl ws remove --force`, then `git -C <source> branch -D
    <branch>`. A bare `swl publish` would push the superseded commits back.
  - One on another branch than the MR's, or detached for an open MR (a
    parent's checkout added as above, once the MR names an MR for it),
    stops it too (`<checkout> is on <other>, not on <branch>, the branch of the
    MR: git -C <checkout> switch <branch>, or swl ws remove the workspace,
    then rerun`). One on a branch while its MR merged (the target is the
    merge commit) is kept as it is.
  - A parent's checkout added as above that is ahead of the rev the
    consumer locks is kept too, but said so, as CI uses that rev: `kept,
    detached at <head>, ahead of <rev>, the rev the consumer locks, which
    CI uses; not changed`.

  `land --from` reuses the workspace through `start --from`, so the same
  applies to it. Plain `start` keeps existing checkouts as they are.

  Common's MR of a running experiment is joined with its consumers, not as
  common alone: see [Joining a running
  experiment](#joining-a-running-experiment).

- `ws add NAME [--branch B | --detached] [--no-fetch] [--no-env]` runs `git worktree add`
  in the repo's configured source, which can be a bare repository or a main
  checkout.
  - First it fetches the source's remote that the `base` names (`origin` for
    `origin/master`) with `git fetch --prune`, so that the new worktree
    starts at the current base and no branch deleted there is joined. A
    base without a remote prefix is not fetched. `--no-fetch` skips the fetch
    for offline work; a failed fetch is an error, not a stale base.
  - The worktree is on the branch B: `--branch B`, else the workspace's
    branch, also with `--workspace` from elsewhere: the branch its
    checkouts on a topic branch (not detached, not on their base branch)
    are all on, as `swl start --branch B` and `start --from` leave them;
    else, with none or several, its directory name lower-cased, the branch
    `swl start` makes (a name that is no valid branch name is refused).
    `status` and `ls` take the workspace's branch so too. When another
    worktree holds that default B, the refusal below also names the ways
    to add the checkout off it: `--detached`, or `--branch <branch>`. An existing local B is checked out, fast-forwarded
    first when it is strictly behind `<remote>/B`; else B is created at
    `<remote>/B` with that upstream, to join a published branch; else B is
    created at `base` without an upstream. With `--detached` (which
    `--branch` conflicts with), the worktree is detached at `base` instead,
    for a checkout that is only built against.
  - A shared checkout (`<repo>@<input>`) whose branch B is then behind its
    base is added all the same, with a warning: `swl ws add: warning:
    <checkout>: B is behind <base> by N; rebase it onto <base> (swl refresh
    does, once its MR is open)`, and, when the base moved `flake.lock` since
    the merge base, `<base> moved flake.lock since the merge base (a bump or
    a landing)` before the advice. Until it is rebased, the dev shell and CI build it
    against the old base and its old lock. `start` warns likewise for the
    shared checkouts it adds on a branch.
  - An existing local B that has diverged from `<remote>/B` (a stale
    branch, left at its old head when the MR was rebased and force-pushed)
    is reset to `<remote>/B`, and said so (`swl ws add: reset the branch B
    of <source> from <old> to <remote>/B at <new>: …`), only when none of
    its commits would be lost: each is on a branch of the remote it fetched
    (`<remote>/*`; other remotes, not fetched, do not count), or its change
    is on `<remote>/B` (the same patch, as `git cherry` tells it: a plain
    rebase; an empty commit is never the same patch), or it is in the
    remote commit recorded for B (see [Where a checkout came
    from](#where-a-checkout-came-from)): so a branch that swl joined or
    pushed is reset whatever the rebase made of its commits (`…: it had
    diverged, and its MR was force-pushed from elsewhere, and its commits
    came from the remote`). With `--no-fetch`, that is judged by the
    `<remote>/*` refs the source already has. Otherwise it is refused,
    naming the commits pushed nowhere (short sha and subject), with how to
    keep or drop them; nothing is reset. When the recorded commit is not in
    `<remote>/B` (the MR was force-pushed from elsewhere), those are the
    commits not in it, and the ways are `git rebase --onto <remote>/B
    <recorded> B` in a checkout of B, then `swl publish`, or `git -C
    <source> branch -D B`. A branch without a record (made by an swl
    without it) whose commits were amended, or rebased with conflicts
    resolved, before the force-push is refused: their patches differ.
    Other worktrees are not touched: B is checked out in none (see below).
    When B is at `<remote>/B`, or fast-forwarded or reset to it, that
    commit is recorded for B; so is the commit that a branch created from
    `<remote>/B` starts at, and the revision of a checkout added detached at
    one (a merged MR's merge commit, for `start --from`).
  - A worktree that stands in the way, registered at the checkout's
    directory or holding the existing branch B, but whose directory is gone
    (a workspace removed by hand with `rm -rf`), is pruned first: `git
    worktree remove <path>` in the source drops just that registration, and
    says so with its full HEAD sha (`swl ws add: pruned the worktree <path>
    (branch B at <sha>) of <source>, whose directory is gone (git worktree
    remove)`; `(detached at <sha>)` for a detached one). A detached one's
    commits pushed nowhere (as for the reset above, but with no remote
    branch to compare patches with, and the remote commit recorded in its
    worktree's git directory counting as pushed) are kept first: on the new branch
    `swl-kept/<workspace>-<checkout>` of the source, named in that message
    with the commits and the `git branch -D` that drops them; it refuses,
    pruning nothing, when that branch exists already or is not a valid
    name. Only those: nothing is pruned when nothing stands in the way,
    other registrations whose directories are gone (a worktree moved, or
    on media not mounted) are left alone, a locked one whose directory is
    gone still refuses (`branch B is already checked out at <path> (locked:
    git worktree unlock it, or remove it)`; git's `is a missing but locked
    worktree` at the checkout's directory), and a worktree whose directory
    exists, locked or not, refuses as below. `start`, `start --from` and
    `land --from` add their checkouts the same way.
  - An existing branch B checked out in a worktree whose directory exists
    (another workspace's checkout, say), locked or not, is refused; nothing
    is added. The error says whether that worktree is clean (`git status
    --porcelain` shows no changes and no untracked files, but swl's
    generated `.envrc.local`; ignored files do not count), or that it
    `could not be read (…)` when `git status` fails there; where B is
    against `<remote>/B`, as the refs say after the fetch, or with
    `--no-fetch` as the refs already known say (`at`, `ahead of … by N`,
    `behind … by N`, `has diverged from … (ahead by N, behind by M)`, `not
    on <remote>`, or `could not be compared with <remote>/B`; nothing when
    the base names no remote); and the command that frees B, its path
    shell-quoted when needed, which works in a locked worktree too.
    Detaching loses nothing: B keeps its commits, and uncommitted changes
    stay in that worktree; when its state could not be read, the hint says
    to check that worktree first. swl never detaches it or takes B over
    itself:

    ```
    swl: branch sl-0052-x is already checked out at /ws/SL-0052-x/swan-lake-common@common: that worktree has uncommitted or untracked files, and sl-0052-x is ahead of origin/sl-0052-x by 1
    to free it: git -C /ws/SL-0052-x/swan-lake-common@common switch --detach (the branch keeps its commits; uncommitted changes stay in that worktree: commit them first to have them on sl-0052-x)
    ```

    `start`, `start --from` and `land --from` refuse likewise.
  - Before the worktree is added (but after the fetch), a misnamed checkout
    (see [Workspace layout](#workspace-layout)) among the checkouts there
    and the one added, with its `flake.lock` where it would start, is
    refused, as by `start`, when it is the one added or the one whose lock
    leaves it overriding nothing (`swl: swan-lake-common@extra would
    override nothing: no checkout locks swan-lake-common as extra
    (nixos-config locks it as common); name the checkout
    swan-lake-common@common`); also with `--no-env`. A misnamed checkout
    that is there already and not involved is left to `env`'s warning.
    With no consumer in the workspace a shared checkout is not judged:
    `env` warns once a consumer is added.
  - Then it runs `env` for the workspace, unless `--no-env`, or while the
    workspace has no consumer checkout yet. When `env` refuses (a
    hand-written `.envrc.local`), the checkout is still added; fix it and
    rerun `swl env` (`--force` replaces the file).
- `ws remove [WORKSPACE] [--workspace NAME|TICKET|PATH] [--force] [--no-fetch]`
  drops a workspace that is abandoned, or that is to be joined afresh
  (`start --from`, `land --from`); it is the supported way, rather than `rm
  -rf`, which leaves the sources with the worktrees registered and the
  local branches (see [Recovering from a workspace removed by
  hand](#recovering-from-a-workspace-removed-by-hand)).
  - First it fetches each source's base remote, as `ws add` does, and
    checks every checkout before removing any: it must be a linked worktree
    of its repo's configured source, there and not through a symbolic link,
    not the source's main working tree, and not locked, else nothing is
    removed (`.envrc.local` included). A checkout with uncommitted changes
    or untracked files (but swl's generated `.envrc.local`; whatever
    `status.showUntrackedFiles` says), or with commits pushed nowhere, is
    listed with why, commits by short sha and subject; then nothing is
    removed and it fails, unless `--force`. Pushed means as for `ws add`'s
    reset: on a branch of the base remote that this run fetched, the
    same patch as one on the checkout's remote branch (never for an empty
    commit), or in the remote commit recorded for the checkout's branch,
    or for a detached one in its worktree (see [Where a checkout came
    from](#where-a-checkout-came-from)): a checkout joined from an MR that
    was then force-pushed from elsewhere is neither held nor has its branch
    kept, also with `--force`. When it has commits of its own on top, only
    those are named, with how to keep or drop them, as `start --from` names
    them. Commits pushed nowhere do not keep a checkout without
    uncommitted changes or untracked files, on a branch gone from the base
    remote, whose base is known, when the branch merged rebased, by the rule
    of `ws prune` below: its MR, on the forge, merged, and the base has the
    same patch of each of its commits. Otherwise, for such a checkout, why
    not follows the commits (`MR <repo>#<n> merged but <k> local commits
    not in <base>`, `MR <repo>#<n> merged but HEAD has merge commits not in
    <base>`, `… its MR <repo>#<n> is open` or `… is closed without
    merging`, `… <repo> has no MR of <branch>`, or, the forge not asked,
    `its base <base> is not known here`); a forge that cannot be asked
    keeps it, said so.
    `--no-fetch` skips the fetch and does not ask the forge, and then
    judges by the refs the source already has, which can be stale: a
    branch deleted on the forge still counts as pushed, and one merged
    rebased is kept. Ignored files do not keep a checkout (as for
    `ls`'s `removable`); those it deletes are listed (`deleting the ignored
    files of <checkout>: …`), but for swl's generated `.envrc.local`,
    direnv's `.direnv/`, `result*` links and `.swl`.
  - Then per checkout: `git worktree remove` from its source (`git worktree
    remove --force` with `--force`), after the generated `.envrc.local` is
    deleted. Without `--force`, a checkout whose HEAD, branch or files
    changed after it was checked is kept, and the run stops there (`stopped
    at <checkout>: …`; the checkouts removed before it are said so). Then
    its branch, `git branch -D` in the source, when the branch's commits are
    all pushed. A branch merged rebased (above) goes too, also with
    `--force`, from the HEAD that was checked only (`git update-ref -d`,
    said so: `deleted the branch <branch> of <repo> (was <sha>): <repo>#<n>
    merged it rebased`); one that moved meanwhile is kept, said so. Any
    other branch with commits pushed nowhere (only with `--force`) is
    kept, and said so, with the `git branch -D` that drops it. So are a
    detached checkout's commits pushed nowhere, with `--force`: on the new
    branch `swl-kept/<workspace>-<checkout>` of its source, said so with
    the full sha (`kept the commits of <checkout>, detached at <sha>, on the
    branch swl-kept/…`); the run refuses up front, removing nothing, when
    that branch exists already.
  - Last `.swl` and the directory go; a directory with other files is kept,
    and said so.
  - Run from inside the workspace (a checkout included), it works the same;
    it says that the current directory was in the workspace, to `cd` out of
    it, and, the workspace removed, writes the directory that held it to
    `$SWL_CD_FILE` (see `hook`).

  ```
  swl ws remove: workspace /ws/SL-0005-rm
  ├─ removed /ws/SL-0005-rm/swan-lake
  ├─ deleted the branch sl-0005-rm of swan-lake: its commits are on remote branches
  ├─ removed /ws/SL-0005-rm/swan-lake-common@lib
  ├─ deleted the branch sl-0005-rm of swan-lake-common: its commits are on remote branches
  └─ removed /ws/SL-0005-rm
  ```
- `ws prune [--dry-run] [--no-fetch]` removes every workspace below the
  repos config's `workspaces` directory that holds nothing that is not in
  its bases, so that landed workspaces need no cleanup by hand; the others
  are kept, each named with why (`keeping <workspace>: <checkout>: <why>`).
  `ls` marks the same workspaces `removable`, and `land` removes a landed
  checkout by the same rule.
  - First it fetches (and prunes) each checkout's base remote, each source
    once, as `ls` does; `--no-fetch` skips that and does not ask the forge,
    judging by the refs already known.
  - An entry of the workspaces directory that is a symbolic link is kept,
    not followed. Otherwise a workspace goes when it has checkouts and
    every one of them:
    - is of a repo in the repos config, and a linked worktree of its
      configured source, there and not through a symbolic link, not the
      source's main working tree, and not locked (as for `ws remove`);
    - shows no changes and no untracked files in `git status --porcelain`,
      but swl's own generated `.envrc.local` (the one with the generated
      marker, as swl writes it, also where git does not ignore it). Ignored
      files do not count: they are deleted with the checkout, as git
      ignores them for a reason, and named (`deleting the ignored files of
      <checkout>: …`), but the generated `.envrc.local`, `.direnv/`,
      `result*` links and `.swl`. So a hand-written `.envrc.local` that
      git ignores (a global ignore, say) is deleted too. An ignored entry
      that holds a git repository (a `.git` at any depth) keeps the
      checkout, as its commits would go with it;
    - has its HEAD in its base (`no change` or `landed` in `status`; a
      checkout detached at the base too), its branch gone on the remote or
      in the base, and its branch merged into its upstream when that ref
      exists, as `git branch -d` requires (`<branch> is not merged into its
      upstream <upstream>, so git branch -d would refuse it`);
    - or, for a branch that was rebased before it landed, its HEAD not in
      its base but: its branch gone on the remote, its MR (of the branch
      into the base's branch, looked up on the forge in any state, also
      once the branch is deleted, see [Forge access](#forge-access))
      merged, no merge commits in `<base>..HEAD` (`git cherry` does not
      compare them), and every commit of HEAD not in the base matched by a
      patch-equivalent one there (`git cherry <base> HEAD` shows `-`), but
      an empty commit, which matches none; a commit in the remote commit
      recorded for the checkout (the MR head it was joined at or pushed,
      see [Where a checkout came from](#where-a-checkout-came-from)) needs
      no match, nor counts as a merge commit, so that a clean checkout
      whose commits all came from the MR goes once the MR merged, however
      it was rebased and force-pushed. A forge that cannot be asked
      (also with `--no-fetch`) keeps it, said so; so does an MR open or
      closed without merging, and so do commits without an equivalent
      (`MR <repo>#<n> merged but <k> local commits not in <base>`);
    - or, detached, its HEAD not in its base but in the remote commit
      recorded for it (a merged MR's merge commit that a force-push of the
      base dropped): its commits all came from the remote, and there is no
      branch to delete.
  - Then per checkout, when it is still as it was judged (its HEAD, branch
    and files; else it is kept, said so, for a rerun): a branch merged in
    its base is deleted first with `git branch -d`, the checkout detached at
    its base; a branch that git refuses to delete keeps its checkout
    (switched back to it), and the workspace stays. Then the generated
    `.envrc.local` goes, and, the checkout checked once more, the worktree
    with `git worktree remove` from its source, its ignored files with it.
    A branch merged rebased goes after its worktree, in the source, and
    only from the HEAD that was judged (`git update-ref -d`, as `git branch
    -D` would delete it, said so); one that moved meanwhile is kept, said
    so. A deleted branch is said so with its short sha (`(was <sha>)`).
  - When every checkout is removed, `.swl` and the directory go. A
    directory with other files (anything but its checkouts and `.swl`) is
    kept, said so with them (`removed its checkouts, kept <dir>, which has
    other files: …`), and is never emptied.
  - Last, in each configured source that exists: a workspace checkout that
    is a worktree of it but registered elsewhere (its workspace was moved
    or renamed below the workspaces directory) is reattached with `git
    worktree repair`, said so, so that it is removable on the next run;
    then each registration whose directory is gone is dropped as `ws add`
    drops one (see `ws add` above): a detached one's commits pushed nowhere
    are kept on the branch `swl-kept/<workspace>-<checkout>` first, said
    so; one it cannot keep so (that branch invalid or taken) is left
    registered, with a warning. Its failures are only warnings. Run from
    inside a workspace that it removes, it says to `cd` out of it and
    writes the workspaces directory to `$SWL_CD_FILE` (see `hook`).
  - `--dry-run` says what it would remove (`would remove …`) and removes
    nothing (the fetch, unless `--no-fetch`, still updates the
    remote-tracking refs); it neither reattaches nor drops registrations.

  ```
  swl ws prune: workspace /ws/SL-0001-landed
  ├─ deleted the merged branch sl-0001-landed of swan-lake (was 6f3c0a1d2b4e)
  ├─ removed /ws/SL-0001-landed/swan-lake
  ├─ deleted the merged branch sl-0001-landed of swan-lake-common (was 0d9e8a7b6c5f)
  ├─ deleting the ignored files of swan-lake-common@lib: build/
  ├─ removed /ws/SL-0001-landed/swan-lake-common@lib
  └─ removed /ws/SL-0001-landed
  swl ws prune: keeping SL-0002-dirty: swan-lake: uncommitted or untracked files:  M value.txt
  swl ws prune: keeping SL-0004-unmerged: swan-lake-common@lib: HEAD da06bf6214e3 is not in origin/master
  swl ws prune: removed 1 workspace, kept 2
  ```
- `env` writes each consumer's `.envrc.local` and `<ws>/.swl/bin/{nix,nh,deploy}`,
  and roots the swl they exec (see [Generated files](#generated-files)).
  It writes only files whose content changes, so that direnv does not reload
  needlessly. It refuses to replace a `.envrc.local` that it did not write
  (without the generated marker line) unless `--force` is given. It prints the
  overrides per consumer, and warns when a consumer's `.envrc` does not source
  `.envrc.local` into `use_flake_args`. It warns of each misnamed checkout,
  with the fix (`swl env: warning: …`, see [Workspace
  layout](#workspace-layout)), and still writes every file. Rerun it after
  adding or removing checkouts, or after a checkout's `flake.lock` changes.
- `status [--no-fetch]` shows where the workspace's change stands; see
  [Status](#status).
- `ls [--no-fetch]` shows all work in progress: a line per workspace, the
  consumers whose locked experiment of common (`common-next…`) is behind
  their locked common, those whose locked common is behind its promotion
  branch, and the forge's open MRs that no workspace holds;
  see [Ls](#ls).
- `views [--no-fetch]` keeps the views current: the read-only checkouts on
  `master` that the config's `view` keys name (see [Config](#config)), such
  as the umbrella's `nixos-config` or `swan-lake`. Repos without `view` are
  left out. For each view, in the order of the repo names:
  - First, whatever becomes of the view, it sets swl's merge driver (see
    [Version](#version)) in the repo-local git config of the repo's
    `source`, which the view and every workspace worktree of it share:
    `merge.swl-version.driver` to `swl merge-driver version %O %A %B`
    (`swl` from `PATH`, no store path) and `merge.swl-version.name`, each
    only when it differs (`set the merge driver swl-version in the git
    config of <source>`), so a second run sets nothing. Interim until
    SL-493.
  - A missing path, or one that is not the top of a git checkout, is
    skipped with a warning. So is a view on another branch than `master`,
    detached, or with uncommitted changes to tracked files (untracked files
    do not count).
  - Then it fetches the remote that the repo's `base` names (`origin` for
    `origin/master`) in the view's repository, once per repository: for a
    worktree of the source, that is the source. `--no-fetch` skips it.
  - Then `git merge --ff-only <base>`. It never rebases: a `master` with
    commits that are not on the base (ahead or diverged) is skipped with a
    warning, naming how many. A view at the base is up to date, and said
    so.

  A section per view, closed by its outcome:

  ```
  swl views: nixos-config
  └─ fast-forwarded /home/binarin/personal-workspace/swan-lake-umbrella/nixos-config from 4f5d3c028d43 to 8ab4ff130b05 (origin/master)
  swl views: swan-lake
  ├─ set the merge driver swl-version in the git config of /home/binarin/personal-workspace/bare-repos/swan-lake.git
  └─ skipped /home/binarin/personal-workspace/swan-lake-umbrella/swan-lake: it has uncommitted changes
  ```

  A skipped view is left as it is. Exit status: 0 when every view is up to
  date, fast-forwarded or skipped with a warning, 2 on errors (a fetch or
  merge that fails, or a git config that cannot be set; the other views
  are still done). `land` and `bump` run it quietly at the end of a
  successful run (see [Landing](#landing) and [Bump](#bump)), without the
  git config.
- `ws clone [REPO...]` sets up the sources and views of the named repos of
  the config, or of every one without a name, from the config alone (see
  [Config](#config)): a machine needs only `repos.toml`. For each repo, in
  the order of the repo names:
  - A missing source is cloned from the repo's `remote_url`, with the
    remote that its `base` names (`origin` for `origin/master`): `git clone
    --bare`, or, when the source is also the repo's `view`, a checkout on
    `master`. Then, as for an existing source, the rest of this list. A
    missing source without `remote_url` is an error.
  - The source fetches into remote-tracking branches: without the fetch
    refspec `+refs/heads/*:refs/remotes/origin/*`, it is added. When it was
    added, the source is new or the base is not known, `git fetch --prune
    origin` follows, then `git remote set-head origin --auto` (so
    `origin/HEAD` names the remote's default branch). A new bare source
    keeps `master` as its only local branch: the other local branches that
    `git clone --bare` copies are deleted. An existing source's branches
    are left alone (the workspaces' branches are among them).
  - Each `git_config` key whose repo-local value differs is set with `git
    config --local --replace-all`; the worktrees share it.
  - A missing `view` (not the source itself) is made as a worktree of the
    source on `master`: the local branch, else a new one at the base.
  - A local `master` without an upstream (no `branch.master.merge`, as
    `git clone --bare` leaves it) gets the base as its upstream
    (`branch.master.remote origin`, `branch.master.merge
    refs/heads/master`), so that a plain `git pull` works in the view. One
    already set is left alone. `start`, `ws add` and `bump` do not check
    it.

  An existing view is left as it is (`swl views` keeps it current), and so
  is a source that needs none of this (`<source> is set up already`). So
  a second run changes nothing. A section per repo:

  ```
  swl ws clone: beaking-cove
  ├─ cloned https://forgejo.lynx-lizard.ts.net/binarin/beaking-cove into /home/binarin/personal-workspace/bare-repos/beaking-cove.git
  ├─ set remote.origin.fetch +refs/heads/*:refs/remotes/origin/*
  ├─ fetched origin
  ├─ kept master as the only local branch, dropped 2 other(s)
  ├─ set origin/HEAD to origin's default branch
  ├─ set git config user.email "…"
  ├─ made the view /home/binarin/personal-workspace/swan-lake-umbrella/beaking-cove, a worktree of the source on master
  ├─ set the upstream of master to origin/master
  └─ set up /home/binarin/personal-workspace/bare-repos/beaking-cove.git
  swl ws clone: swan-lake
  └─ /home/binarin/personal-workspace/bare-repos/swan-lake.git is set up already
  ```

  Exit status: 0 when every repo's source is set up, 2 on errors (an
  unknown repo, a clone or fetch that fails, a base not known after the
  fetch, an existing source that is no repository or lacks the base's
  remote; the other repos are still done).

  `start` (also with `--from`), `ws add` and `bump` check the sources they
  use first, and refuse, writing nothing, one that `ws clone` would change
  or make: missing, not a repository, without the fetch refspec of its
  base's remote, with its base not known, or with a configured
  `git_config` value differing from its repo-local one. `start` and `ws
  add` check the repos of their checkouts (`start --from`, the consumer's
  first), `bump` every configured repo. Each problem is a line with its
  fix; the check never repairs, since every workspace shares the source:

  ```
  swl: beaking-cove: its source /home/binarin/personal-workspace/bare-repos/beaking-cove.git does not fetch origin's branches into remote-tracking branches (remote.origin.fetch has no +refs/heads/*:refs/remotes/origin/*), so its base origin/master does not follow origin; fix: swl ws clone beaking-cove
  ```

  A `git_config` difference also names the `git -C <source> config <key>
  <value>` that fixes it alone. A base that names no remote of the source
  is not checked; the commands say so in their own way.
- `hook zsh|bash` prints, on stdout, the shell function `swl` for an
  interactive shell, to be loaded with `eval "$(swl hook zsh)"` (or `bash`)
  in its rc file; `homeModules.swl` adds that line to home-manager's zsh and
  bash init. Any other shell is a usage error. The function runs `command
  swl` from `PATH` with its arguments, with `SWL_CD_FILE` set to a new
  temporary file (`mktemp` in `$TMPDIR`, else `/tmp`). When swl succeeds and
  has written a directory to that file, the function changes to it; it
  removes the file either way and returns swl's exit status (or, when the
  `cd` fails, that of `cd`). `set -e`, zsh's `ERR_RETURN` or an ERR trap
  in the shell do not stop it before it removes the file. When `mktemp`
  fails, it runs swl with `SWL_CD_FILE` empty and does not change
  directory. A call interrupted with Ctrl-C can leave the file behind.

  The `SWL_CD_FILE` protocol: a command that leaves the shell somewhere
  else writes that directory's absolute path to the file named by
  `$SWL_CD_FILE`, as the file's only content (no newline), when the variable
  is set and not empty, and only on success. `start` (also with `--from`)
  writes the first consumer's checkout, the one its `cd` hint names; `cd`
  the directory it selects (below); `land`
  (also with `--from`), `ws remove` and `ws prune`, when they removed the
  workspace that held the current directory (they say `cd out of it`),
  write the directory that held it, the workspaces directory. Without the
  variable (or with it empty) nothing is written; a failure to write is a
  warning.
- `cd [<workspace> [<checkout>]]` selects a directory for the function to
  change to, from any directory. `<workspace>` is a selector as above
  (name, ticket or path; several matches are an error listing them), its
  root the result; `<checkout>` one of its checkouts, by exact name or
  unique prefix (`swan-lake-common` finds `swan-lake-common@common`).
  Without arguments, fzf picks among every workspace below the workspaces
  root and each of its checkouts: a line `<workspace>` or
  `<workspace>/<checkout>`, the latter with its branch (or `detached`) in a
  second, tab-separated column. With `SWL_CD_FILE` set the absolute path
  goes there, else on stdout, so `cd "$(swl cd)"` works without the
  function. fzf not on `PATH` is an error (exit 2); a pick cancelled (fzf's
  exit 130, or 1 with nothing picked) exits 130 and writes nothing.

`publish`, `check`, `ci env`, `finalize`, `land` and `refresh` are
described under [Manifest and landing](#manifest-and-landing), `bump` under
[Bump](#bump), `promote` under [Promote](#promote).

### Recovering from a workspace removed by hand

A workspace directory removed with `rm -rf` leaves two things in each source
(bare repo): its worktrees stay registered, holding their branches (`swl
land --from swan-lake#61` then failed with `branch … is already checked out
at <gone path>`), and its local branches stay where they were, which after
the MR was rebased and force-pushed is a stale, diverged head (that `land`
then asked to merge or rebase). `start`, `start --from`, `land --from` and
`ws add` prune such a worktree and reset such a branch when they join (see
`ws add` above), and `ws remove` is the way to drop a workspace. With an
swl that does not (one whose `--version` prints a version number below
0.10.0), by hand, in each source of the workspace's checkouts:

```sh
git -C <source> worktree prune                         # forget worktrees whose directories are gone
git -C <source> log --oneline <remote>/<branch>..<branch>   # what only the local branch has
git -C <source> branch -D <branch>                     # drop the stale branch, joining creates it anew
# or keep the name and move it: git -C <source> branch -f <branch> <remote>/<branch>
```

### Where a checkout came from

swl records in the source which remote commit a checkout came from, so
that a branch or a detached checkout that it put on commits of the forge is
not taken for work pushed nowhere once the MR is rebased and force-pushed
from somewhere else. Such a rebase can redo a commit with other content,
or change its patch, and then `git cherry` matches neither with the new MR
head.

- For a branch: the config key `branch.<branch>.swlRemote` of the source,
  a full sha. `git branch -D` drops it with the branch, and `git branch -m`
  moves it; swl drops it itself when it deletes a branch merged rebased
  with `git update-ref -d`.
- For a detached worktree: the file `swl-remote` in the worktree's own git
  directory (`<common git dir>/worktrees/<id>/`), which goes with the
  worktree.

It is written when swl puts a checkout on a remote commit: `ws add`,
`start`, `start --from` and `land --from` creating a branch from
`<remote>/<branch>`, finding an existing branch at it, fast-forwarding or
resetting one to it, or adding a checkout detached at a revision; when
`start --from` or `land --from` moves a joined checkout to the MR head;
after each push that swl makes to an MR branch (`publish`, `land`'s push of
the landing commit, `refresh`'s push of a rebased branch, `experiment
start`, `experiment promote`), for the local branch when it is at the
pushed head; and by `start`, `land`, `ws remove` and `ws prune` after their
fetch (not with `--dry-run`, nor `--no-fetch` for the last two), for each
checkout on a branch whose remote-tracking branch contains its HEAD: its
HEAD, which the local branch keeps from garbage collection once the remote
branch is gone (a record that contains HEAD already stays). `status` and `ls` only read it. A record whose commit is not
in the repository (garbage-collected) is no record.

The rule: a commit is pushed when it is on a branch of the base remote that
the command fetched, when its change is on the checkout's remote branch
(the same patch), or when the recorded commit contains it. When the
recorded commit is not in `<remote>/<branch>` any more, the MR was
force-pushed from elsewhere: `ws remove` drops the checkout and its branch,
`ws add` resets the branch, `start --from` and `land --from` move the
checkout, `ws prune` removes it once the MR merged, the commits of a
detached one get no `swl-kept/…` branch, and `status` says `MR
force-pushed elsewhere`. Commits on top that are not in the recorded commit are the
checkout's own: they are still held, named alone, with the ways to keep or
drop them, never a bare `swl publish` (which would push the superseded
commits back):

```sh
git -C <checkout> rebase --onto <remote>/<branch> <recorded> <branch>   # keep them on the MR head
swl publish <consumer>
swl ws remove --force; git -C <source> branch -D <branch>              # or drop them
```

Pushes and pulls outside swl leave the record as it is: what they brought
counts by the other rules only, so nothing is lost, but such a branch may
be held. Branches and worktrees from an swl without the record have none
and keep the other rules: a stale branch of such a join, whose MR was then
rebased so that `git cherry` matches its commits no more, is held by `ws
remove`, and refused by `ws add`, `start --from` and `land --from`. Drop it
once by hand, after checking that it holds nothing of your own:

```sh
git -C <source> log --oneline <branch> --not --remotes=<remote>   # its commits on no remote branch
git -C <source> branch -D <branch>                                # once no worktree has it checked out
```

### Joining a running experiment

`swl start swan-lake-common#<MR>` (or `--from`) of common's MR of a
running experiment (see [Experiment](#experiment)) that a configured
consumer's base locks does not give common alone. The workspace, named
after the branch as for any join, holds each consumer whose base locks it,
on the workspace's branch (new at its base), and one
`swan-lake-common@<input>` checkout on the experiment's branch, named
after the input that locks it (`common-next`): only that checkout
overrides the input, so the consumers' machines build against the
experiment. It says so first: `swan-lake-common#<MR> is the running
experiment common-next of swan-lake: its consumers, and
swan-lake-common@common-next on <branch>`. Consumers that lock the branch
as different inputs are refused, naming them. The workspace is for
building and inspecting the experiment; nothing is published from it:
`swl publish` refuses commits on the experiment's branch (see `swl
publish` under [Manifest and landing](#manifest-and-landing)), and fixes
go to master (see [Experiment](#experiment)).

`swl start NAME` without a consumer is refused; when `NAME` (or
`--branch`) is a running experiment's branch, the refusal names the join:
`…; <branch> is the running experiment common-next of swan-lake: to build
or inspect it, swl start swan-lake-common#<MR>`.

## Progress output

The multi-step commands (`land`, `bump`, `promote`, `refresh`, `publish`,
`finalize`, `ws remove`, `ws prune`, `ws clone`, `views`) print their progress as a tree, as the run goes on: a section
per repo, MR or phase, headed `swl <cmd>: <name>`, its steps nested below.
A `swl bump` that bumps common and opens the consumers' bump MRs:

```
swl bump: common
├─ up to date: disko, emacs-niri-awareness, emacs-overlay, emacs-tramp-rpc, flake-parts,
│  home-manager, import-tree, llm-agents, nixpkgs, nixpkgs-unstable, omnidiff, sops-nix
├─ zwanenzang 11a574392516 -> e40d4498c7c3 (the default branch)
├─ relock zwanenzang on master at 4f5d3c028d43 commit "swl: bump zwanenzang" and push it to origin's master (fast-forward)
├─ pushed 8ab4ff130b05 to master: swl: bump zwanenzang
├─ swan-lake-current at 4f5d3c028d43 gets 1 commit(s):
│  8ab4ff1 swl: bump zwanenzang
├─ promote swan-lake-common master
│  git -C /home/binarin/personal-workspace/bare-repos/swan-lake-common.git push origin 8ab4ff13…:refs/heads/swan-lake-current
├─ promoted swan-lake-current to 8ab4ff130b05
│  https://github.com/binarin/swan-lake-common.git swan-lake-current does not have 8ab4ff130b05 yet; checking again in 10s
╵
swl bump: nixos-config
├─ push nixos-config's bump of common to 8ab4ff130b05 as origin's swl-bump-common
├─ open the bump MR "swl: bump common to 8ab4ff130b05" of nixos-config
├─ request the merge of nixos-config#372 at 23f6f85ddb3a (fast-forward only, when its checks succeed, deleting its branch)
└─ waits for nobody: nixos-config#372 waits for CI, then it merges (merge when checks succeed); rerun swl bump
swl bump: swan-lake
├─ push swan-lake's bump of common to 8ab4ff130b05 as origin's swl-bump-common
├─ open the bump MR "swl: bump common to 8ab4ff130b05" of swan-lake
├─ request the merge of swan-lake#58 at bae3292f4218 (fast-forward only, when its checks succeed, deleting its branch)
└─ waits for nobody: swan-lake#58 waits for CI, then it merges (merge when checks succeed); rerun swl bump
```

- A section's heading comes with its first line: one with nothing to say
  (an MR landed already) prints nothing. `land` has a section per shared
  MR and per consumer MR (`swan-lake#31`), and `workspace <dir>` for the
  removal; `bump` one for common and one per consumer; `promote` one for
  what it promotes (`swan-lake-common origin/master`); `refresh` one per MR;
  `publish` one per checkout; `finalize` one for `swl.toml`; `ws remove`
  one, `workspace <dir>`, and `ws prune` one per workspace it removes;
  `ws clone` one per repo; `views` one per view, and `land` and `bump` one,
  `views`, at their end.
- `├─ ` a step: what swl does (with `--dry-run`, `would …`) or found;
  outcomes (pushed, promoted, merged, committed, an MR opened) bold, in
  green.
- `│  ` dimmed, a detail of the step above: the command swl runs (a
  promotion's `git push`), a step's further lines (the commits a promotion
  brings), a wait (`checking again in 10s`).
- `└─ ` the section's final outcome, which closes it: what it waits for
  (`waits for the owner|anyone|nobody: …`, coloured as in `status`), what
  a dry run would do next (`dry run, nothing was written; then: …`), or
  its result.
- `╵` closes a section that the run leaves without a final outcome: it
  goes on to the next section (common, bumped and promoted, before the
  consumers; a shared MR merged before its consumer), or an error ends the
  run (on stderr, after it).
- A line drops a leading `<name>: ` that repeats its section's heading
  (`swan-lake#31: pushed …` under `swan-lake#31` reads `pushed …`); the
  wording is otherwise the same as without the tree. A long list (`up to
  date: …`) wraps at the commas before 100 columns.
- Lines about the whole run stand outside any section, prefixed `swl
  <cmd>:` as headings are: `swl bump: nothing to bump`, `swl bump: done:
  …`, `swl land: every MR of the change is merged`; also a stop that is
  not one item's (`land` with no consumer that holds a change, too many
  steps in one run).

Why not the `├─`/`└─` of a finished tree throughout: the output streams
(waits, retries, pushes that take a while), so when a line is printed it is
not known whether more lines of its section follow. A step is therefore
always `├─ `, and `└─ ` is kept for the line that the command knows to be
the section's last, its final outcome; `╵` is the end of a section that
had none. Nothing is held back to be redrawn, so each line appears as the
step happens, also in a pipe or a file.

The glyphs are Unicode box drawing, the same as `status`'s tree, also
without colour: `--color never`, `NO_COLOR` or a pipe give the same text
without escape codes. Errors and `warning:` lines stay on stderr, prefixed
and greppable: `swl bump: error: <consumer>: …`, `swl publish: warning: …`.
A step that needs attention (an input not bumped, a checkout kept) is a
step of its section on stdout, in the warning colour.
`swl start` ends with the workspace's checkouts as a tree too, each on its
branch, then the `cd` hint.

## Status

`swl status [WORKSPACE] [--workspace NAME|TICKET|PATH] [--no-fetch]` for a workspace, and
`swl status CONSUMER#MR [--no-fetch]` (or `--from CONSUMER#MR`) for a
published change without one. It prints one row per shared checkout, per `swl.toml` entry that no
checkout follows, and per consumer, as a tree per consumer:

```
swan-lake                              CI green  waits: owner  next: wait for swan-lake-common#24 (merge swan-lake-common#24)
│  HEAD 1c0ffee  sl-0060-foo  clean
│  swl.toml: common swan-lake-common#24
│  swan-lake#31: open, sl-0060-foo at 1c0ffee00000, CI green  https://forgejo.lynx-lizard.ts.net/binarin/swan-lake/pulls/31
└─ common: swan-lake-common@common     CI green  waits: owner  next: merge swan-lake-common#24
   │  input common  HEAD 72f1eec  sl-0060-foo  clean
   │  swan-lake: common locked 9477137, ahead 2, behind 0
   │  swan-lake-common#24: open, sl-0060-foo at 72f1eec824d6, CI green  https://forgejo.lynx-lizard.ts.net/binarin/swan-lake-common/pulls/24
   └─ common/zwanenzang: zwanenzang#7  promoted  waits: owner  next: swl land
         swan-lake: common/zwanenzang
         zwanenzang#7: merged as 5e1f00d9a2b4, in master; the declared source is not checked  https://forgejo.lynx-lizard.ts.net/binarin/zwanenzang/pulls/7
```

Without colour, as here, the MRs' detail lines end with their URLs; with
colour the references are links instead (see `--color` under
[Commands](#commands)).

Each consumer is a root. Under it, by input path, come the shared checkouts
that override its inputs and its `swl.toml` entries (`<input path>:
<checkout or MR>`), a nested path under its parent's row when there is one.
The entries of a shared checkout's own `swl.toml` (common's, naming a
zwanenzang MR) count as the consumer's at their nested paths
(`common/zwanenzang`), as `swl publish` writes them there.
A row under several consumers is shown in full under the first; under the
others its line says `details under <consumer>: <path>`. Rows under no
consumer follow as roots of their own; a blank line separates the roots.
The columns are aligned: the stage, `waits: <who>`, `next: <step>` (a very
long name or stage pushes its own line's columns). The glyphs are Unicode
box drawing, as in the [progress output](#progress-output), also in a pipe
or a file; this plain form is stable. On a
terminal (see `--color` under [Commands](#commands)) each row's stage and
waits are coloured by whom it waits for: the owner magenta (the next step
too), anyone yellow, nobody cyan, done (`next: -`) green, unknown red; names
are bold, glyphs and detail lines dimmed.

A row is the checkout or MR, its stage, who it waits for and the next step:
`owner` (merging, promoting, landing, requesting a merge), `anyone` (whoever works on
the change), or `nobody` (CI, a mirror, or nothing to do). The detail lines
below it are the local facts:
- `input <input>  HEAD <rev>  <branch>  clean|dirty` for a shared checkout,
  and for a consumer the same without the input (the consumer line). Dirty
  counts tracked changes only, as `git+file:` sees them.
- Under a shared checkout, one line per flake in the workspace that it
  overrides: the input path, the rev that flake's own `flake.lock` locks
  there, and HEAD ahead/behind of that rev. The checkout's base remote is
  fetched first, so that a rev that a bump locked is known.
- Under a checkout of an experiment input of common (`common-next` or
  `common-next-<label>`), also HEAD against the consumer's other inputs of
  common (`common`), as its lock locks them, and the commits of that rev
  that HEAD lacks (the newest three, `<rev> <subject>`, then `and N more`):
  `swan-lake: common locked 444cf8e, ahead 1, behind 0`, or `swan-lake:
  common locked 483b7ab, ahead 1, behind 6 (lacks: 483b7ab ssh-ca: …;
  7754b88 ssh-ca: …; 2725ee3 emacs: …; and 3 more)`. Right after an
  experiment is reset its `common-next` lock is stale; this line says how
  the branch stands against what the machines run. It is there once per
  consumer, also when the checkout overrides several of its experiment
  inputs.
- Under a consumer, its `swl.toml` entries, and the overridden inputs that
  are changed without an entry.
- An AGit MR (see [publish](#without-write-access-agit)) has no remote
  branch: for a checkout on its topic branch, its head stands for the
  remote branch's (`<repo>#N is at <rev>` when it differs from HEAD),
  fetched by its pull ref; a consumer's is found among the forge's open
  MRs by its topic. Its MR line names it `AGit <login>/<topic>`, and
  `status <consumer>#<MR>` reads its topic as the MR's branch.
- Under a consumer whose `flake.lock` locks an experiment input of common
  and common itself (as the root inputs whose sources both name
  swan-lake-common), whatever its branch: when the locked common has
  commits that the locked experiment lacks (`git rev-list --count
  <experiment>..<common>`), `common-next locked f1e12d5 is behind common
  locked 8327d67 by 3 (lacks: …)`, with the commits as above. Inputs that
  share a lock node (`common-next-x` that follows `common-next`) are one
  line, named together: `common-next, common-next-x locked f1e12d5 …`.
  Nothing when it is not behind: an experiment that merged common is ahead
  of it, as it should be. The revs are compared in common's configured
  source, fetched as a checkout's is; a rev that is not there says so
  (`common-next locked f1e12d5 against common locked 8327d67: unknown
  (f1e12d5 is not in the local repo)`), as the line of a shared checkout
  does (`locked <rev>, not in the local repo`). `--from` reads the lock at
  the MR head. This is a notice: it changes no stage or step.
- For a checkout on a branch (shared or consumer, published or not), with
  HEAD not in its base: `behind <base> by N` when HEAD lacks N commits of
  the base; with `; <base> moved flake.lock since the merge base (a bump or
  a landing)` when the base's `flake.lock` differs from that of its merge
  base with HEAD. `--from` shows the same for the MR head, and the row of
  an open entry without a checkout for its head (when the repo's source has
  it).
- Where the remote branch is, when it is not at HEAD, and what the forge says
  about the MR: open (draft), its head and CI; or merged, whether the merge
  commit is in the branch the consumer's `flake.nix` declares, and whether the
  declared source (for common the GitHub mirror) has it.
- A misnamed checkout (see [Workspace layout](#workspace-layout)), on the
  row of the checkout whose input is not overridden (`nixos-config: input
  common is locked to swan-lake-common, which is checked out here as the
  consumer swan-lake-common, so it is not overridden`), or of the shared
  checkout that overrides nothing, without the fix; the fix is in the
  warning on stderr, `swl: warning: …`, as `env` gives it. The stage, who it
  waits for and the next step are unchanged, and `ls` does not show it.

The stages, in order:

| stage | shared checkout | consumer |
|---|---|---|
| `local` | its branch is not on the remote (or detached with commits not in the base) | likewise |
| `needs publish` | the remote branch is behind HEAD, or no consumer's `swl.toml` names an MR for it, or a consumer that overrides it has no entry, or the MR was closed | the branch has unpushed commits, or an overridden input's checkout differs from the lock without an entry, or its MR was closed |
| `MR force-pushed elsewhere; behind`, `MR force-pushed elsewhere; superseded` | the remote commit recorded for its branch (see [Where a checkout came from](#where-a-checkout-came-from)) is not in the remote branch any more, which HEAD does not contain, and HEAD has no commits of its own: behind when HEAD is in the remote branch, else superseded by it | likewise |
| `pushed` | pushed, but the MR cannot be read | pushed, and no MR yet, or it cannot be read (also with the landing commit pushed) |
| `MR open`, `MR open (draft)` | the `swl.toml` entry's MR is open; a draft has a `WIP:` (or `[WIP]`) title or `draft` set, and a `WIP:` one keeps this stage whatever its CI | the MR whose `refs/pull/N/head` is the remote branch head (not looked up once that head is in the base) |
| `CI pending`, `CI failing`, `CI green` | the combined commit status of the MR head | likewise |
| `merged` | the MR is merged (its merge commit) | its branch is gone on the remote, and the MR of that branch merged without HEAD's commits outside the base (they predate a rebase): remove the workspace; common, landed as below but not promoted yet: `promote <branch>`, for the owner |
| `promoted` | the merge commit is in the declared branch on the forge (`swan-lake-current` for common; an input without a ref is promoted when merged) | common, landed as below and promoted, but not in a declared source yet: wait for it, nobody |
| `landing pushed`, `landing pushed, CI failing` | | the MR is open, and its branch has no pending `swl.toml` entries, had some (its commits since the merge base touch `swl.toml`), and changes `flake.lock` |
| `obsolete: its change is in <base>` | | the MR is open, and its change is in its base already (below): close it, for anyone (`swl land` closes it) |
| `MR stacked onto <branch>` | its open MR (the `swl.toml` entry's; without one, its pushed branch's, found by its head in the forge's list of open MRs whatever its base, or the AGit MR of its branch) merges into `<branch>`, not the base (below) | likewise, its MR by pull ref (an AGit MR's, of any base) |
| `experiment (<input> of <consumer>, …)` | common's MR, open or merged, of a running experiment, or its checkout on such a branch (below) | likewise, common's own MR as the consumer |
| `landed` | merged, and every consumer that names it in `swl.toml` has landed | the MR is merged, or closed with its change in its base (as `swl land` closes an obsolete one), or both the local and the remote branch heads are in the base, or the branch is gone on the remote (a merge deletes it) and HEAD, in the base, is the head of the branch's merged MR or has its merge commit (or, for a branch that came from the remote at HEAD, of a merged MR by its pull ref: a reused branch name, as `swl bump`'s, whose later MR the forge's lookup by branch finds); common as a consumer, its MR merged, also promoted and in the declared sources |

A checkout on a branch that diverged from, or is behind, its remote branch
is `needs publish`, next `merge or rebase onto <remote>/<branch>, then swl
publish <consumer>`, unless swl recorded the remote commit the branch came
from (see [Where a checkout came from](#where-a-checkout-came-from)) and the
remote branch no longer has it: its MR was force-pushed from elsewhere.
Without commits of its own the checkout is then `MR force-pushed elsewhere;
superseded`, next `git -C <checkout> reset --keep <remote>/<branch>` (or
`…; behind`, next `git -C <checkout> merge --ff-only <remote>/<branch>`),
which `start --from` and `land --from` do themselves; with some, it is
`needs publish`, next `its MR was force-pushed elsewhere: git -C <checkout>
rebase --onto <remote>/<branch> <recorded> <branch>, then swl publish
<consumer>`. `status` and `ls` read the record and never write it.

An open MR into another branch than its repo's base, as one stacked by hand
onto another MR's branch, is `MR stacked onto <branch>` (waits: anyone),
also an entry's row of `--from`, with a detail line `<repo>#B merges into
<branch>, not master: stacked onto <repo>#A, the MR of <branch>` naming the
open MR whose head is that branch (or `stacked onto <branch>, which no open
MR has as its head`). swl supports no stacked MRs: `publish` stops at one
and `land` leaves it out. The next step is by hand: `land <repo>#A first,
then retarget <repo>#B to master` (without an open parent, `retarget
<repo>#B to master`). Unpushed or diverged work comes first, as for any
row. A shared checkout without an entry asks for the open MRs of its
pushed branch only when its HEAD is in neither the base nor the rev its
consumers lock, and not with `--no-fetch`; a list that cannot be read is a
detail line, `open MRs of <branch>: unknown (…)`.

A shared checkout without an MR whose HEAD is in the rev each consumer
locks, or already in its base, is `no MR needed`; a consumer on a topic
branch that is not on the remote, with its HEAD in its base, is `no change`.
A consumer that is detached or on its base branch, at a commit of its base
(as `swl ws add --detached` leaves it), is `not a change (detached at
origin/master)`: it does not hold the change. A consumer that uses an
overridden checkout changed without a `swl.toml` entry (commits, or
uncommitted changes to tracked files) is neither: it is `local`, as with
commits of its own. Such a consumer, or a shared checkout that is detached
with a change, is told the command that puts it on the workspace's branch
(as `ws add` above takes it) and whether the base's remote has that
branch, followed by `, then swl publish <consumer>`. `<dir>` is the
checkout's full path; it and the branch are shell-quoted, so that the
command works from anywhere:
`git -C <dir> switch <branch> (origin has <branch> too)`, or
`(<branch> is not on origin)`, when the source has the branch;
`git -C <dir> switch --track origin/<branch> (origin has <branch>)` when
only the remote has it;
`git -C <dir> switch -c <branch> (a new branch: <branch> is not on origin)`
when neither has it. With a base that names no remote, the
remark is `(a local branch)` or `(a new branch)`. When HEAD has commits on
neither the branch it would switch to nor the base, which the switch
leaves behind, the remark adds `; HEAD's commits on neither <branch> nor
<base> stay behind: cherry-pick them onto it`. When another worktree has
the branch checked out, where `git switch` refuses it, the step names it
instead: `<branch> is checked out at <path>: move the change there, or
give this checkout a branch of its own (git -C <dir> switch -c
<branch>)`, or, when that worktree's directory is gone, `<branch> is held
by the worktree <path>, whose directory is gone: git -C <dir> worktree
prune frees it; then rerun swl status`. For a consumer at its base that is
not on the workspace's branch, `status` asks the forge for that branch's MR in the
consumer's repo (`GET /repos/{owner}/{repo}/pulls/{base branch}/{branch}`);
when it is open, the next step is `git -C <consumer> switch <branch>, then
swl land` (anyone), and a detail line names the other way, `swl land --from
<consumer>#<MR> --workspace <new-path>`: as `start --from`, it refuses an existing
checkout on another branch than the MR's, so joining elsewhere needs an explicit new
directory and the branches of the MR's shared entries not checked out in this one. A consumer with commits
outside its base on a branch that is not on the remote is looked up
likewise: when that branch's MR merged and its merge commit is not in HEAD's
history (the commits from before a rebase), it is `merged`, next `remove the
workspace`; with the merge commit in HEAD's history it is new work, `local`;
with a merge commit not known here, `unknown`, next to check the MR.
A lookup that fails is a detail line and a warning; the row stays as it is.
Without fj's login, a lookup that finds none is a detail line too: a private
repo answers so to anyone.
Common as a consumer (a common-only change) goes on as a shared MR does
once its MR merged (also when the merge kept its branch: the MR of that
branch, at its head): the MR's merge commit must be in the branch that
common's consumers declare for it and in their declared sources, the same
that `swl bump` promotes (see [Bump](#bump)); until then it is `merged`
(waits: owner, next: `promote swan-lake-current`) or `promoted` (waits:
nobody, the mirror), with a detail line `promotion of <rev>: …`, and the
workspace is not done. A change of common in its base without a merged MR
(such as a branch pushed at master) is `landed` by git alone, and promotes
nothing. When that branch or those sources cannot be read, it is
`unknown`, next `rerun swl status` (waits: nobody).
An open consumer MR whose change its base has already (a duplicate of a
bump that landed by another MR on the same parent, as nixos-config#377 was
of #376; a rebased copy that landed) is `obsolete: its change is in
<base>`, next `close <consumer>#<MR>`, waiting for anyone, with a
detail line `<consumer>#<MR>: its change is in <base> already
(merging it changes nothing)`; unpushed commits of the checkout come first
(`swl publish`). `swl land` closes it (see [Landing](#landing)). Once it is
closed, by `land` or by hand, its change has landed: the row is `landed`,
with the same detail line, also once its branch is gone on the remote
(found by its pull ref at HEAD, for a branch that came from the remote at
HEAD, as `land` deletes `swl bump`'s). `land` removes its checkout (see
[Landing](#landing)); `ws prune` keeps it, its commits being in no base.
The test is git's: merging the MR head into the
base's tip with `git merge-tree --write-tree` (in the object store, no
checkout) is clean and gives the tip's own tree. A head that its base contains is
`landed` instead; a change that the base has only in part, or that
conflicts with how the base changed the same lines since (a bump to an
older rev), is not obsolete. A rebase onto the tip would tell the same but
needs a worktree; a diff against the merge base, or `git cherry`, misses a
change that landed as other commits.
Common's MR of a running experiment (its head branch locked as
`common-next…` by a configured consumer's base, or by its start branch,
see [Landing](#landing)), open or merged, is `experiment (<input> of
<consumer>, …)`, e.g. `experiment (common-next of swan-lake)`, next `swl
experiment promote` (owner), whatever its CI or base: not `publish`,
`refresh`, `merge` or `land`, none of which takes it further (`land` and
`refresh` refuse it, `publish` publishes nothing for it); a detail line says
`<repo>#<n> is the running experiment <input> of <consumer>: swl
experiment promote lands it, not swl land`, and, when a consumer's base
locks it, `; to build or inspect it: swl start <repo>#<n>` (see [Joining
a running experiment](#joining-a-running-experiment)). So is a checkout of
common (shared, or common alone) on such a branch, or on a branch made
from it (its merge base with the experiment's remote branch not in the
base), with or without an MR, its detail line naming `the branch
<experiment branch>`; and a consumer does not count that checkout as
changed without an entry, so a consumer at its base stays `no change` or
`not a change`. Such a checkout whose HEAD has commits that the
experiment's remote branch lacks (all of them when it is not known), or
that has uncommitted changes, is still `experiment`, but its next step is
`fix it on master instead (swl publish refuses local work on an
experiment)` (anyone), with a detail line `<branch> is the running
experiment <input> of <consumer>, and has commits not on origin/<branch>:
local work on an experiment, which swl publish refuses; fix it on master
instead` (`<branch> is made from <experiment branch>, the running
experiment …` for a branch made from it; `and has uncommitted changes`
for those). A consumer MR whose entry it is (an entry written
by an older swl, or by hand) waits for it (`wait for <repo>#<n> (swl
experiment promote)`, owner). To tell, `status` reads each configured
consumer's base `flake.lock`, as `swl bump` does (fetching their remotes),
once, for the first such MR or checkout of common; when that fails (a
fetch, the branch the consumers declare for common), an MR's row is
`unknown (cannot tell whether it is a running experiment: …)`, and a
checkout's branch gets a detail line saying so, its row as it is. The
experiment is told by the branch alone, whichever input the checkout
overrides. A merged MR whose branch was deleted by hand shows
`refs/pull/N/head` as its head and is not seen as one, without reading the
bases (so a failing read leaves its row as it is); the experiment's
branch is kept after its merge, until no base references it.
When no consumer holds a change (each is `no change` or `not a change`), a
line after the rows says so. A consumer MR with entries is not merged on its
own: while its own step waits for the owner (merge) or nobody (CI), its next
step waits for the entries' rows, then is `swl land` (see
[Landing](#landing)). A draft without a `WIP:` title or failing CI is its
own step first. When its base moved `flake.lock` since the merge base (a
bump or a landing, as the `behind` detail line says), that step is
`swl refresh` (anyone) instead: the MR's green CI tested the old lock, and
the rebase reruns it (see [Refresh](#refresh)); then it is `swl land` again. So is a pushed
landing's step on such a base (`landing pushed`, next `swl refresh` rather
than `request merge when checks succeed`): the landing is stale, and the
refresh makes it anew. An open shared MR whose own base moved `flake.lock`
since the merge base (a bump of common's master) is `swl refresh` too,
whatever its CI, and so is the step of a consumer MR whose entry it is,
while the consumer's own step waits for CI or the owner: the same MRs that
`swl bump` lists to refresh (see [Bump](#bump)). A branch that is merely
behind its base keeps its step (`swl land`, `merge <repo>#N`): `land`
rebases it anyway.

An open MR whose CI fails only in builds it did not change failed on its
base's account: the failure is fixed, or being fixed, there. `swl status`
(not `--follow`, `ls` or `land`) tells it apart: when every failing job
of the MR head is a CI matrix entry (the status context names it, as
`t:swl (map[label:t:swl name:test-swl])`), it evaluates each entry's
`ciMatrix.x86_64-linux.<entry>.drvPath` at the MR head (with the inputs
CI overrides by its `swl.toml`, the MRs' heads) and at its merge base
with the base, one nix process each, saying so on stderr. When every
one is the same derivation, the step is `CI failing in <entry>, same
build as at its base (not this MR): swl refresh` (anyone) instead of
`fix it, then swl publish <consumer>` (or `fix CI` for a pushed landing),
and the MR's detail line says `built as at its merge base`. Any other
failing job (`swl check`, `nix flake check`), a derivation that differs,
or one that does not evaluate keeps the fix step. The answers are kept
for the run only.

The next steps are `swl publish <consumer>` (anyone), `mark <repo>#N ready`
(anyone) for a draft without a `WIP:` title, which `swl land` leaves out,
wait for CI (nobody), `merge <repo>#N` (owner), `swl land` (owner) for a
`WIP:` draft with green CI (the lander marks it ready as it boards),
`promote <branch>` (owner), `swl experiment promote` (owner) for a running
experiment's MR or branch (`fix it on master instead`, anyone, for local
work on it), `swl refresh` (anyone), `swl land` (owner: only the
owner lands, also a local landing commit to push), `open the MR`
(anyone) and `request merge when checks succeed` (owner) once the landing
is pushed (`fix CI`, anyone, while it fails), and `close <consumer>#N`
(anyone, or `swl land` closes it) for an obsolete consumer MR.

By default `status` fetches each checkout's remote (as `ws add` does, once
per source, with `--prune`) so that the stages are current, also "gone on
the remote" whatever the git config's `fetch.prune`, and finds a consumer's
MR with
`git ls-remote <remote> 'refs/pull/*/head'`. Whether a declared source (the
GitHub mirror) has a merge commit in the declared branch is asked of
GitHub's compare API (`compare/<rev>...<branch>`) when the source is on
GitHub and there is a GitHub token (`SWL_GITHUB_TOKEN`, else nix's
`access-tokens`, as for `swl check`); a token GitHub rejects (401 or 403)
is one warning, and the rest of the run asks git instead. Otherwise the
branch's commit history is fetched (`git fetch --filter=tree:0 <url> refs/heads/<branch>`)
once per URL and branch in a run, into one scratch repository, and each
commit is looked up there. A revision that the source does not have is not
in it yet. For the promotion of common's merged MR as a consumer, it
(and so `land`) also fetches the remote of each other repo of the swl
config, to read the branch and the declared sources of common's consumers
at their base, as `swl bump` does. `--no-fetch` uses the refs already known
and looks up no consumer MR, by pull ref or by branch: a pushed consumer is
`pushed`, next `rerun without --no-fetch (it does not look up the MR)`
(anyone); a consumer with commits outside its base on a branch not on the
remote is `local`, next `swl publish <consumer> (unless <branch>'s MR
merged: --no-fetch does not look it up)`, since that MR may have merged
them as rebased (see above). A forge, network or git error makes
that row `unknown (<reason>)`; it is never an error of the command.

MR state and CI come from the forge API: with fj's login when there is
one, else anonymously (see [Forge access](#forge-access)). A repo that
cannot be read (private, and no login) falls back to git: the branch on the
remote, and `landed` when its head is in the base; its MR shows as
`unknown (not readable anonymously, and no fj login: …)`, and a pushed
landing as `pushed`. A login the forge rejects is one warning, and the run
reads anonymously: what that cannot see makes the row
`unknown (fj login rejected: run fj auth login)`. A run asks each forge URL,
`ls-remote` and declared-source question once. A host that cannot be
reached is not asked again in the run, and its rows are `unknown (…
unreachable …)`: one that cannot be connected to within 5 s (the name, the
connection, the TLS handshake; for git a TCP connection), or whose curl
transfer stalls for 5 s before anything from the host answered in the run.
Once a host answered, a stalled transfer fails only its own request; so does
a git transfer stalled for 10 s, always.

`--from CONSUMER#MR` reads the consumer MR as `start --from` does (with git),
then shows a row per `swl.toml` entry at its head and the consumer row. A
cross-repo list of all open changes is `swl ls` (see [Ls](#ls)).

After the rows (and with `--from` too), each consumer of the change whose
base locks common behind its promotion branch is listed under a heading,
as `swl ls` lists every consumer (see [Ls](#ls)):

```
consumers behind swan-lake-current at 9a1c2e4, at their bases (swl bump moves them):
  swan-lake origin/master: common locked 8327d67 is behind swan-lake-current at 9a1c2e4 by 1
```

Then, when common's master has commits that the promotion branch lacks (a
`swl bump` that relocked common on master but was stopped before it
promoted it), a line says so, as `swl ls` does:

```
swan-lake-current at 9a1c2e4 is behind common's master at 33a2bda by 1 (swl bump promotes them)
```

That is when every commit it lacks is `swl bump`'s own (one parent, only
`flake.lock`, a subject `swl: bump …`); with any other commit (one pushed
to master by hand), which `swl bump` refuses to promote, it says `…, not
promoted (swl promote 33a2bda)` instead.

It is a notice: no row changes. The promotion branch is read from the
change's own consumers, so that status fetches no other consumer, only
common besides them (master comes with that fetch of common). Nothing is
printed when no consumer is behind and master is not ahead, when the
change has no consumer of common, or when the branch or its tip cannot be
read.

For a workspace, after the rows, `status` names the running swl (at the
package's wrapper that `SWL_SELF` names, when set) and the one the wrappers
exec (see [Version](#version)):

```
running swl: swl change 12 (2026-12-12T10:31:52Z) at /nix/store/…-swl-0.0.0/bin/swl
wrappers' swl: swl change 12 (2026-12-12T10:31:52Z) at /nix/store/…-swl-0.0.0/bin/swl
```

The wrappers' swl is the one `<ws>/.swl/bin/nix` execs, and its version is
what it prints for `--version`. When the wrappers' swl is older (a smaller
change number, or a line that differs and names none), or that swl does not
run (`wrappers' swl: unknown (<reason>)`: it is gone, not executable, or its
`--version` does not finish in 5 s, after which it is killed), a warning on
stderr says to rerun `swl env`. When it is newer (a bigger change number),
the warning says to run `swl env` with that swl, not the running one.
Without wrappers yet the line says `none yet`, without a warning. `--from`
prints neither line.

## Ls

`swl ls [--no-fetch]` shows all work in progress: the workspaces, the
consumers whose experiment of common is behind common, those whose common
is behind its promotion branch, and what the forge has open that no
workspace holds. `swl ls --local` (`-l`) lists only the
workspaces' checkouts, from local git (see the end of this section).

On a terminal the MR titles wrap at its width (`stty size`'s, one column
left free), each continuation line indented under the title column, so
that each MR stays one block; the columns before the title stay on one
line, aligned across the listing, and `waits: owner` and the URL follow
the title's last line. `--width N` wraps them at N columns, also without
a terminal; other output (a pipe) keeps one line per MR. `swl ls
--follow` wraps them so too (a line still too wide is cut, as before).

```
workspaces in /home/binarin/personal-workspace/swan-lake-umbrella/workspaces:
  SL-0060-foo                     CI green  waits: owner   next: wait for swan-lake-common#24 (merge swan-lake-common#24)
    swan-lake#31         open  sl-0060-foo  foo: use it  https://forgejo.lynx-lizard.ts.net/binarin/swan-lake/pulls/31
    swan-lake-common#24  open  sl-0060-foo  foo  waits: owner  https://forgejo.lynx-lizard.ts.net/binarin/swan-lake-common/pulls/24
  SL-0088-swl-version  removable  landed    waits: nobody  next: -
  SL-0094-swl-ls                  local     waits: anyone  next: swl publish swan-lake

experiments behind common, at the consumers' bases:
  swan-lake origin/master: common-next locked f1e12d5 is behind common locked 8327d67 by 3

consumers behind swan-lake-current at 9a1c2e4, at their bases (swl bump moves them):
  nixos-config origin/master: common locked 8327d67 is behind swan-lake-current at 9a1c2e4 by 1

open on the forge, in no workspace:
  SL-0042
    swan-lake#5         open (draft)  sl-0042-a        WIP: a  https://forgejo.lynx-lizard.ts.net/binarin/swan-lake/pulls/5
    swan-lake-common#7  open          sl-0042-a        a  https://forgejo.lynx-lizard.ts.net/binarin/swan-lake-common/pulls/7
    swl start --from swan-lake#5
  swl-bump-common
    swan-lake#8 (bump)  open          swl-bump-common  swl: bump common to 33a2bda17982  https://forgejo.lynx-lizard.ts.net/binarin/swan-lake/pulls/8
    swl start --from swan-lake#8
```

The workspaces are the directories below the repos config's `workspaces`
(see [Config](#config)), dot directories aside, by name. Each gets one
line: its stage, who it waits for and the next step, from the rows that
`swl status` computes for it (and as it colours them); a workspace on a
running experiment's common MR or branch is `experiment (common-next of
swan-lake)`, next `swl experiment promote` (see [Status](#status)). Of the
roots of its tree (the consumers, and rows under no consumer), whose
verdicts already wait for the rows below them, and its rows at
`experiment` (a consumer at its base does not wait for its checkout on the
experiment's branch), the line is an `unknown` one first, else the
least advanced (in the order of the stages, see [Status](#status)) that has
a next step, else the least advanced. Its next step ends with the other
roots that have a next step at another stage, `(+ <row>: <stage>, …)`: a
CI-green consumer's `merge swan-lake#3 (+ nixos-config: merged)`. A
directory without checkouts is `no change (no checkouts)`; one that cannot
be read, `unknown (<reason>)`. With colour, each name links to its
workspace and is followed by `[tab]` (see `--color` under
[Commands](#commands)). The workspaces are read side by side, eight at a
time, beside the consumers' base locks and the forge's list of open MRs,
with one fetch per source (as `status` fetches) for all of them, and each
forge URL, `ls-remote` and declared-source question asked once for the run
(a second asker waits for the first's answer); at most four requests run
at a host at a time. The output is the same as when they are read one
after another: the lines in the order of the names, and the warnings on
stderr in that order too. A host that cannot be reached is not asked again
in the run (see [Status](#status)): every line is still printed, the rows
that need it `unknown`, and stderr ends with `swl ls: forge unreachable:
try swl ls --no-fetch` (or the host's name for another host).

Below each workspace's line come its open MRs, consumer and shared alike
(those of its rows in `status`: a shared checkout's MR, a `swl.toml`
entry's, a consumer's own, and the MR on the workspace's branch of a
consumer at its base on another branch), by repo and number, as the lines
of the open MRs below: `<repo>#<N>  open [(draft)]  <branch>  <title>`, the
columns aligned across all the workspaces. An MR whose row waits for the
owner (merge, promote, land, `swl experiment promote`, as `status` colours
it) is magenta with colour, and ends with `waits: owner` without; not a
consumer MR whose step waits for an entry's open MR (`wait for
swan-lake-common#24 (merge swan-lake-common#24)`), whose own line is
marked. One that waits for an entry's MR that is merged (`wait for
swan-lake-common#24 (promote swan-lake-current)`), not listed, is marked
itself. Merged and closed MRs are not listed; with `--no-fetch`, none is.

A workspace that `swl ws prune` would remove is marked `removable`, by the
same rule (see `ws prune` in [Commands](#commands)): it is not a symbolic
link, and each of its checkouts is a worktree to remove of its repo's
configured source (as for `ws remove`), has its HEAD in its base (also
detached at the base), its branch is gone on the remote or in the base (and
merged into its upstream, for `git branch -d`), and `git status
--porcelain` shows no changes and no untracked files but swl's own
generated `.envrc.local` (the one with the generated marker; ignored files
do not count, but one that holds a git repository); or its branch, rebased
before it landed, is gone on the remote, its MR merged, and its commits all
have patch-equivalent ones in the base (none a merge or empty). A workspace
without checkouts is not removable. This reads
the refs as the fetch left them; the forge only for such a rebased branch's
MR (with `--no-fetch`, not at all: such a workspace is not removable).

Then, for each consumer repo of the config (a repo whose base branch locks
common, as for `swl bump`), the `flake.lock` of its base (`origin/master`)
as fetched: when it locks an experiment input of common (`common-next` or
`common-next-<label>`) whose locked rev lacks commits of the locked common,
a line `<consumer> <base>: <experiment> locked <rev> is behind <common>
locked <rev> by N`, compared in common's source as `status` compares (see
[Status](#status); with a rev not there, `<experiment> locked <rev>
against <common> locked <rev>: unknown (<rev> is not in the local
repo)`). So an experiment that common moved ahead of shows without any
workspace: a running experiment that neither a merge train nor `swl bump`
could keep level (left out or stopped, see [Merge trains](#merge-trains)
and [Bump](#bump)), or an input that neither moves (declared at a rev).
For this, `ls` fetches the base remote of every repo of the config (unless
`--no-fetch`), also without workspaces or open MRs. A repo
that cannot be read (its base names no remote, its fetch fails, its base is
not known) is a line `<repo>: unknown (<reason>)`, and the others are read;
a repo that does not lock common is left out. The section is left out when
it has no line. It is a notice: it changes no workspace's line, and no
open MR's `experiment` label.

Then the same base locks against common's promotion branch (the one the
consumers declare for common, `swan-lake-current`, as `swl bump` promotes
it), its tip as fetched into common's source: each input of common (not
an experiment) locked behind the tip is a line `<consumer> <base>: <input>
locked <rev> is behind <branch> at <rev> by N` (a rev not in common's
source, `<input> locked <rev> against <branch> at <rev>: unknown (…)`),
under a heading that names the tip. That is a change of common landed and
promoted that no merge train has relocked the consumer to yet (the next
train does, see [Merge trains](#merge-trains)); `swl land --foreground`
with several MRs or `--follow` runs a bump at its end (see
[Landing](#landing)). The section is left out when no consumer is behind,
and when the branch or its tip cannot be read (no consumer, or with
`--no-fetch` a branch not fetched yet). After it, when common's master
(fetched with the branch) has commits that the branch lacks, a line
`<branch> at <rev> is behind common's master at <rev> by N (swl bump
promotes them)`: a `swl bump` that relocked common on master but was
stopped before its promotion, which a rerun of `swl bump` (or the bump at
the end of a followed `swl land`) finishes. When one of those commits is
not `swl bump`'s own (one parent, only `flake.lock`, a subject `swl: bump
…`), which `swl bump` refuses to promote, the line ends `…, not promoted
(swl promote <rev>)` instead.

Then the open MRs (drafts too, by anyone) of every repo of the config,
from `GET /repos/{owner}/{repo}/pulls?state=open` (read as `status` reads
the forge, see [Forge access](#forge-access)), but those that a workspace
holds: an MR is held when a checkout of its repo is on its branch, when it
is of a consumer repo of a workspace on the workspace's branch (as `ws
add` takes it: the branch its checkouts are on, else its name lower-cased;
also with that checkout detached or on another branch), or when a consumer's `swl.toml` in a workspace names
it (a `swl.toml` that cannot be read names none, logged at debug). They are grouped by the
ticket ID in their branch (`SL-NNNN`, anywhere in it after a character
that is not a letter or digit, compared case-insensitively and without
leading zeros, as workspace names are; shown as the first MR's branch spells
it), else by branch: tickets by number first, then branches by name; in a
group, by repo and number. The lander's train MRs (each repo's MR of its
own leg, `swl-train/<repo>`, see [Merge trains](#merge-trains)) are a group
of their own, `swl-train`, last, each labelled `train`, which ends with
`the lander's merge train: no step, it marks them merged as it lands`
instead of a `swl start --from`; a `swl-train/…` branch of another repo's
leg is an MR like any other. An MR of the branch `swl-bump-common` (`swl
bump`'s) is labelled `bump`; common's MR of a running experiment (see
[Landing](#landing)) `experiment <input> of <consumer>`, e.g.
`swan-lake-common#53 (experiment common-next of swan-lake)`, which `swl
experiment promote` lands, not `swl land`; when the consumers' bases cannot
be read, none is labelled. Each group ends with the MR to join it from,
`swl start --from <consumer>#<MR>`: the first MR of a consumer (a repo
whose base branch locks common, as for `swl bump`), naming the other
consumer MRs too; with none, common's MR, as a change of common alone (common
as the consumer), or, for a running experiment's MR that a consumer's base
locks, `swl start swan-lake-common#<MR>`, which joins it with its consumers
(see [Joining a running experiment](#joining-a-running-experiment)); with neither, it says that there are only shared-repo MRs
and no consumer MR to start from. A repo whose MRs cannot be read is a
line `<repo>: not read (<reason>)` (a private repo without fj's login, say).

`--no-fetch` gives a quick offline view of the workspaces (and of the
experiments behind common, from the refs already known) only: no fetch
and no forge request at all, and the open MRs are not listed. A line
claims nothing that needs the forge: a pushed consumer is `pushed`, next
`rerun without --no-fetch (it does not look up the MR)` (anyone), its MR,
CI and entries unknown (with its landing commit pushed, `check the MR of
<consumer> on the forge …`); a consumer with commits on a branch gone
from the remote refs is `local`, next `swl publish <consumer> (unless
<branch>'s MR merged: --no-fetch does not look it up)`, as `status
--no-fetch` says (see [Status](#status)). The rows below the consumers
that need the forge are `unknown (--no-fetch: the forge is not read)`; the
line waits for them through the consumer's verdict only. The exit status is
0, also with unknown lines.

`--local` (`-l`) is quicker still: for each workspace, from local git only
(no forge, no fetch or `ls-remote`, no stage), a line with its checkouts,
each `<repo> <branch>` (`(detached)` without one), then `+N` for its commits
on no remote-tracking branch of its base's remote, nor in the remote commit
it was recorded at (an AGit MR's head, which no branch has), and `dirty` with
uncommitted changes or untracked files (swl's generated `.envrc.local`
aside), the columns aligned:

```
workspaces in /home/binarin/personal-workspace/swan-lake-umbrella/workspaces:
  SL-0060-foo          swan-lake sl-0060-foo +1 dirty  swan-lake-common sl-0060-foo +2
  SL-0088-swl-version  swan-lake-common sl-0088-swl-version
  SL-0094-swl-ls       swan-lake (detached)
```

A workspace without checkouts says `no checkouts`; one that cannot be read,
`unknown (<reason>)`.

### Following: `status --follow`, `ls --follow`

With `--follow` (`-f`), both read again every `--interval` seconds (at
least 1) and redraw as CI, the mirror and the forge move, with a log of
the changes. They are
read-only: they act on nothing and take no land or bump lock. On a
terminal they run until Ctrl-C, or `--timeout` seconds, or, with
`--until-settled`, until no row waits for nobody (an `unknown` row counts
as waiting for nobody). Without a terminal `--until-settled` is implied,
with a deadline of 3600 seconds unless `--timeout`, and they print a line
per change. `ls --local` does not follow.

A look that fails is tried again at the next interval; a first look that
fails, three failures in a row, or a look still failing at the deadline,
end the run with exit 2. A followed workspace that is gone (landed or
removed) ends `status --follow` at once with 0.

Without `--follow` both exit 0, or 2 on errors. With it, a run that stops
by itself exits with the most actionable of the rows (for `ls`, every
workspace's): 0 when nothing waits, 3 when a row waits for the owner, else
4 for anyone, else 5 when the deadline came while a row waited for nobody.
Under `ls --no-fetch` a row `unknown` only because the forge is not read
waits for anyone. Ctrl-C just stops.

## Testing

From a checkout of swan-lake-common:

- `nix build -L .#swl`: the build runs the unit tests in `src/`.
- `nix build -L .#legacyPackages.x86_64-linux.tests.swl`: `cargo fmt
  --check`, `cargo clippy --all-targets -- -D warnings`, then every
  integration test in `tests/` (each of its files), from one `cargo test`.
  CI runs it as one job, `test-swl`.
- `nix flake check` only evaluates common's outputs and tests.

The default dev shell has no Rust toolchain (no `cargo`), and its `swl`
is a built package, so `nix develop` builds swl and runs its unit tests
first: build and test swl with the commands above.

## Diagnostics

`SWL_LOG` sets what swl logs on stderr, as a `tracing` filter: `debug`,
`swl::forge=trace`, `swl::cmd=debug,swl::land=debug`. The default is
`warn`. At debug: every external command (git, nix, curl, direnv) with
its arguments, exit status and duration (target `swl::cmd`); each forge or
GitHub API request with its method, URL, whether it carried fj's token, and
the HTTP status (`swl::forge`; the answer's body at trace); and the
decisions of `status` (each row's stage, next step and waits) and `land`
(per pass, per MR and consumer). The token never appears: it goes to curl
on stdin, which is not logged, and arguments that look like credentials
(an `Authorization` header, a password in a URL, the value of an
`access-tokens` option) are scrubbed. The shims (`swl shim`, `swl ci
shim`) log nothing unless `SWL_LOG` is set; `SWL_SHIM_LOG` is separate.

## Version

`swl --version` prints one line: `swl change 12 (2026-12-12T10:31:52Z)`,
swl's change number and its time (UTC) from `tools/swl/version.nix`, which
swl reads at runtime from `SWL_CHANGE_NUMBER` and `SWL_CHANGE_TIMESTAMP`.
The version in `tools/swl/Cargo.toml` stays `0.0.0` and is not shown: no MR
bumps it.

`tools/swl/version.nix` is bumped by hand, with no CI to enforce it:

- A change that alters swl's user-visible behaviour (commands, flags,
  output, the documents of `swl agent-hooks`) raises `changeNumber` by one
  and sets `changeTimestamp` to the current time in UTC
  (`date -u +%Y-%m-%dT%H:%M:%SZ`).
- A merge or rebase that meets a bump on both sides needs no hand: git's
  merge driver `swl-version` merges the file, which common's
  `.gitattributes` names for it (`tools/swl/version.nix
  merge=swl-version`). It is interim until SL-493, which ends the bumps
  by hand; it goes then. `swl merge-driver version %O %A %B` is the
  driver: of the base, ours and theirs, a side with the base's
  `changeNumber` and `changeTimestamp` did not bump, and the other side's
  values win; two sides with the same values give them; two different
  bumps give the larger `changeNumber` plus one and the later
  `changeTimestamp` (never the current time, so that the same merge
  always gives the same file). The rest of the file comes from the side
  that changed it. A file that does not parse (one `changeNumber = <n>;`
  and one `changeTimestamp = "YYYY-MM-DDTHH:MM:SSZ";`, each on its own
  line), or other changes on both sides, is left as a conflict, with
  git's markers, and the driver exits 2.
- The driver applies where git has it configured: `swl views` sets it in
  each repo's shared git config (see [Commands](#commands)), so a plain
  `git rebase` or `git merge` in a view or workspace uses it. swl's own
  merges and rebases pass it with `-c`, the running swl as the command,
  whatever the config: the train's merges (see [Merge
  trains](#merge-trains)), `swl refresh` (and the rebases of `swl land`),
  and the merges of master into an experiment branch by `swl bump`. Those
  without a work tree (`git merge-tree` in the bare source) read the
  attribute from the tree merged into (`--attr-source`), as git reads
  `.gitattributes` only from a work tree otherwise. Forgejo's conflict
  status and its Rebase button know nothing of it: rebase with `swl
  refresh`. Without the config (before `swl views` ran), resolve it by
  hand as the driver does.

`modules/swl.nix` builds the binary as `packages.swl-unwrapped`, from swl's
sources only (the paths below `tools/swl` that `tools/swl/src-fileset.json`
lists), so that it is rebuilt only when they change. `packages.swl`, which
the dev shell, `homeModules.swl` and `nix run .#swl` use, is a wrapper
around it that sets `SWL_CHANGE_NUMBER`, `SWL_CHANGE_TIMESTAMP` and
`SWL_SELF`, the wrapper's own path. Nothing in either comes from common's
commit, so a commit of common that touches neither swl's sources nor
`version.nix` leaves both store paths, and every closure with swl in it, as
they are. `version.nix` is not in the fileset: a bump remakes only the
wrapper. Without the wrapper (`swl-unwrapped`, a plain `cargo build`) the
line is `swl (unknown)`.
`swl env` pins `SWL_SELF` when it is set, else the running executable, so
that the workspace's wrappers, its GC root and the version in `swl status`
go through the package's wrapper. `swl status` compares the change numbers
of the two lines: equal numbers are the same version, and the bigger one is
the newer swl; a line without a number (`swl (unknown)`, or an swl from
before change numbers, which printed common's commit time and rev) is
compared whole. swl removes the three variables from its environment when
it starts, so that what it runs does not inherit them.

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
cancel_after_merge = ["fork-pr.yaml"]   # optional
remote_url = "https://forgejo.lynx-lizard.ts.net/binarin/nixos-config"   # optional, for `swl ws clone`

[repos.beaking-cove]
source = "/home/binarin/personal-workspace/bare-repos/beaking-cove.git"
remote_url = "https://forgejo.lynx-lizard.ts.net/binarin/beaking-cove"
view = "/home/binarin/personal-workspace/swan-lake-umbrella/beaking-cove"
[repos.beaking-cove.git_config]   # optional: repo-local git config of the source
user.name = "…"
user.email = "…"

# Optional: exceptions to what `swl fork set --auto` follows (see Fork).
[forks."binarin/nixpkgs"]
upstream = "NixOS/nixpkgs"            # optional; default: the fork's GitHub parent
[forks."binarin/nixpkgs".branches."swan-lake-next/nixos-26.11"]
follow = "tag:26.11*"                 # the highest tag matching the glob
[forks."binarin/home-manager".branches."swan-lake-next/release-26.11"]
ref = "master"                        # another upstream branch (or tag)
upstream = "nix-community/home-manager"   # optional, for this branch only
```

`forks` is optional, and only for exceptions: a fork branch without one
follows the upstream branch of its name (see [Fork](#fork)). Its keys are
GitHub repos, `<owner>/<repo>`, compared case-insensitively; under a fork,
`upstream` replaces its GitHub parent for all its branches, and each
`branches."<branch>"` table may set `upstream` (for that branch), and
either `ref` (an upstream branch, else a tag, of that name) or `follow =
"tag:<glob>"` (the highest upstream tag matching `<glob>`, `*` any run of
characters and `?` one), not both. An swl without `swl fork` refuses a
config with `forks` (an unknown field).

`cancel_after_merge` is optional: the file names of workflows (as in
`.forgejo/workflows/`) whose runs of an MR that has landed, not finished,
`swl land` and `swl bump` cancel (see [Landing](#landing)), as the merge
train cancels those of a train head it replaces. For workflows
that no check requires and that the base's own run makes redundant, such as
nixos-config's `fork-pr.yaml`. Without it, or empty, nothing is cancelled
and the forge is not asked about the repo's runs. An swl whose `--version`
prints a version number below 0.16.0 refuses a config with the key (an
unknown field), and workspace wrappers run the swl they were made with:
rerun `swl env` in existing workspaces with a newer swl before adding it.

`source` is the repo that swl makes worktrees from, usually a bare clone.
A plain `git clone --bare` sets no fetch refspec, so no remote-tracking
branches exist (`origin/master` is not known) and its local copies of the
remote's branches go stale: once a remote branch is force-pushed (as the
bots do with theirs), `start --from` and `land --from` of its MR refuse to
reset the local branch, whose commit is on no remote branch any more. Make
a source with `swl ws clone` instead (see [Commands](#commands)), which
fetches into remote-tracking branches and keeps only `master` as a local
branch; the commands that need a source refuse one set up otherwise,
naming the fix.

`remote_url` is optional: the git URL that `swl ws clone` clones a missing
source from; only that needs it. `git_config` is optional: repo-local git
config that `ws clone` sets in the source, where every worktree of it
reads it (an identity of its own, such as beaking-cove's), and that
`start`, `ws add` and `bump` require. Its keys are git config keys;
nested tables flatten into dotted keys, so `user.email = "…"` under it is
`"user.email" = "…"`, and values are strings, booleans or integers. Other
repos use the global git config. An swl without `swl ws clone` refuses a
config with either key (an unknown field), and workspace wrappers run the
swl they were made with: rerun `swl env` in existing workspaces with a
newer swl before adding them.

`view` is optional: a read-only checkout of the repo on `master`, which
`swl views` fast-forwards to the repo's base. It is usually a worktree of
`source`, or `source` itself, as for zwanenzang. Repos without it have no
view; swl does not look for one among the source's worktrees.

`workspaces` may be absolute or relative to the config file's directory;
`~` and `~/…` expand to `$HOME`. It need not exist yet: `start` creates it.
This setting does not relocate or rename existing workspaces; use explicit paths
for workspaces outside it.

URLs are compared after lower-casing and after dropping the query, a trailing
`/` or `.git`, and the user in `scheme://user@host`. So, for example,
`git+https://forgejo.lynx-lizard.ts.net/binarin/zwanenzang` matches
the default ssh pattern.

## Overrides: hop derivation

To find the overrides for a flake in the workspace, swl reads the flake's
`flake.lock`. A root input gets an override when:
- it is not a `follows`;
- it is named like a shared checkout's `<input>`;
- it is locked (`original` or `locked`) to that checkout's repo.

swl then continues in the checkout's own `flake.lock`, which Nix uses below an
override. Its inputs get the prefix `<input>/`. For example, `zwanenzang@zwanenzang`
becomes `common/zwanenzang` for swan-lake. Root inputs that follow an
overridden input, such as swan-lake's `zwanenzang` (follows
`common/zwanenzang`), are covered by the follows. So are inputs made to
follow by the outer flake. The walk goes only through checkouts in the
workspace: to work on zwanenzang for a consumer, check out common too
(`start --from` adds it, detached at the rev the consumer locks, for an MR
whose `swl.toml` names only the nested entry). Other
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

## Manifest and landing

### `swl.toml`

A repo's branch lists the shared-repo MRs it depends on in `swl.toml` at its
root, one table per input path (for a consumer that declares common at its
master, see [Consumers at common's master](#consumers-at-commons-master)). A
consumer names common's MR:

```toml
[inputs.common]
repo = "swan-lake-common"
mr = 24
```

and common's MR names a zwanenzang MR it needs in common's own `swl.toml`:

```toml
[inputs.zwanenzang]
repo = "zwanenzang"
mr = 7
```

- An entry has exactly `repo` (the shared repo's name on the forge, owner
  `binarin`) and `mr` (its pull request number). Unknown keys, a missing key,
  a non-positive `mr` or a malformed input path are errors.
- No branch names: an entry follows the MR, so it survives rebases and the
  deletion of the branch on merge.
- An absent file means nothing is pending. Master never has one.
- `publish` and `finalize` rewrite the file in a fixed form: a header
  comment, then the tables sorted by input path. Hand-added comments are
  not kept.
- The format and code are not specific to consumers; a shared repo such as
  common can have a manifest for its own inputs (zwanenzang). The forks
  have no MRs: `swl bump` and `swl fork` move them.
- An entry at a nested input path (`"common/zwanenzang"`, quoted) parses,
  but `swl check`, `swl land` and the train refuse it: `swl.toml names
  common/zwanenzang = zwanenzang#7, a nested entry: name it in the swl.toml
  of swan-lake-common#24 instead, as zwanenzang (swl publish writes it
  there from a workspace with both checkouts)`. Only common's MR can relock
  common's zwanenzang, so a consumer's entry for it could never land.

Rules shared by all commands: an MR may change `flake.lock` in four ways
only, which `swl check` enforces per root input: a landing (the relock of
manifest entries whose MRs merged and were promoted, made by `swl
finalize`, with those entries removed), a forward move (a routine bump to
a descendant of the old rev on the declared branch), the retarget of an
experiment input (`common-next`, `common-next-<label>`) to another branch
or rev of swan-lake-common, or to `follows = "common"`, with its
`flake.nix` declaration (a labelled one may also be removed with it), or a
fork input moved from `swan-lake-current[/<X>]` to `swan-lake-next[/<X>]` of
the same fork, with its declaration, as an experiment pins its forks.
Anything else in the lock is refused. Master never locks a `swan-lake-next…`
branch: `swl land` and the lander's train refuse a head that declares one,
and `swl check` on master fails on one. A branch with entries lands once
they are merged: its lock commit comes from `swl finalize`.

### `swl publish [--workspace NAME|TICKET|PATH] <consumer>`

From a workspace, for the consumer checkout `<consumer>` (for one that
declares common at its master, see [Consumers at common's
master](#consumers-at-commons-master)):

1. For each shared checkout that overrides one of the consumer's inputs and
   whose HEAD differs from the rev the consumer locks: push its branch to
   `origin`, fast-forward only. A HEAD already in the repo's base (config
   `base`, default `origin/master`, fetched first) is a lock bump or merged
   work, not an MR, and is skipped. A branch behind the base is published
   all the same, with a warning in its section: `warning: <branch> is
   behind <base> by N; rebase it onto <base> (swl refresh does, once its MR
   is open)`, naming a `flake.lock` that the base moved since the merge base
   as `ws add` does.
2. Find the open MR from that branch into the base branch, in the forge's
   list of open MRs (`GET /repos/{owner}/{repo}/pulls?state=open`, by its
   head and base branch; an open MR swl cannot read is skipped with a
   warning), or open one as a draft (`POST /repos/{owner}/{repo}/pulls`,
   title `WIP: ` and the first commit's subject, body the commit list).
   A ticket ID in the branch name (`sl-0123-x`) is named in both, as
   `SL-123`: the title is `WIP: SL-123: <subject>` (unless the subject
   names that ID already, anywhere as a whole word, in any case and zero
   padding: `x (SL-0123)`, not `SL-1234`), the body starts with
   `Ticket: SL-123`.
   Only a new MR gets them; an existing MR's title and body are left as
   they are. When the forge refuses to open it because it has one already
   (409 or 422), that one is looked up again and used; publish fails only
   when the list still does not have it.
3. Write `mr = N` entries for its input paths into the consumer's
   `swl.toml` and commit only that file on the consumer branch
   (`swl: manifest for swan-lake-common#24`). With nothing published, an
   existing `swl.toml` is left as it is. A nested input path
   (`common/zwanenzang`) goes into the `swl.toml` of the checkout published
   for its parent instead, as that checkout's input (`zwanenzang` in
   `swan-lake-common@common`'s), committed alone on that checkout's branch
   (`swl: manifest for zwanenzang#7`) before 1 pushes it: so the nested
   checkouts are published first. A parent with nothing to publish (its
   HEAD at the consumer's lock or in its base, or a running experiment's
   branch) gets no entry: a warning says to land the MR with `swl land
   zwanenzang#7`. `swl publish swan-lake-common` from a workspace of common
   and `zwanenzang@zwanenzang` writes the entry into common's `swl.toml` as
   for any consumer.
4. Push the consumer branch and find or open its MR (not a draft; the body
   lists the dependencies).

A checkout of common on a running experiment's branch (see
[Landing](#landing)), or on a branch made from it (its merge base with
`origin/<experiment branch>` not in the base), is not published: an
experiment's branch holds only what swl writes, and fixes land on master
(see [Experiment](#experiment)). This holds for a shared checkout of
common and for common alone (`swl publish swan-lake-common`). Each
running experiment's branch is fetched first. When HEAD has commits that
`origin/<experiment branch>` lacks, or the checkout has uncommitted
changes, `publish` refuses before anything is pushed: `<branch> is the
running experiment <input> of <consumer>, and has commits not on
origin/<branch>: swl publish does not publish work on an experiment; an
experiment's branch holds only what swl writes: make the fix on
master instead, in a workspace off master, conditional where the experiment's
dependencies differ; the next merge train brings it into the experiment`
(`<branch> is made from <experiment branch>, the running experiment …`
for a branch made from it). Otherwise nothing is pushed for it, no MR is
looked up or opened and no entry is written, since the experiment's
inputs lock the branch itself, not a `swl.toml` entry, and `swl land`
refuses such an entry. A shared checkout's section ends `HEAD is in
origin/<branch>, the running experiment <input> of <consumer>, which
locks the branch itself, not a swl.toml entry: none is written for
<consumer>'s <input paths>; swl experiment promote lands its MR`; common
alone ends the run with `HEAD is in origin/<branch>, the running
experiment <input> of <consumer>: nothing to publish; swl experiment
promote lands its MR`. To tell, it reads each configured consumer's base
`flake.lock` (fetching their remotes), as `swl status` does; when that
fails, `publish` fails before anything is pushed. An entry that already
names such an MR is left as it is (`publish` removes no entry): remove it
by hand.

Everything is checked before anything is pushed. Refused: a branch that is
not on `origin`, with commits outside the base, whose MR, looked up as
`status` does (`GET /repos/{owner}/{repo}/pulls/{base branch}/{branch}`,
with fj's login for a private repo; if that finds none, the user's own AGit
MR of the branch, by head `<login>/<branch>`), merged without them (they predate a
rebase): publishing would open a new MR for landed work, so remove the
workspace, or put new work on a new branch (a lookup that fails, or a merge
commit not known here, is a warning). Also refused: a detached HEAD,
the base branch itself (publish from a topic branch), a consumer branch that
changes `flake.lock`, uncommitted changes to tracked files, and a branch on
`origin` that HEAD does not contain (publish never force-pushes; fetch and rebase or merge). So a
manifest never names unpushed commits. Also refused, shared and consumer
branches alike: a branch without an open MR into the base whose open MR,
found by its head branch (not a fork's), or else an AGit MR's topic, in the
forge's list of open MRs whatever its base, merges into another branch, as
an MR stacked by hand onto another MR's branch does. swl supports no stacked MRs: it opens no second MR
for that head (one into the base would carry the parent's commits too) and
stops, `<checkout>: <repo>#B, the MR of <branch>, merges into <parent
branch>, not master: it is stacked onto <repo>#A, the MR of <parent
branch>, and swl neither publishes nor lands stacked MRs, nor opens a second
MR for <branch>; land <repo>#A first, then retarget <repo>#B to master, then
rerun swl publish` (without an open MR of the parent branch, `stacked onto
<parent branch>` and `retarget <repo>#B to master`). The retarget is by
hand, on the forge, once the parent landed. Rerunning finds the existing MRs,
leaves a current manifest alone and pushes only new commits. Entries are
added or updated, never removed by `publish`.

#### Without write access: AGit

A user who may not push branches (a bot's read-only account) publishes
through Forgejo's AGit flow. When the forge refuses the push of a branch
(`User '<login>' is not allowed to push to branch ...`), publish pushes
HEAD to `refs/for/<base branch>/<branch>` instead, with the title and
body it would have given a new MR as push options (`-o title=...`, `-o
description={base64}...`); the forge opens the MR, whose head is its pull
ref `refs/pull/N/head` alone, labelled `<login lower-cased>/<branch>`,
and publish finds it among the open MRs
(`<checkout>: opened MR <repo>#N through AGit: <title>`). A draft is a
`WIP:` title, as for any MR.

A branch that is not on `origin` and has an open AGit MR into the base
whose topic is the branch (any user's; of several, the user's own, by `GET
/user`) is published to that MR: HEAD is pushed to its pull ref, which git
takes only as a fast-forward, and nothing when the MR is at HEAD already
(`<branch> is pushed to <repo>#N`). An MR head that HEAD does not contain
is refused before anything is pushed, as a diverged branch is: fetch
`refs/pull/N/head` and rebase or merge onto it. Forgejo takes a push to an
AGit MR's pull ref from its author or a user with write access. The pushed
head is recorded for the local branch ([Where a checkout came
from](#where-a-checkout-came-from)), so `ws remove`, `ws prune` and `ls
--local` count those commits as pushed. An AGit MR of the branch counts as
its MR for the refusals above too: one that merged without HEAD's commits,
and one into another branch (stacked).

`publish` pushes with git and reads and writes the forge through its REST
API with fj's login (see [Forge access](#forge-access)); it never runs
`fj`. Without a usable login (`fj auth login`) it refuses before anything
is pushed. `publish` fetches each checkout's base branch (an
`origin/<branch>` base) and reads the remote branch state with
`ls-remote`; it fetches nothing else. A squash-merged MR is
not recognised as merged: its commits are not in the base.

### `swl check [DIR] [--event mr|master] [--base REV] [--head-ref BRANCH]`

The CI gate, in the repo at or above `DIR` (default: the current directory).
Exit status 1 with one line per problem.

- `--event` defaults from the Forgejo Actions environment:
  `GITHUB_EVENT_NAME=pull_request` is `mr`; `push` with
  `GITHUB_REF=refs/heads/master` is `master`; anything else needs `--event`.
- On an MR, against the merge base of HEAD and the base: `--base REV`,
  else `origin/$GITHUB_BASE_REF`, which `check` fetches (`--unshallow` in a
  shallow checkout; `fetch-depth: 0` is better). Several merge bases
  (criss-cross merges) fail the check: rebase onto the base. Merge commits
  are commits like any other, on the MR and on its base (a merge train's,
  see [Merge trains](#merge-trains)): `check` compares the MR with its one
  merge base, and judges every move of a rev by ancestry (below), never
  by a linear history.
  - `flake.lock` at HEAD equals the one at the merge base, or changes only
    by the five accepted kinds of change. The removed entries are those named
    in `swl.toml` at the merge base or at any commit since, minus HEAD's
    entries. Each root input whose locked graph changed (its node, its
    dependencies, or for a `follows` input its path) is one of:
    - (i) a landing: it is the root of removed entries whose MRs are merged
      (anonymous API); each merge commit is in the rev now locked at its
      input path (a nested `common/zwanenzang` through common's new lock);
      and the input moved as in (ii), or, new in the lock, is the repo its
      entry names and is in its declared branch. A removed entry whose MR is
      open, closed or unknown was dropped, not landed: a note, and its root
      must be a forward move or a retarget.
    - (ii) a forward move: the input keeps its source (its `original` and
      `flake` unchanged, its `locked` unchanged but for `rev`, `narHash`,
      `lastModified` and `revCount`), and the new rev descends from the old
      one and is in the branch the input's `flake.nix` declaration names
      (promoted, e.g. `swan-lake-current`; the default branch without a
      ref). Its `flake.nix` declaration (the evaluated `inputs.<input>`: URL,
      ref, `flake`, and nested `inputs.<input>.inputs.*` overrides and
      follows) must be the merge base's: a moved input whose declaration
      changes fails the check; change the declaration and the lock in
      separate MRs (but for (iii)). Only an input new in the lock may lack a
      declaration at the merge base; a moved one that had none there (an
      implicit input) counts as changed. A merge base `flake.nix` that cannot
      be evaluated fails the check with its error.
    - (iii) a retarget: an experiment input (`common-next` or
      `common-next-<label>`) whose `flake.nix` declaration changed (or
      cannot be read, which fails with the reason), or that is new in the
      lock without a landing. Its declaration is exactly a URL (no `flake`,
      nested overrides or follows) of swan-lake-common at any branch or rev,
      on GitHub (`github:binarin/swan-lake-common/<branch>` or
      `git+https://github.com/binarin/swan-lake-common`) or on Forgejo
      (`git+https://forgejo.lynx-lizard.ts.net/binarin/swan-lake-common`),
      as the master pin policy allows; it is a direct input; its lock node is
      a flake whose `original` is that URL's and whose `locked` source is
      that repo at a full rev with a NAR hash (as the pin policy wants); and
      the locked rev is in the declared branch (the default branch without
      one; a tag or other ref that is not a branch fails that). A declared
      rev is not checked: it must equal the locked rev, but GitHub serves
      any fork's commit under the repo's URL, as the master pin policy also
      allows. Its old lock node does not matter. This is how an experiment
      starts (the idle slot `github:binarin/swan-lake-common/swan-lake-current`
      to the experiment branch, or a labelled input added), and ends or is
      abandoned (back to `swan-lake-current` at any rev in it: `check` does
      not require `common`'s rev, which an end uses), each one MR with the
      `flake.nix` change, any other files (opt-ins) and, for an end,
      `common`'s forward move. A `common-next-<label>` input may instead be
      removed from the lock with its `flake.nix` declaration; `common-next`
      may not (it stays as the idle slot). An idle slot may also be declared
      `follows = "common"`, exactly that, with the lock's edge `["common"]`:
      a move to that form, or from it to a URL, is a retarget too, and so is
      a new input declared so. Any other input whose declaration
      changes is still refused, `common` included.
    - (iv) a merge train's relock (see [Merge trains](#merge-trains)): on an
      MR whose head branch (`--head-ref`, else `$GITHUB_HEAD_REF`) is this
      repo's own train leg, `swl-train/<repo>` (the repo named by
      `$GITHUB_REPOSITORY`, else the configured repo that `origin` names),
      an input of swan-lake-common moved as in (ii), its declaration
      unchanged, but to the head of `swl-train/swan-lake-common` in its
      locked source (asked by `ls-remote`) instead of a rev in its declared
      branch: the train's closing commit, which lands common with it. The
      input is `common`, or an idle `common-next…`: declared at the branch a
      `common` input is declared at, and locked at the merge base at that
      input's rev. On that leg, a rev other than that head is refused. A
      running experiment's input (a `common-next…` declared at another
      branch of common) may move so too, its declaration unchanged, to the
      head of `swl-train-next/<branch>`, the experiment's leg in the train,
      which lands on `<branch>` with common; any other rev of it keeps
      (ii) and (iii). On common's own leg, `swl-train/swan-lake-common`,
      an input of zwanenzang, its declaration unchanged, may move so to the
      head of `swl-train/zwanenzang` in its locked source (asked by
      `ls-remote`): the closing commit that relocks common to zwanenzang's
      leg, which lands before common; any other rev of it keeps (ii). On
      any other branch, another repo's leg or another `swl-train/…`
      included, the move needs (ii). On master, after the
      train landed, the rev is in `swan-lake-current` (and an experiment's
      in its branch).
    - (v) a fork input moved onto an experiment's fork branch (see
      [Fork](#fork)): its `original` changed only in its ref, from
      `swan-lake-current` to `swan-lake-next` or from
      `swan-lake-current/<X>` to `swan-lake-next/<X>` (the same type, owner,
      repo and `<X>`); its `flake` attribute unchanged and its `locked`
      source unchanged but for that ref, `rev`, `narHash`, `lastModified`
      and `revCount`; its `flake.nix` declaration changed, its URL's
      attributes now that `original`; and the new rev in the newly declared
      branch, asked as in (ii). Another owner, repo, suffix or branch
      family, the way back, or a rev outside that branch fails as in (ii).
      It holds on any MR, an experiment's or not: CI reads the forge
      anonymously and cannot tell an experiment's branch from another. What
      keeps such a lock off master is the landing path, which refuses a head
      that declares a `swan-lake-next…` fork branch (see
      [Landing](#landing) and [Merge trains](#merge-trains)), and the check
      on master below. `swl experiment promote` declares them at
      `swan-lake-current…` again before it merges (see
      [Experiment](#experiment)).

    Besides, no other root input was removed, only a landing or a retarget
    adds one, a reformatted lock is not a change, nothing else in the lock
    changed (other nodes, other inputs' graphs, shared nodes; a moved input
    that keeps its rev keeps its graph; a removed input takes only what it
    alone reached), and the lock below the moved inputs is exactly what nix
    locks for them at their new revisions (for a retarget: at its new
    source and rev): `check` runs `nix flake lock` on HEAD's flake with the
    merge base's lock as the reference, without the moved inputs, and each
    overridden (`--override-input`) to its new locked source, into a
    scratch lock; nix then takes their inputs from their own `flake.lock`
    at that revision, with the consumer's `follows`, and the result must
    equal HEAD's lock as a graph (every field of every node). That fetches
    the moved inputs' sources, as CI does anyway. It needs Nix 2.34 or
    later (the version it is tested with): `--reference-lock-file`, and an
    `--override-input` that keeps `flake.nix`'s `original` in the lock.
    HEAD's lock passes the pin policy below (a refused retarget's reason is
    not repeated). A partial landing (entries remain) passes; a removed
    entry whose input did not change, or was removed with it, is a note.
    Entries still at HEAD are checked as below.
  - With `flake.lock` unchanged but `flake.nix` changed, HEAD still passes
    the pin policy below, so that a declaration changed without its lock
    (a retarget not relocked) fails on the MR, not on master.

    Only GitHub sources on github.com and git sources over `https://` are
    judged; their revs must be full, and owner and repo names plain. Other
    inputs (tarballs, `path:`, `file://`, ssh, …) that move fail the check
    (`SWL_ALLOW_FILE_URLS=1` allows `file://`, for tests).

    Ancestry is asked of the locked source: for git sources (Forgejo, any
    `git+https` URL) by a commit-only fetch; for GitHub sources (`github:`
    and `https://github.com/` URLs) by GitHub's compare API
    (`GET /repos/{owner}/{repo}/compare/{base}...{head}`), since a nixpkgs
    fetch is too large. Without a token the API is anonymous, which GitHub
    limits to 60 requests an hour per address, a few per changed input. The
    token is `SWL_GITHUB_TOKEN`, else the `github.com` entry of nix's
    `access-tokens` (`nix config show access-tokens`, read once per run when
    first needed, never logged; for reads only: writes, `swl fork`'s, need
    `SWL_GITHUB_TOKEN`); it goes only to `https://api.github.com`
    (or a loopback test server; `SWL_GITHUB_API` redirects it, for tests). An
    answer that cannot be had (offline, rate limited, an unknown revision)
    fails the check with the reason.
  - `swl.toml`, if present, parses, has no entry at a nested input path
    (see [`swl.toml`](#swltoml)), and for each entry: the input is that
    repo (both its lock node's `original` and `locked` URLs by the config's
    URL patterns, or for a root
    input not yet in the lock, its `flake.nix` URL), and the MR exists and is
    open or merged (anonymous API).
- On master:
  - there is no `swl.toml`;
  - the common pin policy: `common` is
    exactly `github:binarin/swan-lake-common/swan-lake-current` (or at
    `master`, see [Consumers at common's
    master](#consumers-at-commons-master)) in `flake.nix` and canonical in
    the lock (full rev, SHA256 NAR hash, no extra source options); every
    `common-next` or `common-next-<label>` input is a plain URL at any ref
    or rev of swan-lake-common (GitHub or Forgejo), matching its lock node,
    or `follows = "common"`. For each, an informational line says whether it
    is based on the locked `common`; offline that is "cannot determine", not
    a failure. A flake with neither `common` nor an experiment input skips
    the policy. With `SWL_ALLOW_FILE_URLS=1` (for tests) a `git+file:` URL
    of a repo named `swan-lake-common` stands in for the GitHub and Forgejo
    forms: for `common` at a branch, locked as it declares, and for the
    experiment inputs; nothing else of the policy changes;
  - no root input of the lock declares (in its `original`) a
    `swan-lake-next…` fork branch: `master declares <input> at <ref>, … in
    flake.lock: swan-lake-next fork branches are an experiment's, and master
    never locks them; an experiment lands through swl experiment promote,
    which declares them at swan-lake-current first`. MRs may move inputs
    onto those branches ((v) above); this catches one that reached master
    past the landing path.

`check` reads `flake.nix` with `nix eval --impure` (no input is fetched) and
uses the real `nix` on PATH, never a swl wrapper. Its evals of the MR's
text run in nix's restricted mode (`restrict-eval`): the declarations
(impure only to import `flake.nix`, with only the repo readable) and each
flake reference (pure, passed as an escaped string literal, never as Nix
code). They fetch nothing, read no file outside the repo and see no
environment variable. The relock (`nix flake lock`) fetches the moved
inputs, as any lock does. No nix call of swl gets `SWL_GITHUB_TOKEN`,
`SWL_FJ_KEYS` or `SWL_FORGE_TOKEN`.

### `swl ci env [DIR]`

This section is for common and for consumers that declare it at a promotion
branch. For the others, see [Consumers at common's
master](#consumers-at-commons-master).

For a CI job, in the repo it checked out. For each manifest entry it asks
the anonymous API for the MR's state:

- open: override the input with the MR's head;
- merged: the same, and a note that the entry can land;
- closed without merging, no such MR (a 404, which a private repo gives
  too), or the API unreachable: exit 1, and nothing is written.

It then writes a `nix` wrapper into a new directory under `$RUNNER_TEMP`
(else the temp directory) and appends that directory to `$GITHUB_PATH`, so
the job's later steps call it, whatever tool calls nix. Without
`$GITHUB_PATH` it prints the `export PATH=…` line to use. The wrapper adds

```
--override-input common 'git+https://forgejo.lynx-lizard.ts.net/binarin/swan-lake-common?ref=refs/pull/24/head&rev=<head sha>'
```

pinned to the head the API reported, so the whole job builds one revision. In
common's MR, its own `swl.toml` entry `zwanenzang` overrides common's
`zwanenzang` input so: common's CI builds against the zwanenzang MR. It
applies the shim's rules: only to the checked-out flake (`.`, a path, or
`git+file:` of it), store-path calls untouched, `--no-write-lock-file`
added, and the lock-writing commands and flags refused. Run `swl check`
before `swl ci env`, or in another job, so that the gate is the locked
common's swl and runs before the wrapper is on PATH.

A consumer's CI, sketched (the switch-over is a separate MR per consumer):

```yaml
jobs:
  swl-check:
    runs-on: native
    steps:
      - uses: actions/checkout@v4
        with:
          ref: ${{ github.event.pull_request.head.sha || github.sha }}
          fetch-depth: 0
      - run: nix run --no-write-lock-file --inputs-from . common#swl -- check
  flake-check:
    runs-on: native
    steps:
      - uses: actions/checkout@v4
        with:
          ref: ${{ github.event.pull_request.head.sha || github.sha }}
      - run: nix run --no-write-lock-file --inputs-from . common#swl -- ci env
      - run: nix flake check
```

`nix run --no-write-lock-file --inputs-from . common#swl` takes swl from the
consumer's locked common without evaluating the consumer flake. `nix run
.#swl` would evaluate it against the locked common before `swl ci env` can
apply the overrides, so a consumer MR that uses something new from a common
MR (a new option, a new output) would fail before the wrapper exists. `swl
ci env` is therefore the first nix step of every job that evaluates the
consumer. A common MR that changes swl is tested with the previous swl.

### Shared PR inputs: `swl ci snapshot [DIR]` and `swl ci env --snapshot FILE|- [DIR]`

Opt in when a PR producer and its workers must evaluate the same input
revisions. Check out the **same PR commit** in each job, before running CI
setup. The producer runs `swl ci snapshot` instead of resolving MRs in
separate jobs. It uses the same anonymous MR lookup as `ci env` and writes
one compact JSON line to stdout (notes and errors go to stderr):

```json
{"version":1,"checkout":"0123456789abcdef0123456789abcdef01234567","inputs":[{"path":"common","repo":"swan-lake-common","mr":24,"rev":"89abcdef0123456789abcdef0123456789abcdef"}]}
```

Inputs are in manifest path order, including nested paths such as
`common/zwanenzang`. The JSON contains no URLs, credentials, or runner
paths; without a manifest it still records the checkout and an empty
`inputs` list. A producer can hand the same value to its own setup and
publish it as a step output for its workers:

```sh
snapshot=$(swl ci snapshot) || exit $?
printf '%s\n' "$snapshot" | swl ci env --snapshot - || exit $?
printf 'input_snapshot=%s\n' "$snapshot" >> "$GITHUB_OUTPUT"
```

On a worker, pass the trusted producer job's output through the step's
**environment**, not interpolated into shell code, then run:

```sh
printf '%s\n' "$CI_INPUT_SNAPSHOT" | swl ci env --snapshot -
```

`--snapshot FILE` also accepts a relative path to a downloaded file. Both
clients use the same validated snapshot: `ci env` installs the stock `nix`
wrapper and, if already available on PATH, a `determinate-nix` wrapper.
Use `$GITHUB_PATH` in the later steps as with ordinary `ci env`; invoke both
clients by name through that PATH and use `.` or `.#output` in the checkout
for evaluations and builds whose graphs must match. Snapshot mode checks the checkout HEAD
and exact path/repo/MR set at install time and on each wrapped evaluation
of that flake. It does **not** query the forge API. It reconstructs the same
MR ref URLs from the trusted forge base, with only the recorded full commit
IDs. If a pinned object can't be fetched, Nix fails; neither wrapper retries
with the current MR head or the original locked input.

For calls targeting the checkout, the wrappers add `--no-write-lock-file`
and refuse lock-writing commands, caller-supplied graph overrides (including
`--override-input`, `--override-flake`, and alternate lock files), and
`git+file:` root URL query parameters. An empty snapshot uses the
checkout's locked inputs with the same guards. Other commands, such as
`--version`, foreign flake calls and store-path calls, pass through. The
wrappers are for workflow calls on the checkout, not a sandbox for arbitrary
commands. This is the PR handoff only: to skip jobs, a gate must still verify
the actual graph (e.g. compare the checkout and declared pins to the wrapped
client's `nix flake metadata --json .` lock graph) and retain the normal build
when parity is unproven. Ordinary `swl ci env` without `--snapshot` is unchanged.

To reproduce a moved head locally, run
`cargo test --manifest-path tools/swl/Cargo.toml --test landing ci_snapshot`
with Rust, git and Nix on PATH, or run the packaged suite with
`nix build -L .#legacyPackages.x86_64-linux.tests.swl`. The fixture snapshots
root and nested inputs, advances both synthetic pull refs, builds the earlier
contents with stock Nix, and checks that the Determinate wrapper passes
identical arguments. It also checks that a pruned commit fails rather than
building the new head. No real forge access is needed for the fixture.

### Consumers at common's master

A consumer whose `flake.nix` declares `common` at `master`
(`github:binarin/swan-lake-common/master`, or without a ref) lands by plain
merges on the forge, with no `swl.toml`, promotion or relock: its MR locks
the commit of common's open MR, depends on that MR, and merges unchanged
after it. swl reads this from the declaration in `flake.lock`; consumers of
both kinds work side by side.

**`swl publish <consumer>`** opens common's MR ready, not as a draft (one
that is open as a draft stays so), then commits the consumer's `flake.lock` with `common` at that MR's head
(`lock-entry write`) and pushes the consumer. Rerun after new commits of
common, it moves the lock to the new head. It makes the consumer's MR depend
on common's; when the login may not, it says so and leaves that to `swl ci
link`. It refuses a `swl.toml`, an open MR for any input but `common`, and a
common checkout without the commit that the consumer's base locks. A common
HEAD that is in common's master already is locked by hand, with the
`lock-entry write` command that it prints.

**`swl start <consumer>#<MR>`** takes common's MR from the dependency, else
the open one of the same branch name.

**`swl status`** shows that MR below the consumer and waits for it. A CI job
with `landing` in its name that fails alone does not count as broken CI;
once common's MR has merged, the next step is to rerun it, which common's
CI does by itself (`swl ci rerun-landing`, below).

**`swl check`** accepts the switch itself (the declaration and the lock's
`original` moved to `master` in one MR), refuses `swl.toml`, and judges the
rest of the lock as for any consumer. Two other checks judge the commit that
`common` moves to:

- `swl ci landing-check [DIR] [--base REV]`: when the MR moves `common`,
  common's `master` on the forge has the new commit, and that one contains
  the commit locked at the merge base with the consumer's `master`, whatever
  branch the MR targets. It fails until common's MR has merged, so give it a
  job of its own that nothing needs, with `landing` in its name: `swl ci
  rerun-landing` reruns it then.
- `swl ci lock-check [DIR]`: the entry of `common` is the one that its
  commit on the forge gives (`lock-entry check`). For MRs and for master.

**`swl ci env`** builds with common and its zwanenzang from the forge, as
GitHub has no commit of an open MR. On an MR that moves `common` it takes
the locked commit merged into common's current `master`, or the newer of the
two when one contains the other; on a conflict it takes the locked commit
alone, and says so. Otherwise it takes the locked commit. The input of a
running experiment (`common-next`, declared at a branch) comes from the
forge too, at the commits that the lock has for it and for the zwanenzang
below it; the snapshot leaves these out. An idle slot has no commit of its
own. `swl ci snapshot` reads the commits once for all jobs:

```json
{"version":2,"checkout":"<HEAD>","locked":"<commit>","tested":"<commit>","master":"<commit>","zwanenzang":"<commit>"}
```

`tested` is what the jobs build. `master` is there only when `tested` is a
merge commit, which each job makes again from `master` and `locked` (fixed
identity, dates from the two). The `nix` wrapper, and the `determinate-nix`
one where the job has it, carry the overrides. `SWL_COMMON` in `$GITHUB_ENV`
is the flake of `tested`, for later steps that run common's tools:

```sh
nix run --no-write-lock-file "$SWL_COMMON#ci-matrix-gate" -- "$PR_HEAD_SHA"
```

Run the gate without `--swl-snapshot`: the wrappers already carry the
overrides.

**An idle `common-next`** is declared `follows = "common"` there. `swl
experiment start` turns that into the url of the experiment's branch, and
`swl experiment abandon` restores it. An experiment that works lands with
plain merges: common's MR, then an MR of the consumer that moves `common` to
it and restores the `follows`; `swl experiment promote` refuses it and says
so.

**`swl ci link [<repo>#<MR>]`** is for a `pull_request_target` job. It makes
the MR depend on the open common MR that has the locked commit (of several,
the one with the fewest commits after it). When the MR targets another
branch than `master`, it also depends on that branch's open MR, and the
command exits 1, so the job stays red until the MR is retargeted. Rerunning
is safe. It needs `SWL_FORGE_TOKEN`, whose user may write to the consumer's repo (scopes
`write:issue`, `read:repository`), and no checkout: it reads the MR's
`flake.lock` through the API, as data.

**`swl ci rerun-landing <consumer>... [--dry-run]`** reruns the landing check
of the consumers' MRs once common's `master` has the commit they wait for.
Common's `landing-rerun.yaml` runs it on each push to `master`; by hand it
does the same, with fj's login when `SWL_FORGE_TOKEN` is not set. The user
needs write access to the consumers (scope `write:repository`).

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

A job gets swl itself from the forge, at a commit of common's `master`: the
one that the checkout locks when it is there, else the newest. For `swl ci
link`, whose job has a token, it is always `ref=master`.

```sh
forge=https://forgejo.lynx-lizard.ts.net
common=binarin/swan-lake-common
rev=$(jq -r '.nodes[.nodes[.root].inputs.common].locked.rev' flake.lock)
at='ref=master'
if [ "$(curl -fsS "$forge/api/v1/repos/$common/compare/master...$rev" | jq .total_commits)" = 0 ]; then
  at="rev=$rev"
fi
nix run --no-write-lock-file "git+$forge/$common?$at&shallow=1#swl" -- ci env
```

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

### `swl finalize [DIR] [--wait [--timeout S] [--interval S]]`

On the consumer's MR branch, after shared MRs have merged:

1. For each entry, the MR state (anonymous API). Open, closed or unknown
   entries stay.
2. For merged entries, relock their root inputs with the real `nix flake
   update <inputs> --refresh`, into a scratch lock. What the input's
   `flake.nix` URL resolves to decides: for `common`, `swan-lake-current` on
   GitHub, so the change must be promoted and mirrored. An entry is satisfied
   when its MR's merge commit is in the history of the rev now locked at its
   input path (asked of that source by a history-only fetch). A nested entry
   (`common/zwanenzang`) is satisfied through its parent's relock.
3. Only root inputs with a satisfied entry are relocked. The new lock may
   differ from the old one only below those inputs: other nodes and root
   edges, other inputs' graphs (shared nodes included) and new nodes are
   checked, and the result must pass the pin policy.
4. One commit on the current branch, of `flake.lock` and `swl.toml` only
   (satisfied entries removed, the file deleted when empty):
   `swl: land swan-lake-common#24 (common)`, with the old and new revs in the
   body. Nothing is pushed.

It refuses a detached HEAD and uncommitted changes to `flake.nix`,
`flake.lock` or `swl.toml`. When nothing is satisfied it says why per entry,
commits nothing and exits 1; so does a `swl.toml` without entries, which
should be removed. `--wait` polls (default every 10 s, for up to
300 s) while merged entries are not yet reachable, then finalizes what is.

`finalize` is a building block of `swl land`, which pushes its commit to
the MR branch and requests the merge. By hand: push the commit to the MR
branch (fast-forward) and merge the MR once its CI, whose `swl check`
accepts the landing, is green. When entries remain, the commit is a partial
landing, which the MR's `swl check` accepts too; rerun `finalize` once the
rest has landed. `swl publish` refuses to push a lock change.

### Landing

`swl land [WORKSPACE|REPO#MR...] [--keep] [--direct [--force]] [--workspace NAME|TICKET|PATH] [--bump] [--follow]`
queues changes for the lander, which lands them (see [The lander](#the-lander));
`swl land --all [--dry-run | --yes] [--keep] [--direct [--force]] [--bump] [--follow]`
queues every change that is ready (see [Landing everything ready](#landing-everything-ready));
`swl land --foreground [WORKSPACE|REPO#MR...] [--dry-run] [--keep] [--direct [--force]] [--workspace NAME|TICKET|PATH] [--follow [--bump]] [--timeout S] [--interval S]`
lands in-process, as described here (`--dry-run` is in-process too). It
takes the workspace's change to master, and `swl land CONSUMER#MR` (or
`--from CONSUMER#MR`) does so for a published change: it runs `swl start --from` first (or reuses
its workspace, `--workspace NAME|TICKET|PATH` or
`<workspaces>/<consumer branch>`) and lands there;
a consumer MR that `swl status --from` shows as landed has nothing left to
do (with `--workspace` selecting an existing workspace, that is removed).
The default `land --from` lookup reuses a uniquely matching full branch-name
workspace, including a differently cased or zero-padded name (not a ticket-prefix
search); ambiguity is an error. This is an existing-operation lookup, unlike `start`'s duplicate-name
refusal.

`--follow` (`-f`) shows the lander's queue live until it has no work (see
[The lander](#the-lander)); with `--foreground`, it follows the in-process
run (see [Following in-process](#following-in-process---foreground---follow)).

Common's MR alone (`swl land swan-lake-common#5`, without `--workspace`)
lands in a consumer checkout of common, `swan-lake-common`, which a
workspace of another consumer's change on the same branch cannot take
(its layout refuses a consumer of common that nothing overrides, or the
branch is checked out there already). So when the workspace found by the
branch holds other consumers and no `swan-lake-common`: one of them whose
`swl.toml` names the MR has it as its entry, and the MR lands with that
change; `land` refuses before it writes anything, exit 2,
`swan-lake-common#5 lands with swan-lake#12, whose swl.toml names it, in the
workspace <name>: land swan-lake#12 instead; nothing was changed` (`land
that workspace instead (swl land <name>)` when the consumer's MR cannot be
read). When none of them names it, the MR lands in a workspace of its own
beside that one, `<workspaces>/<branch>-swan-lake-common`, said as `the
workspace <name> of branch <branch> holds other consumers:
swan-lake-common#5 lands in <dir>`; rerunning finds that one again.

It is stateless: each run reads the state as `swl status` does (the
checkouts, the manifests, the forge and the mirror), does what it can, and
stops at the first step it cannot do, saying what it waits for and for
whom. Rerun it to continue. The steps:

1. The shared MRs that the consumers' `swl.toml` entries name (a nested
   entry, `common/zwanenzang`, is refused before anything runs, see
   [`swl.toml`](#swltoml)). An open MR whose head does not
   contain its base's tip is rebased onto it and pushed with a lease first,
   as `swl refresh` does (see [Refresh](#refresh)): in a scratch worktree,
   then its workspace checkout is moved to the pushed head; an MR without a
   checkout in the workspace (or, in a `--from` dry run, without a
   workspace) needs none. It says why first: `<base> moved flake.lock since
   the merge base (a bump or a landing): rebasing it (CI reruns once
   pushed)`, or `<branch> is behind <base> by N: rebasing it (CI reruns once
   pushed)`. Once pushed, its CI is pending, so its merge is scheduled
   below.
   When the MR is not the change's own (into another branch, from a fork),
   the checkout does not allow it (changes or untracked files, another
   branch, a HEAD other than the remote branch's), the branch has merge
   commits, or the rebase conflicts, it waits for anyone, with the reason;
   nothing is merged.

   Then, before any shared MR of the change merges, the gate: each
   consumer whose `swl.toml` names an open shared MR must have its MR open
   (or merged), is brought onto its base first (rebased and pushed as in
   step 3), and its CI, which builds against the shared MRs' heads (`swl
   ci env`), must be green, so that a consumer that the shared change
   breaks (an option dropped that its master, rebased in, still uses)
   stops the landing before common's master or `swan-lake-current` has
   the change. The gate fails closed: a consumer MR that is closed waits
   for the owner (`<consumer>#<MR> is closed, so its CI cannot gate
   <shared>#<N> at <rev>, which are not merged: reopen it on the forge`),
   a consumer without an MR for anyone (publish it), one whose MR cannot be
   read for nobody. Pending (or no status yet) waits for nobody:
   `<consumer>#<MR> waits for its CI against <shared>#<N> at <rev> before
   they merge`; failing waits for anyone: `<consumer>#<MR>: CI failing
   (<state>) against <shared>#<N> at <rev>, which are not merged`. A green
   CI counts only when it is newer than each shared head it built against:
   `swl ci env` reads the shared MRs' heads when the job starts and records
   nothing, so the run is dated by Forgejo Actions run ids, which grow with
   each run on the forge: the consumer MR's latest `pull_request` run (of
   that MR, `#<MR>`; runs dispatched by hand or of other MRs do not count)
   of each workflow at its head must be newer than the first run at each
   open shared MR's current head (the run that the push of that head
   started). A shared head rebased since (by this run, or onto an earlier
   landing of a batch) so makes the consumer's green stale: its CI is run
   again, the consumer MR closed and reopened (its workflows run on
   `reopened`), `run the CI of <consumer>#<MR> again (its green CI ran
   before <shared>#<N> was at <rev>): close and reopen it`, and it waits
   for nobody. Re-running its jobs on the forge does not count (the runs
   keep their old ids): push to its branch, or let swl reopen it. Once one
   of its runs is newer than every shared head's first run, its CI counts
   though another workflow's run is older (one that does not run on
   `reopened`): it is not closed and reopened again. A reopening that
   fails leaves the MR closed, an error that says so (`<consumer>#<MR> is
   now closed: …`); the next run waits for the owner to reopen it. A
   shared head without a run yet waits for nobody (when none comes,
   Actions did not start one: an outage, or a path filter that skips it;
   push the head again); a consumer without runs at its head (CI that is
   not Forgejo Actions) is not dated, its status counts. `--direct` waits
   the same, and a failing CI stops likewise (`or add --force to merge
   them anyway`); only with `--direct --force` is the CI not read. In a
   batch each change passes the gate at its turn, after the changes before
   it landed, onto bases that hold them.

   A draft (`WIP:`
   title) is marked ready (its title without the prefix); a draft without
   that prefix is for anyone to mark ready on the forge. Then it is merged
   with Forgejo's API,
   `POST /repos/{owner}/{repo}/pulls/{n}/merge` with `{"Do":
   "fast-forward-only", "delete_branch_after_merge": true,
   "head_commit_id": <the head read>}`, after a fresh read of the head's
   combined commit status:
   - green (`success`): a plain merge, now. Forgejo deletes a pending
     schedule when it merges, and a stale one on a merged MR does nothing
     (relied on, not verified against the real forge);
   - pending, no status yet, or unreadable: the same request with
     `"merge_when_checks_succeed": true`. Scheduled (201, or 409 "already
     scheduled"): it waits for CI, then merges; nobody waits, rerun. When
     the status reads green right after scheduling, a direct merge is
     attempted in the same run;
   - failing: fix CI first, for anyone.

   `head_commit_id` makes Forgejo refuse a direct merge of a head that
   moved (409, rerun). A scheduled merge is different: Forgejo merges the
   head that gets the success event, which need not be the head read.

   No merge is requested, now or scheduled, for a head that cannot be a
   fast-forward: first the base branch is fetched into the repo's source
   (`+refs/heads/<branch>:refs/remotes/<remote>/<branch>`, and the MR's
   pull ref when its head is not there), and a head that does not contain
   the base's tip is not mergeable by fast-forward, as below. Forgejo
   (17) answers a fast-forward-only merge that it cannot do with HTTP 500
   and an empty message; after a 500 the base is fetched again, and a head
   that does not contain it is not mergeable by fast-forward. Any other 500
   is an error. When the ancestry cannot be told (a repo not in the
   config, a base without a remote), the merge is requested as before.

   Forgejo (17.0.1) starts a scheduled merge only on a later commit status
   event: scheduled while the checks are green already, it answers
   "scheduled" and never merges. So `land` merges a green MR directly, and
   never says it waits for CI while the status is green. A direct merge
   that is refused never loses a schedule: the schedule is kept, or
   requested when the run has not made one, and the 405 is told by its
   reason (`not allowed to merge [reason: …]`, as Forgejo's source words
   it):
   - a required status check that has not passed (one green so far covers
     only the statuses reported): it waits for nobody, rerun, while a check
     of the head is pending (a pending status, or an unfinished Actions run
     at the head). Once none is (the combined status green, every run
     finished), the check is one that no run reports, such as a workflow
     that the change renamed: it waits for the owner, naming the contexts
     that the base branch's protection requires (its `status_check_contexts`,
     globs, from `GET /repos/{owner}/{repo}/branches/{branch}`) with no
     status on the head, when the forge says them; fix the branch
     protection, or land it with `--direct`;
   - approvals missing, changes or official reviews requested: it waits for
     the owner, `approve <repo>#N on the forge`;
   - the head behind the base: `rebase <branch> onto <base>: rerun swl
     land, or swl refresh`, for anyone, as for a 409 that is not a
     fast-forward (the base moved after it was read);
   - anything else, such as `User not allowed to merge PR` (the merge
     whitelist, permissions): it waits for the owner, `merge <repo>#N`.
     When scheduling is refused too, that is only reported.

   An MR merged by hand (or by its schedule) meanwhile is merged: on to the
   next step. Forgejo answers a merge or a `--direct` marking of an MR
   merged already with an empty-message 405; when the MR does not read
   back merged, that waits for nobody: rerun. A closed MR: reopen it, or
   drop the entry. A shared checkout that is not
   published (local, needs publish) stops with its `status` step.
2. Promotion, for a merged MR whose input the consumer's `flake.nix`
   declares at a branch other than the repo's base branch (common's
   `swan-lake-current`; zwanenzang, pinned at master, needs none): when
   that branch on the forge is an ancestor of the merge commit,
   `git push origin <merge commit>:refs/heads/<branch>` from the repo's
   source, never forced, after listing each commit it moves the branch over
   (`<rev> <subject>`; also earlier commits of master not promoted yet);
   skipped when it has the commit. A refused push (a
   protected branch) waits for the owner, with the exact command; a push
   that is no longer a fast-forward (the branch moved since the fetch)
   waits for nobody: rerun. Then the
   declared source (common's GitHub mirror) must have it: polled every
   `--interval` (default 10 s) for up to `--timeout` (default 300 s), as
   `finalize --wait`; after that, rerun.
3. Each consumer: when every entry is satisfied, `finalize` (no partial
   landing is pushed; otherwise it says what it waits for), then the
   landing commit is pushed to the consumer's MR branch (fast-forward
   only: other unpushed commits are refused, `swl publish` them first), and
   after the forge has seen the new head, its merge is requested as above.
   Before finalizing, a consumer branch at its remote head that does not
   contain its base's tip is rebased as a shared MR is, saying why likewise
   (a landing commit not pushed yet is pushed first, and rebased in the next
   pass); swl's own landing commit at its tip is made anew when the base
   moved `flake.lock` (see [Refresh](#refresh)). This needs no `swl refresh`
   first, also when `status` suggests one.
   The consumer MR (found by the pull ref at the branch head) must be open,
   for that branch, and at the remote branch head; else it stops for anyone
   to check it on the forge. A draft is marked ready. A consumer without
   entries just has its merge requested. An obsolete consumer MR (its change
   is in its base already, see [Status](#status)) is not rebased, finalized
   or merged: `land` closes it, after a comment on it that names the base
   commit that has its change (merging it would change nothing, so it
   counts as landed); a dry run says `would close <consumer>#<MR>: …`.
   Closed so, it counts as landed, and the other consumers of the change
   land as usual. A bump MR's branch (`swl-bump-common`) is deleted then,
   as the delete after a `--direct` merge (a failure is a warning): `swl
   bump` stops at a closed bump MR at its branch's head, and without the
   branch its next run opens a new MR. A refused close waits for the owner.
   (`swl bump` closes its own, see [Bump](#bump).)

   Common as a consumer (a common-only change), once its MR merged, is
   promoted as in step 2, in its own consumer step: like any consumer step,
   in the order of the consumers (by name), so only once those before it
   are done. (`swl start` refuses common as a consumer beside a consumer
   that locks it, see [Workspace layout](#workspace-layout): this is a
   layout made by hand, or with consumers that do not lock common.) Its
   merge commit is pushed to the branch that common's
   consumers declare (`swan-lake-current`), and their declared sources (the
   GitHub mirror) are waited for. The branch and the sources are those that
   `swl bump` promotes to (see [Bump](#bump)): one declared branch; when
   they cannot be read (none or several branches declared, or a fetch
   failed) it stops, waiting for nobody.
   Earlier commits of master that were not promoted go along; each commit
   that the push moves the branch over is listed first (`<rev> <subject>`),
   as for any promotion. After the push it prints `next: swl bump`, to move
   the consumers to it; it does not run `bump`. `land --from
   swan-lake-common#N` of such a merged MR promotes it too, without a
   workspace (in the one `--workspace DIR` names, when that exists), and
   says it has landed only once promoted and mirrored.
4. When every consumer MR is merged (or closed as obsolete), the
   workspace is removed, unless `--keep`, by the rule of `swl ws prune`
   (see [Commands](#commands)),
   after a pruning fetch of each checkout's base remote, so that the merges
   are in the bases and the merged branches gone: each checkout that holds
   nothing not in its base, and is still as it was judged, is removed from
   its source with `git worktree remove`, its ignored files with it (named,
   but the generated `.envrc.local`, `.direnv/`, `result*` links and
   `.swl`), after its now merged local branch is deleted with `git branch
   -d` (the checkout is detached at the base first; a branch merged rebased
   goes after the worktree, from the HEAD judged only). A checkout with
   uncommitted changes or untracked files (but the generated
   `.envrc.local`), an ignored git repository, or whose HEAD is not in its
   base (but merged rebased), or that is not a worktree to remove (as for
   `ws remove`), is kept, and said so; so is one whose branch git refuses
   to delete. The checkout of an MR closed as obsolete, whose HEAD is in
   no base, goes when it is clean (as above) and its commits are on
   remote branches or came from the remote (as `ws remove` tells them
   pushed), its branch after the worktree, from the HEAD judged only; else
   it is kept, and said so. Then, when every checkout is removed, `.swl` and the
   directory go; a directory with other files is kept, and said so. A
   workspace where no consumer landed through a merged MR (its MR merged, also once the merge deleted its branch and a
   fetch pruned it, or its pushed branch, now in the base, the head of a
   merged MR) has nothing to land and stays. Run from inside the
   workspace, `land` changes to the directory that holds it (the
   workspaces directory) before it removes the first checkout, so that
   what runs after (the next change of `swl land A B`, the bump) is not in
   a removed directory; when the old current directory is gone, it says
   `the current directory was in <workspace>; cd out of it`, and writes
   the workspaces directory to `$SWL_CD_FILE` (see `hook`), so that the
   `swl` shell function goes there.
5. After a run that exits 0, but for a dry run, it runs `swl views`
   quietly: a section `views` with the views it fast-forwarded or skipped,
   nothing for those up to date. Its problems are warnings there; they
   never change the exit status.

An MR of the change that has landed has its leftover CI cancelled: the
forge goes on running the MR's own runs of workflows that no check
requires (nixos-config's `fork-pr.yaml`) after the merge, while the base's
run builds the same commit (every merge is a fast-forward), and both hold
runners. Landed means that the forge shows the MR merged, or that its
head is in its base (pushed there by `--direct`, see below). That is an MR
merged by this run, or one found merged that was merged earlier (by its
schedule, seen on a rerun); `land` does not wait for a scheduled merge in
order to cancel, the rerun does it. `land --from` of an MR that has
landed, without a workspace, does it too. Of each workflow that the repo's
`cancel_after_merge` lists (see [Config](#config)), the MR's runs at its
head that are not finished (`waiting`, `running`, `blocked`, …): `GET
/repos/{owner}/{repo}/actions/runs` with `head_sha` and `workflow_id`,
the runs matched again by those, by their event `pull_request` and, when a
run has one, by its `prettyref` `#N` (not with `event=pull_request`: Forgejo
17's filter leaves out the runs of a push to the MR's branch); each is cancelled, `POST
/repos/{owner}/{repo}/actions/runs/{id}/cancel`, a step of the MR's
section: `cancel CI run <id> (<workflow>) of <repo>#<n>` (`would cancel …`
in a dry run, which cancels nothing). A repo without the list gets no such
request. A cancel that fails (refused, a forge that cannot be reached, runs
that cannot be listed) is a warning step: it never stops the run or changes
its exit status. Forgejo (17.0.1) reports each job of a cancelled run as
a `failure` status of the MR's head, which is the base's tip now, so the
combined status of that commit is `failure` while the base's own runs are
green; swl reads the CI of open MRs' heads only, so it does not see it.

A consumer at its base (`no change`, `not a change`) is skipped, unless the
workspace's branch has an open MR in its repo (see [Status](#status)): then
`land` stops there, for anyone, with `git -C <checkout> switch <branch>,
then swl land` and the `swl land --from` alternative, before anything is
merged or removed. When that lookup (or the one of the consumer's own
branch) fails, `land` stops there too, to rerun, rather than land the rest
and remove the workspace. When every consumer is at its base, the workspace does
not hold a change: `land` refuses, for anyone, saying where each consumer
is, instead of saying it has nothing to land. The hint is not `swl land
--from` alone because it reuses a matching workspace and `start --from` keeps
an existing checkout as it is: into this workspace it would leave the consumer
detached. To join elsewhere, pass `--workspace <new-path>` explicitly.

Common's MR of a running experiment is not landed by `land`: an MR of
common whose head branch a configured consumer's base `flake.lock` locks as
a `common-next…` root input (its `original` ref), other than the branch the
consumers declare for common (`swan-lake-current`) and common's master.
There is no marker: an MR is one while a consumer's base locks its branch
so, or while a consumer's start branch does (`swl-experiment-start-<input>`
on its remote, not in its base, whose `flake.lock` locks `<input>` there:
the experiment is starting, see [Experiment](#experiment)). Merging it
would promote it and move every consumer; `swl experiment promote` lands
it, as a step of the promotion. `land` stops at it, open or
merged, in step 1 (an entry of a consumer's `swl.toml`) or in step 3
(common's own MR as the consumer), before it is rebased, marked ready,
merged or promoted, and before its leftover CI runs are cancelled, for the
owner, whose promotion it is (exit 3): `<repo>#<n> is the running
experiment <input> of <consumer>: swl land does not merge or promote it;
swl experiment promote lands it`, and for the `swl.toml` entries that name
it `; remove its swl.toml entry (<consumer> <input path>, …): swl publish
writes none for it`. No consumer's `swl.toml` should name it: the
experiment's inputs lock its branch itself, not an entry, so `swl
publish` writes none (see `swl publish` under [Manifest and
landing](#manifest-and-landing)), and `swl experiment start` uses none
either. So do `--direct` and `land --from` (of
a consumer MR that names it, or of common's MR itself), the latter before
it makes or reuses a workspace; `--dry-run` shows the stop. No option of
`land` overrides it. `swl refresh` stops at it likewise (see
[Refresh](#refresh)). A workspace whose consumers hold no change but that
has a checkout on a running experiment's branch (see [Status](#status))
stops at that row's step instead of suggesting `swl publish`:
`<checkout>: the branch <branch> is the running experiment <input> of
<consumer>: swl experiment promote lands it, not swl land; next: swl
experiment promote`, for the owner (exit 3), or `next: fix it on master
instead (…)`, for anyone (exit 4), for local work on it. When the
consumers' bases cannot be read, whether an MR of common is an experiment
is not known: its row is `unknown` (see [Status](#status)), and `land`
stops there, waiting for nobody. A merged MR whose branch was deleted by
hand is not seen as one (see [Status](#status)): by then master has its
commits, and the promotion goes on through `land`, `bump` or `promote`.

`land` stops for anyone (exit 4) at an open MR of the change whose head's
`flake.lock` declares a root input at a `swan-lake-next…` fork branch (its
`original` ref), which `swl check` lets an MR do (rule (v) under `swl
check`) but master must never lock: `<repo>#<n> declares <input> at <ref>,
… in flake.lock: swan-lake-next fork branches are an experiment's, and
master never locks them; an experiment lands through swl experiment
promote, which declares them at swan-lake-current first`. It stops so in
step 1 (an entry of a consumer's `swl.toml`) or step 3 (a consumer's own
MR) before it writes anything, with `--direct` and `--dry-run` too, and
`land --from` before it makes or reuses a workspace; queueing (`swl land`
without `--foreground`) refuses such a change, nothing queued. `swl
experiment promote` merges below this guard, after its URL flip.

`--direct` is for the owner: it replaces the merges of steps 1 and 3, for
every MR of the change, and nothing else (rebases, marking ready,
promotion, finalize, the workspace removal stay as above). Per MR, its head
fetched into the repo's source with its base branch:

1. it cancels the MR's scheduled merge, if any (`DELETE
   /repos/{owner}/{repo}/pulls/{n}/merge`; a 404 is none);
2. it pushes the head to the base branch from the source, `git push origin
   <head>:refs/heads/<base>`, never forced; the MR has landed then, and its
   leftover CI runs are cancelled as above, also when the marking that
   follows is refused;
3. it marks the MR merged at the head, `POST
   /repos/{owner}/{repo}/pulls/{n}/merge` with `{"Do": "manually-merged",
   "MergeCommitID": <head>}`;
4. it deletes the MR's branch, `git push
   --force-with-lease=refs/heads/<branch>:<head> origin :refs/heads/<branch>`
   (a branch of the repo itself only; a failure is a warning). Unlike the
   forge's merge, a deleting push closes every open MR that has the branch
   as its head or base: such a branch is kept, and said so (as is any when
   the open MRs cannot be listed, with a warning).

It does not wait for an MR's own CI: pending, missing or unreadable checks
are a warning. Failing checks stop it for anyone, as for `land`, unless
`--force` (which implies `--direct`), which goes on with a warning. The
consumers' gate before the shared MRs merge (step 1) still waits for
pending or stale consumer CI; only `--force` skips it. The
push asks nothing of what the forge's merge asks for (approvals, required
checks), as the push step says; who may push is the branch protection's
business alone, swl checks no identity. A refused push waits for the
owner, with the exact command, as a refused promotion does (the MR's
scheduled merge is cancelled by then; `land` schedules it again); a base that
moved since the fetch waits for nobody, rerun; a head that does not contain
the base's tip is rebased first, as above. A refused marking waits for the
owner: naming the repo setting "Allow manual merge" when the forge says the
merge style is not allowed (the setting is off; the API does not tell it
beforehand), else with the forge's reason (the merge whitelist). A rerun
that finds the head in the base and the MR open (after such a stop, or a
run that stopped after the push), `swl land --direct` or `swl land --from
<consumer>#<MR> --direct`, only marks it (3, then 4), after cancelling its
leftover CI runs as after the push; an MR that the forge shows merged
(Forgejo may detect the push as a manual merge itself) is passed over. Its
consumer MR is the open MR of the consumer's branch, as the forge lists
them. The stops of a `--direct` run say to rerun `swl land --direct`.
`--dry-run --direct` prints each cancel, push, cancel of a CI run, mark and
delete it would do. `land` never switches to `--direct` by itself: when it
stops for the owner at a merge the forge refused (permissions, the merge
whitelist, approvals), it adds `or, as the owner, swl land --direct pushes
it to its base instead`; and a consumer MR in its base but open (pushed
without the forge's merge) waits for the owner, `swl land --direct`
marking it, where `land` (also `--from`) would otherwise find nothing to
land; it has landed, so its leftover CI runs are cancelled first.

`--dry-run` reads as a run does and prints the first writes it would do and
what follows, writing nothing (no forge request other than reads, no push,
commit or removal), and needs no fj login for that (only for private
repos' reads); with `--from` and no workspace yet, the plan for the shared
MRs. Exit status: 0 when everything has landed or there is nothing to land
(and for a dry run), 3 when the next step waits for the owner, 4 when it
waits for anyone, 5 when it waits for nobody (CI, the mirror, the forge:
rerun later), 2 on errors. `--from` an MR whose head is in its base while
its `status --from` row is `unknown` waits for nobody, with the row's
reason: it is not joined, as it may have landed.

A green combined status covers the statuses reported so far, and "merge
when checks succeed" waits for the checks that the branch protection of the
base branch requires; with none required, either can merge before `swl
check` has run (Forgejo refuses a direct merge only while a required check
is not green). Each repo's master protection must therefore require the
`swl check` status (and CI) for `land` to be safe.

#### The lander

`swl land X…` without `--foreground` queues the changes and returns; the
lander lands them. The lander is a daemon, one per user and umbrella (the
directory of the configured `workspaces`), started detached (a session of
its own) by `swl land` when none answers on its socket, and by any other
swl command (but the shims, `hook`, `agent-hooks` and CI's) that finds
work in its queue and none running, so that a crash or a reboot loses
nothing; no service manager is involved. It exits after 10 minutes
without work. It runs with its starter's environment, but for what
belongs to a workspace or a dev shell: `PATH` loses every `.swl/bin`
and every directory inside the configured `workspaces`, and
`DIRENV_DIR`, `DIRENV_FILE`, `DIRENV_DIFF`, `DIRENV_WATCHES`,
`IN_NIX_SHELL` and `SWAN_LAKE_OVERRIDES` are dropped. It needs fj's
login, which `swl land` checks before it queues anything, and
`$XDG_RUNTIME_DIR`, which holds its socket,
`swl-lander-<hash of the umbrella's path>.sock`.

Its files are in `<umbrella>/.swl-lander/`: `queue.json`, the queue, which
`swl land` and the lander change under the lock of `queue.lock`;
`daemon.lock`, locked by the running lander, naming its pid; `log/`, a log
per lander lifetime (`<start time, UTC>-<pid>.log`, the lander's stdout
and stderr too), each line `<time> [<entry>] <text>` (`[lander]` for the
lander's own), kept 30 days. A client says its version on the socket (a
line of JSON each way): the same one wakes the lander, which takes up the
queue at once; another one (another `swl --version`, or another
executable) makes the lander restart: it lets the run in flight end,
writes the queue and exits, and the client starts its own swl as the next
lander, which waits for the old one's lock.

`queue.json` names its format (`"format": 3`; a file without one is of
the running swl's). A swl that finds a newer format than its own reads
nothing and changes nothing: `swl land` (also `--drop` and `--follow`)
fails with `the lander queue is from a newer swl (format 4): update swl`,
without saying hello to the lander (which would restart it as the older
swl), and `swl ls` says so in place of the queue. A lander that finds it
leaves it be, without work, until the newer swl's hello restarts it.

The lander lands what boards its merge train ([Merge trains](#merge-trains))
in the train, and runs the follow engine (below) over the other live
entries (queued with `--direct` or `--force`), one plan, with no deadline, never while a train
runs: they wait for the running train to end, and no train forms while
one of them has not settled (`swl ls` says `queued: waits for <entry>` of
a change for the train meanwhile). An entry queued with `--direct` or
`--force` does not wait for a train that has not begun landing: that train
is cancelled (the log says `train 3 is cancelled for <entry>, which lands
on its own first; queued again: <its entries>`), the entry lands, and the
next train forms on the master it leaves, reusing the open train MRs. A
train that has begun landing (common's master pushed) goes on, and the
entry waits for it (`<entry> waits for train 3, which has begun
landing`). Among them, an entry queued while others land joins the end
of its lanes at once (the order rules stay: within what is queued
together, common first, then the changes that land an MR of common, then
the rest; a landing of common holds the later lanes until it is promoted;
an MR of common that a queued change's `swl.toml` names lands with it).
`--direct` and `--force` move an entry to the front of its lanes; given
again for an entry that is queued already (`already queued; --direct from
its next run`), they take effect at its next run. Its flags (and
`--keep`) are the entry's own.

An entry that stops on the owner or on anyone, fails 3 runs in a row, or
is skipped (it needs an MR of an entry that did not land) is parked:
it stays in the queue as `stopped (owner): <reason>`, `stopped (anyone):
…`, `failed: …` or `skipped: …`, and the others go on. The lander never
runs it again by itself: `swl land X` queues it again (`queued again (it
was …)`, with the flags given then), `swl land --drop X` removes it. An
entry that landed leaves the queue; its lines stay in the log. A landing
makes no bump due: the next train's closing commits relock a consumer
behind common. After `--bump`, `swl bump` runs as a last entry once no
other entry is live, also when no consumer is behind (a queue written by
an older swl, with a bump due after a landing, drops that bump, and its
per-repo trains, whose entries board the next train). `notify-send` tells each
parked entry (`swl land: swan-lake#12 stopped (owner)`, the reason as the
body) and the drained queue (`swl land: the queue is drained`); a missing
or failing `notify-send` is a warning in the log. While it has live
entries the lander holds the run locks (below) of their repos (a train,
every repo's), so that `swl land --foreground` and `swl bump` of them
stop; it lets go of them once the queue drains.

`swl ls` (also `--local`) lists the queue after the workspaces: a row per
entry, its lanes, stage (`queued`, `running`, `waits: nobody`, `lands
with`, `in train`, or parked) and what it waits on, a parked one with
when it was parked (`stopped (anyone)  parked 1h02m ago: <reason>`);
the running train's row (`train 3`, its repos, what it waits for and
its MRs) with a sub-row per leg (named by its MR, `<repo>#<n>`, a
link, by `swl-train/<repo>` until the MR is opened, or by its repo when
it has nothing to test; its CI, its MRs and its relock; by its MR with
`its own CI` when that MR's CI is the leg's); a train of one MR has no
rows of its own, the MR's row (`in train`, `train 3: CI pending in
swan-lake#12`) stands for it; then the bump when one is due. An entry that
boards, queued while a train runs, says `queued: for the train after
train 3`. Each MR that an entry's `swl.toml` names and that is not queued
itself has a row of its own right after that entry, a link, in its state:
`swan-lake-common#211  in train  with nixos-config#572 (its swl.toml)`;
in the summary below, with the entry's time from its queueing.
`swl land --follow` shows it live (with the lines of the log under it on a
terminal, the lines as they come elsewhere) until the queue has no work,
then the table as the summary, the entries that left it since following
began included: one that landed with the time from its queueing (the
last) to its landing, `swan-lake#12  landed  14m02s  from queued to
landed`, and each train that landed since, with the time from its first
build (a train built again counts from its first) to the push of its last
master, `train 3  landed  9m40s  from its first build to the push of
master, landing <its MRs>` (the log says it too: `train 3 landed: common
at <rev>, 9m40s from …`, `landed with train 3, 14m01s after it was
queued`). An entry parked before following began says so as in `swl ls`
(`parked 1h02m ago: <reason>`), one parked since then its reason alone.
`swl land X --follow` queues first. Ctrl-C ends the view,
not the landings. Its exit status is as `--foreground`'s (below) for the
entries it queued, else for every entry. `swl land --log` prints the
newest log, `swl land --log X` the lines about X in every log.

`swl land` checks each change before it queues anything, as the land run
would: without an argument (and without `--workspace`, `--from`,
`--follow` or `--bump`) it refuses outside a workspace, `not in a
workspace: give the workspace or MR to land`; a workspace given must be one
(in the configured workspaces root, or with `.swl`), with a consumer
checkout, and at least one of its consumer checkouts on a branch other
than its base (one that is detached or on its base holds no change). A
refusal queues nothing.

`--timeout` and `--interval` are refused without `--foreground`, and
`--follow` is refused with `--all --dry-run`, which queues nothing;
queueing, `--drop` and `--log` exit 0, or 2 on errors.

After each look that landed something (a train, or an entry landed on its
own, also one found merged already), the lander runs `swl views` quietly,
as a foreground run does at its end (step 5 of [Landing](#landing)): each view
fast-forwarded is a line in its log, `[views] swl land: views:
swan-lake: fast-forwarded <view> from <rev> to <rev> (origin/master)`, and
each view skipped (on another branch, with uncommitted changes or commits
of its own) or that failed (a fetch) a warning, `[views] swl land: views:
warning: <repo>: <why>`; nothing for those up to date. A problem never
changes an entry's state. `swl land --follow` shows these lines with the
others, `running views` meanwhile, and ends only after them; so once
following a landing ends, the views are at master without `swl views`.

#### Landing everything ready

`swl land --all` queues every change that is ready, without naming them.
It reads the open MRs of every configured repo (as `swl ls` lists them).
A change is an open MR that no other open MR's `swl.toml` names, with the
MRs its own `swl.toml` names, which come with it as with `swl land
<MR>` (common's MR of a shared change is not queued on its own). It is
ready when it waits only on the owner or on CI, as `swl status
<repo>#<N>` tells it (its own CI still pending included: it boards),
reading a `WIP:` (or `[WIP]`) draft as ready, for the lander marks it
ready as it boards (`swl publish` opens every common MR so, also of a
change of common alone). A step `swl refresh` (a base that moved
`flake.lock`) does not leave it out: the landing rebases or relocks it.
Left out, each with the reason:

- swl's own MRs: a train MR (`swl-train/<repo>`), `swl bump`'s
  (`swl-bump-common`), common's MR of a running experiment;
- an MR into another branch than its repo's base (`merges into next, not
  master`);
- a change one of whose MRs is closed, a draft without a `WIP:` title
  (`mark it ready`), or has its own CI failing;
- a change whose status waits for anyone (`waits for anyone: <its next
  step>`, such as an obsolete MR to close), or for a publish (also in its
  workspace, found by its branch as the lander finds it: `its workspace
  <name> waits for a publish (<row>: swl publish <consumer>)`), or cannot
  be read.

It prints the set and what is left out, the second column aligned:

```
swl land: --all: 3 changes are ready:
  nixos-config#1                         CI pending (no status yet)
  swan-lake#2 (with swan-lake-common#1)  CI pending (no status yet)
  swan-lake-common#8                     CI green
swl land: --all: 2 left out:
  swan-lake#3                            swan-lake#3: its own CI is failing (failure)
  swan-lake#9                            swl's own: the lander's train MR
```

(a repo whose MRs cannot be listed is a warning line after them). With
`--dry-run` it ends there, `swl land: --dry-run: nothing was queued`, and
needs no fj login. Else, on a terminal (stdin), it asks `queue these 3
changes for the lander? [y/N]` before it queues anything: `y` or `yes`
queues them as `swl land <MR>...` would (in the order of a batch, common
first, with the flags given), anything else queues nothing and exits 2,
`swl: not confirmed: nothing was queued`. `--yes` queues without asking;
without a terminal and without `--yes` it refuses at once, exit 2, before
reading the forge. With nothing ready it queues nothing and exits 0.
`--all --follow` queues, then follows as `swl land X --follow`, its exit
status that of the entries it queued. `--all` takes no change arguments,
`--workspace`, `--from`, `--foreground`, `--drop` or `--log`.

#### Merge trains

The lander lands what is queued together, in a merge train across every
repo, with one CI round per repo and no bump MRs. Everything boards but
what is queued with `--direct` or `--force`, which lands on its own, as
above: consumer MRs, common's MRs alone, zwanenzang's MRs alone (`swl land
zwanenzang#7`, no manifest needed), shared changes (a consumer MR or
workspace with the common MRs its `swl.toml` names, and the zwanenzang
MRs that their `swl.toml` names) and changes of several consumers. A
change whose `swl.toml` names an MR of another repo (a consumer's that
names one of zwanenzang, common's that names a consumer's) is left out,
for anyone; one with a nested entry is refused when queued (see
[`swl.toml`](#swltoml)) and left out when republished so. One train runs
at a time; what is queued meanwhile boards the next train, or this one
when it is built again (below).

A train has a leg per repo: zwanenzang (below), common, each consumer (a
repo whose master locks common), and any other repo with an MR aboard. A leg is the branch
`swl-train/<repo>`: master, then a `--no-ff` merge of each MR head aboard
in queue order, `Merge <repo>#<n>: <title>` (the MR's URL as the body),
common's MRs in common's leg. MR branches are never rebased: an MR need
not be on its base to land. A consumer's leg ends in swl's closing
commit, `swl: train <n>: relock <inputs> to <rev>[, <input> to <rev>]`
(`; remove swl.toml`): it relocks `common`, and an idle `common-next…`
(one locked like `common`, declared at `swan-lake-current`), to common's
head in the train, and each running experiment's input to the head of
that experiment's leg (below), as `swl check` relocks (`nix flake lock`
from the lock, the moved inputs overridden to their new rev, nothing else
changed), and it deletes the `swl.toml` the merges brought (a leg of
another repo deletes it too). An
add/add conflict on `swl.toml` (two MRs that each add one) is no
conflict: the merge drops it. Nor is a bump of `tools/swl/version.nix` on
both sides: swl's merge driver merges it (see [Version](#version)). A merely lagging consumer, with no MR
aboard, gets a closing commit too, so every train relocks every consumer
to common's head; and when common's master is ahead of
`swan-lake-current` with no MR of common aboard (left by `--direct` or a
stopped `swl bump`), master is common's head, promoted when the train
lands.

swl force-pushes each leg at each build and keeps one draft MR of it per
repo, `WIP: swl: train <repo>`, opened when there is none (a leg parked
as the train lands leaves its MR open, for the next train); its body
lists the leg's MRs and closing commit. That
MR's CI (the `pull_request` workflows, `swl check` among them, which
accepts the relock on a train's leg: see [`swl check`](#swl-check-dir---event-mrmaster---base-rev---head-ref-branch))
is the leg's gate. A leg whose head has master's tree (no MR aboard,
nothing to relock) has nothing to test: no branch, no MR, no CI round, and
it counts as green. A leg whose head has the tree of its one MR's head
(that MR current with master, nothing to relock: the `--no-ff` merge
changes no file) was tested by the MR's own CI: no branch, no MR, no CI
round of its own; the combined status of the MR's head is the leg's, the
train waits for it while it is pending (`CI pending in swan-lake#12`),
and red parks the train as a red leg does (`train CI red in
swan-lake#12`). An MR behind master, or with others in its leg, gets the
train's CI run: its merge is a tree no CI has tested. Common's branch is
pushed to its head whenever a
consumer relocks to it. The consumers' legs relock to a rev that their
declared source (common's GitHub mirror) must have: their closing commits
are made, and their legs pushed, once each declared source has common's
head on `swl-train/swan-lake-common` (`waits for <url> to have <rev>`).
Trains are numbered (`train 3`) and logged as `[train]`, each change's
lines under its own name.

Zwanenzang is common's provider and joins every train: its leg, first,
is its master and a `--no-ff` merge of each zwanenzang MR aboard (no
closing commit), and common's closing commit relocks common's root inputs
of zwanenzang (declared at its base branch, without a rev) to that leg's
head, `swl: train <n>: relock zwanenzang to <rev>`, whenever common's lock
at its merges is not at it, forward moves only: so a zwanenzang MR merged
by hand reaches the consumers with the next train. Without an MR aboard
and with common's lock at its master, the leg is left out of the train.
Before common's closing commit is made, the leg's head is pushed as
`swl-train/zwanenzang` (also when the leg has nothing to test, or its CI
is its lone MR's own), and common's leg waits, unbuilt, until common's
declared sources of zwanenzang (its GitHub mirror) have that head there
(`waits for <url> to have <rev> on swl-train/zwanenzang`); the consumers'
legs are built after it. Common's closing commit then passes `swl check`
on common's leg (see [`swl
check`](#swl-check-dir---event-mrmaster---base-rev---head-ref-branch)).
A common MR that needs a zwanenzang MR names it in its own `swl.toml`
(written by `swl publish`), and the train boards them together.

Every train levels each running experiment (a branch of common that a
consumer's master locks as `common-next…`, see [Experiment](#experiment))
whose branch lacks common's head in the train, also when no MR of common
is aboard (an experiment left behind by an earlier landing): an
experiment already level has no leg. Its leg is the branch with common's
head merged in, `Merge master (<rev>) into <branch>`, as `swl bump`
levels it (see [Bump](#bump)): never a rebase, its `flake.lock` a
relock of the branch's own, each root input decided three ways, so that
its `swan-lake-next/<X>` pins stay; or common's head itself when that has
the branch. Its inputs are not moved: moving common's fork inputs or an
experiment's `swan-lake-next…` inputs stays `swl bump`'s. The leg is
pushed as `swl-train-next/<branch>` (and waited for in its inputs'
declared sources, as common's leg is) for the consumers' closing commits
to relock to; the experiment's branch itself is not touched until the
train lands. Nothing experimental gates the train: the leg has no CI of
its own and no train MR. An experiment that does not come level by a
merge is left out of the train, as it is, its inputs not relocked: its
branch is gone, it does not contain a rev a consumer locks it at, the
merge conflicts in a file other than `flake.lock`, or the locks do not
merge as `swl bump` merges them. The owner is notified once per train
(`swl land: train 3: experiment <branch> not levelled | <why>; … merge
master into <branch> by hand and push it, then swl bump`), the train's
row in `swl ls` has a sub-row `<branch>  not levelled`, and the train goes
on to land. A levelled experiment's sub-row is `<branch>  levelled  at
<rev>, level with <rev>; common-next of swan-lake; no CI gate`.

A change boards whole or not at all: the entries that share an MR (their
own, or one their `swl.toml` names, read from the MR's head as the train
is built, so that a republished `swl.toml` counts) or land with one another, and the
common MRs their `swl.toml` names. As it is built, it is left out, parked
for anyone in one notification (`swl land: swan-lake#12,
swan-lake-common#5 stopped (anyone)` for several entries), when one of
its MRs is a draft without a `WIP:` title (`mark it ready`), its own CI is
failing, it waits for a publish (its workspace, the entry's or
`<workspaces>/<branch>`, has a row whose next step is `swl publish`:
unpushed commits, changes, no MR), it is closed, it merges into another
branch, or its head declares a `swan-lake-next…` fork branch (as `land`
refuses it, see [Landing](#landing)). Its own CI still pending, it boards:
the train's CI is the gate.
A draft with a `WIP:` (or `[WIP]`) title, as `swl publish` opens a shared
MR, boards: queuing it is the go-ahead. As its change boards, any of its
MRs, common's or a consumer's, is marked ready, its title without the
prefix (`swan-lake-common#5 is marked ready: "<title>"`, as `--foreground`
marks it), the title its merge commit gets; it stays ready when the train
goes red or the change is left out later. One that does not merge cleanly
onto its leg so far is left out too, `stopped (anyone): <repo>#<n>
conflicts with <master or MR>`, naming master when it conflicts with
master alone, else the first MR of the leg it conflicts with: queue order
decides which of two conflicting changes stays. A change whose MRs merged
already leaves the queue landed.

While its CI runs, each look fetches every repo's master and reads the
train's MRs. When a master moved (a landing, `--direct`, any push), an
MR's head moved or it closed, or an entry left the queue (dropped, or
queued again with `--direct`), the train is built again with its entries
and whatever was queued meanwhile; nothing is notified. So it is when the
branch of an experiment the train levels moves (a commit pushed to it):
its leg is made again from the new tip, and the consumers relocked to
that. A leg that comes
out as it was (its master, MRs and relock unchanged) keeps its head and
its CI result: common's master moved, every leg is built again and every
CI runs again (the consumers relock to the new head); only a consumer's
master moved, that leg alone, unless what was queued meanwhile boards
other legs too. A leg's head that is not kept (also when the train ends,
none of its changes boarding any more, and when a leg rolls forward,
below) has its train MR's unfinished runs at that head cancelled, of the
workflows `cancel_after_merge` lists for its repo; a failure is a warning
in the lander's log, and the train goes on.

Red, in any leg: a train of one change parks it, `stopped (anyone): train
CI red in <repo> (…)`; of several, parks them all, `stopped (owner):
train CI red in <repos> (…) with …`, also when only a leg without MRs is
red, in one notification (`swl land: train 3: … stopped (owner)`): the
owner queues them again for another train, or each alone.

Green in every leg (the combined status of each head): every master is
fetched again, and one that moved pushes nothing: the train is built
again, as when a levelled experiment's branch moved. Then zwanenzang's
master is pushed to its leg's head, fast-forward, before anything of
common, so that a train that stops part-way never leaves common locking a
rev that only `swl-train/zwanenzang` has (a refused push parks the train's
changes for the owner, a master that moved builds the train again). A
train that stops after that push leaves zwanenzang's MRs open, their heads
in its master: queued again, they board with nothing to test and are
marked merged as the next train lands. Then common's master
and `swan-lake-current` are pushed to common's head, and each levelled
experiment's branch to its leg's head, in one `git push --atomic`, each a
fast-forward (so common never lands unpromoted, and a consumer never
locks an experiment rev its branch lacks; a refusal parks the train's
changes for the owner), then each
other leg's master, fast-forward, never forced: the owner's pushes, as
`--direct` pushes. A leg whose push meets a master that moved since rolls
forward: the legs pushed stay landed, that leg is rebuilt on its new
master (its relock already at the promoted common) and pushed once its CI
is green again, with no notification unless that fails (a conflict or red
CI parks its changes for the owner; their MRs in legs that landed
already, common's among them, are still marked merged). Each MR of a landed leg is marked
merged at its head (Forgejo's "manually merged", as `--direct` marks it),
its unfinished CI runs cancelled (`cancel_after_merge`), its branch
deleted; an entry whose MRs all are leaves the queue and its workspace is
removed when clean, unless `--keep`. The landed leg's train MR is marked
merged at the leg's head too, its branch `swl-train/<repo>` kept (the
next train force-pushes it); one the forge marked merged already is
left so; when the forge refuses (manual merges off), it is closed with a
comment that says why, since the leg landed either way; while the forge
does not find the head in master yet (HTTP 409), or says it is merged
already while it reads back open, it is marked at the next look. One
whose head the landed leg does not have (rolled forward to nothing to
test, so nothing was pushed to its branch) is closed with a
comment that says its head did not land, never marked merged. The next
train opens a new train MR. An MR whose head moved after the push is
queued again: its new commits ride the next train. Each master's
`--first-parent` log is then the log of the trains' merges and closing
commits, and no consumer is behind `swan-lake-current`. A look that fails
(a fetch, the forge, nix) is tried again at the next; after 3 in a row the
train's entries fail, but once common has landed the landing goes on,
however many looks fail.

The train is kept in the queue (`train`), so that a lander that restarts
goes on with it. It holds every repo's run lock.

Forge setup, once per repo, swan-lake-common and zwanenzang included
(their GitHub mirrors get every branch, the `swl-train/…` legs among
them): the owner may
push master (as for `--direct`), and in swan-lake-common
`swan-lake-current` too; "manually merged" is an allowed merge style; no
branch protection rule may match `swl-train/*`, since swl force-pushes it
and Forgejo refuses a force-push to a protected branch for everyone,
admins included, with no allowlist; the `pull_request` workflows run for
draft MRs. With "autodetect manual merge" on, Forgejo may mark a train
MR merged on its own once master reaches its head; swl marks it all the
same, and takes one merged already as done.

#### Following in-process: `--foreground --follow`

`swl land --foreground --follow` lands as `land` does, but instead of stopping where the
next step waits for nobody (CI, the mirror, the forge; exit 5) it keeps
going in the same process until the change has landed, a step waits for
the owner or for anyone, or the deadline comes: `--timeout` is the whole
run's then, 3600 s by default. Land being stateless, following is running
it again: one run per look, each with its own waits for the mirror and the
forge cut to a single look, so that the waiting is the follow run's. While
it waits, every `--interval` (10 s) it reads the change as `swl status`
does (the forge's MR states and CI, the promotion and the mirror, the
checkouts), and runs `land` again when that changed, and at least every
minute also when it did not; a write repeated across runs (a merge already
scheduled) is answered as when rerun by hand. A stop that waits for the
owner (approval, a refused merge) or for anyone (a rebase that conflicts,
failing CI) ends it: reported, never prompted. A run that fails (a fetch,
`ls-remote`, the forge: a network blip) waits for nobody too, its row
`waits: nobody` with `error: …`, the line `<change>: error: … (1 of 3 in a
row; tries again in 10s)`, and runs again at the next `--interval`: the
change fails (`error`, exit 2) after 3 failed runs in a row, or when the
deadline comes while its last run failed; a run that does not fail starts
the count over. A refusal that running again would meet as it is (a
workspace layout that `swl start` refuses, as a misnamed checkout; common's
MR alone where it lands with a consumer's change, above) fails the change
at once, `<change>: error: … (running it again would not clear it: it
fails)`, the fix in its message. `--interval` is at least 1 s when following (0 is taken as
1). Before each look the current directory is read: when it is gone
(removed by another run), every change not done fails with the same
error as at the start (`error: the current directory is gone …`, exit 2).

On a terminal it switches to the terminal's alternate screen, so that
what the terminal showed before is still there after it, and shows a
table at its top, redrawn
there each time (so that it stays put, with the runs' lines scrolling
under it), a row per change: its
stage (`queued`, `running`, `waits: nobody`, `waits: owner`, `waits:
anyone`, `landed`, `nothing to land`, `error`, `timed out`, `skipped`,
`lands with`), how
long it has taken, and what it waits on, with the last lines of the runs
under it. Under the header, a spinner turns (every 125 ms) beside what the
run does now: `landing <change>` or `bumping`, with the command running
for it when there is one (`landing swan-lake#12: fetching swan-lake`,
`asking forgejo.lynx-lizard.ts.net`, `git rebase in swan-lake`),
`reading the status of <change>`, or between looks `next look in 7s`;
the frame is redrawn from another thread while a run is busy, so that a
long step shows it is not stuck. What a run's threads warn about at once
(the forge or GitHub rejecting the login) is kept with the run's lines,
not written over by the frame, and so reaches the final log too. The cursor moves are plain ANSI, the
size is `stty size`'s. The
frame stays a line shorter than the terminal: a table taller than that
shows its first rows and `… N more`, and lines are cut to the width
(drawn with the terminal's line wrap off). The frame drops the runs' colours
but keeps their MR links, and an MR change's name in the table is a link
too (with colour, see [Commands](#commands)); a line is never cut inside
an escape sequence, and a link it cuts is closed. Elsewhere (a pipe, `TERM=dumb`)
it prints `following <change> for up to <timeout>, looking every
<interval>`, then the runs' lines as they come, each run's only when they
differ from the run before (a wait is said once, not at each look), and a
line for each change that fails a run, is skipped or times out
(`<change>: skipped: …`, `<change>: timed out: …`). At the end both print
every line (on a terminal, back on the normal screen), then `after <time>:`
and the final table, which stays as the summary. Ctrl-C or SIGTERM leaves
the alternate screen too, without the summary. A change whose run finds nothing to land (no consumer has a
merged MR) is `nothing to land`, not counted as landed.

Several arguments, `swl land --foreground A B C`, each anything `land` takes (a
workspace's name, ticket or path, a consumer MR `swan-lake#12`, or common's
MR alone, `swan-lake-common#5`), land them all, following as above (no
`--follow` needed; `--workspace` and `--from` are refused, give each as an
argument). What each lands is read first: a workspace's consumer checkouts
and their `swl.toml` entries, an MR's repo and the entries of its head's
`swl.toml` (none when that cannot be read: a merged MR whose branch is
gone). They land in swl's order, not the given one: common's own changes
first, then the changes that land an MR of common, then the rest; a change
after one whose MR its `swl.toml` names; the given order breaks ties.
Common's MR given alone, when another change's `swl.toml` names it, lands
with the first such change, as its entry, and nothing runs for it on its
own (which would join that change's workspace, see above): it says
`<MR>: lands with <change>, whose swl.toml names it`, and its row is
`lands with <change>`, then `landed with <change>` once that change has
landed, counted as that one is. A dry run says the same line for it.

They land in lanes, one per consumer repo (common is one for its own
changes): in a lane one change after another, the lanes side by side,
waiting for CI at the same time. Each look runs, in their order, every
change that is the first of each of its lanes not done yet; so a change
of two consumers waits in both lanes. A landing of common is a barrier: a
change that lands an MR of common (its own, or a `swl.toml` entry's)
holds every later lane until that MR is merged and promoted (on the
forge's `swan-lake-current`, read from common's source), then the lanes
go on beside it; the next landing of common waits for it the same way.
The lanes share one process: a long step of one (a fetch, a relock) delays
the next look at the others. A change that stops (for the owner, for
anyone, an error) does not stop the others: they go on, but a change whose
`swl.toml` names its MR is skipped (`skipped: it needs
swan-lake-common#5, which did not land`). `--direct`, `--force` and
`--keep` apply to every change; each workspace is removed as its change
lands, unless `--keep`. A workspace argument (a name, ticket or path)
that names no workspace any more counts as landed, since landing removes
the workspace, when its branch (the workspace's name, lower-cased, as
`swl start` names it) has a merged MR in a configured repo, also once the
branch is deleted: its row is `landed` with `no workspace <arg>: the MR of
its branch, <repo>#<N>, is merged`, so that rerunning the same command
line resumes (an MR argument is read from the forge instead). An argument
that names nothing (no workspace, and no merged MR of such a branch; or
one with a `#` that is not `<repo>#<N>`, as two MRs without the space
between them) fails the run before it lands anything, exit 2, naming it.
A ticket alone names no branch: to resume, give the workspace's name or
its MR. The table has a
row per change, in their order, with its lanes (`queued` with what it waits for: `after <change>`, `after
the promotion of common by <change>`), and the summary says how many
landed. With `--dry-run`, a dry run of each in
their order (`dry run of <change>`), exit 0 (2 when one fails); a workspace
argument that is gone is said so.

At the end of a followed run (`--follow`, or several changes), when every
change has landed, the consumers' bases are read against common's
promotion branch (as `swl ls` reads them, see [Ls](#ls)): when one locks
common behind it (a consumer that no change landed common through), a full
`swl bump` runs in the same process (see [Bump](#bump): common's own
inputs relocked too, promoted, a bump MR per consumer), followed as the
changes were, as the last row of the table (`bump`, `done` when finished);
so does it when common's master is ahead of that branch (a bump relocked
on master but stopped before its promotion: `<branch> at <rev> is behind
common's master at <rev> by N (swl bump promotes them)`, which the bump
then promotes), but only when each commit that master has more is `swl
bump`'s own: another (`…, not promoted (swl promote <rev>)`, said too)
is left to `swl promote` and runs no bump; otherwise it says `no consumer
is behind <branch> at <rev>: nothing to bump`. `--bump` runs it also when no consumer is behind (refused with
`--dry-run`, which stops before the bump: `swl bump --dry-run` shows it).
When a change did not land, the bump is skipped (`not every change landed; swl bump moves
the consumers once they have`). `--direct` applies to the bump's MRs too.
The bump takes the lock of every repo (below) when it begins; one that
another run holds makes it wait for nobody, until the deadline.

A run of `land` (but a dry run), with one change or several, and of `swl
bump` locks the repos it writes to for its whole run: the consumers it
merges in and the repos of their entries, common when it lands an MR of
common; every repo of the config for `bump`. The lock is a file
`swl-land.lock` in the git directory of each repo's configured source,
locked with `flock` and naming the run (`pid <pid> (<command line>)`); it
goes with the process, also when killed. A second `land` or `bump` that
needs one of those repos stops before it writes anything, exit 2: `<repo>
is being landed or bumped by pid 4242 (swl land …): swl land and swl bump
take a repo one run at a time; wait for it to end, or stop it, then rerun`.

Exit status: 0 when everything has landed; else the most actionable stop:
3 (the owner), 4 (anyone), 5 (the deadline came while it waited for
nobody); 2 on errors, also one change's (after 3 failed runs in a row, one
at the deadline, or a refusal that running again would not clear). A
skipped change counts through
the one it needs. With `--dry-run`, `--follow` does nothing more: one
pass, as without. Ctrl-C just stops: rerunning the same command line goes
on from where the changes stand; nothing is kept between runs.

Writes are only those: the title and merge requests through fj's login (see
[Forge access](#forge-access)), with `--direct` the cancels and markings
instead of merge requests, the cancels of landed MRs' CI runs, the git
pushes of the promotion, of the landing commit and of rebased MR branches,
with `--direct` of the MR heads to their bases and the deletions of their
branches (with a lease, the checkouts moved to them, and `swl env` rerun
when a lock moved), the finalize commit, the workspace removal, and the
views' fast-forwards; besides, the scratch worktrees of rebases, and
fetches of the base branches and the MRs' branches into the sources. A write that one run did already and that the
forge does not show yet is not repeated: the run stops, rerun it.

### Refresh

`swl refresh [WORKSPACE] [--dry-run] [--workspace NAME|TICKET|PATH] [--timeout S] [--interval S]`
rebases the change's open MR branches onto their bases' current tips and
pushes them, bottom-up: the shared MRs that the consumers' `swl.toml`
entries name (nested input paths first), then the consumers' own MRs. It
reads the state as `swl status` does; an MR that is not open is not a part
of it. Without an open MR it says `nothing to refresh in <workspace>`, then
a line per checkout or entry: its MR and why nothing is done
(`<repo>#<n>: merged as <commit>: nothing to rebase`, `closed without
merging`), or why it has none (`<checkout>: no MR (<stage>; next:
<step>)`, as `swl status` has them). A consumer whose pushed branch is in
its base already (pushed there by a merge train or `land --direct`), whose
MR `status` does not look up, has the MR of its branch looked up (an open
one first, then one in any state): `<repo>#<n>: open; <branch> is in
<base> already: nothing to rebase`. Common's MR of a running experiment (see [Landing](#landing)) is
not rebased: the consumers' locks pin its revs. `refresh` stops at it, for
the owner (exit 3), before anything is written: `<repo>#<n> is the running
experiment <input> of <consumer>: swl refresh does not rebase it, the
consumers' locks pin its revs; swl experiment promote lands it`. Per MR:

1. The base branch is fetched into the repo's source
   (`+refs/heads/<b>:refs/remotes/<remote>/<b>`), and the MR's head (its
   pull ref, when the source lacks it). A head that contains the base's tip
   is up to date: nothing to do, whatever its branch or repo (`<branch>
   contains <base> already: nothing to rebase`, or `is in <base> already`
   when the base has the head too).
2. Else the MR must be the change's own: into the repo's base branch (the
   forge's `base.ref`), from the repo itself (`head.repo`, not a fork), on
   a branch swl may rewrite (below); and its branch, fetched likewise, must
   be at the forge's head (else it waits for nobody: rerun). It must have
   no merge commits since the base: a rebase would drop them, and what they
   resolve, so it waits for anyone, naming them; rebase it by hand.
3. Its workspace checkout must be clean (`git status --porcelain`: no
   changes and no untracked files but swl's generated `.envrc.local`, as
   for removing a landed checkout), on the MR's branch, and at the remote
   branch head (nothing unpushed, nothing new on the remote). Otherwise it
   waits for anyone, with the reason; nothing is written. A shared MR
   without a checkout in the workspace needs none.
4. It says why the push reruns CI: `<base> moved flake.lock since the merge
   base (a bump or a landing): rebasing it (CI reruns once pushed)` when the
   base's `flake.lock` differs from that of its merge base with the head,
   else `<branch> is behind <base> by N: rebasing it (CI reruns once
   pushed)` (with `--dry-run`, `it would be rebased (CI reruns once
   pushed)`). In a scratch worktree of the source, detached
   at the head, `git rebase <base tip>` (`--no-autosquash`,
   `--no-update-refs`, `-c rerere.autoUpdate=true`, `tools/swl/version.nix`
   with swl's merge driver: see [Version](#version)). A commit whose
   conflicts git's rerere (when the repo enables it) resolved, every one
   from a recorded resolution, is committed so (`git rebase --continue`,
   with `GIT_EDITOR=true`), and the rebase goes on; once pushed, a warning
   per such commit names it and the files rerere resolved, to review. Any
   other conflict is aborted (`git rebase --abort`) and waits for anyone,
   naming the repo, the commit and the conflicting files that rerere left;
   the checkout and the remote branch are left as they were. A branch with
   nothing left after the rebase (all of it in the base) waits for anyone:
   close the MR.
5. `git push --force-with-lease=refs/heads/<branch>:<head read> <remote>
   <new head>:refs/heads/<branch>`; for an AGit MR, whose topic stands for
   the branch and whose head is read from its pull ref, the same to
   `refs/pull/N/head`. A lease that no longer holds (someone
   pushed meanwhile) waits for nobody: nothing was changed, rerun (which
   then stops for the checkout that lacks the new commits). A push that the
   forge refuses (a protected branch) waits for the owner. The scratch
   worktree, the rebase, a finalize commit and the push run without the
   source's hooks.
6. The checkout is checked again and moved to the pushed head: its branch
   by compare-and-swap from the head read (`git update-ref`), then, when it
   is checked out there, its index and working tree (`git read-tree -m -u`,
   which overwrites no change). When the checkout changed during the run
   (new commits, changes, another branch), it is not moved and it waits for
   anyone, with the commands to do it by hand; the push stays. Without a
   checkout, the source's own local branch follows likewise when it was at
   the head read and no worktree has it; else it is left, with a warning
   (a later push of it would not be a fast-forward). `swl env` runs again
   when `flake.lock` moved, so that the overrides and the dev shell follow
   (a failure is a warning); then it waits up to `--timeout` (default
   300 s) for the forge's pull ref to show the new head. The push reruns
   the MR's CI: `swl status` shows it as `CI pending`, and `swl land`
   schedules its merge.

A consumer branch whose tip is swl's own landing commit, behind a base
whose `flake.lock` moved since the merge base (a `swl bump`), is rebased
without it, and in the same scratch worktree finalized anew (as `swl
finalize` does, on a temporary branch deleted afterwards) before the one
push. So no pushed consumer head lacks a landing: the consumer MR's merge,
scheduled by an earlier `swl land`, could otherwise merge a head that still
has `swl.toml` and the old lock. A commit is swl's landing when it has one
parent, a subject `swl: land `, a change to `swl.toml` and `flake.lock`
only, removes entries from its parent's `swl.toml` and changes none of the
others, and its lock moves nothing but those entries' root inputs (checked
as `finalize` checks its relock). Made anew, it must land exactly the
entries it landed (a partial landing stays partial) and leave the same
`swl.toml`; when it cannot (an entry no longer satisfied, more of them
satisfied now, nix fails), it waits for anyone and nothing is pushed. A
base whose lock did not move keeps the landing as it is. Any other commit,
one that only looks like a landing included, is rebased as it is; a
`flake.lock` conflict there is a conflict as above.

swl never rewrites a base branch (the repo's, `master`, `main`), a
promotion branch (`swan-lake-current`, `swan-lake-current/…`) or
`swl-bump-common`: those are never force-pushed. The change's own MR
branches are force-pushed only so, with a lease on the head read, by
`swl refresh` and `swl land`; `swl bump` rebuilds its own branch likewise.
Pushing an MR branch waits for nobody's permission: anyone (an agent too)
may run `refresh`. It reads the forge as `status` does and writes nothing
to it.

It stops at the first MR it cannot refresh. `--dry-run` reads and fetches
as a run does and prints what it would rebase and push, writing nothing
(no worktree, commit or push). Exit status as for `land`: 0 when every MR
branch contains its base or was pushed (and for a dry run), 3 when it waits
for the owner, 4 for anyone, 5 for nobody, 2 on errors.

### Forge access

swl never runs `fj`: it talks to the forge through its REST API, with curl,
and needs fj only for its login (`fj auth login`).

`status`, `ls` and `start --from` read MR state and commit status (and
`ls` the list of open MRs) with the login of `fj` when there is one: the
token for `forgejo.lynx-lizard.ts.net` in fj's `keys.json`
(`$XDG_DATA_HOME/forgejo-cli/keys.json`, default
`~/.local/share/forgejo-cli/keys.json`; `SWL_FJ_KEYS` overrides the path).
It reads public repos and the private consumer repos alike, one request
each. Without a login they read anonymously. They only read: the token goes
to curl on stdin, never on a command line or into the output, follows no
redirect, and goes only to `https://` on the forge host (or a loopback test
server; an address with user info is refused). An OAuth login whose
`expires_at` has passed is no login, with a warning. When the forge rejects
the token (401 or 403), a warning (`fj login rejected: run fj auth login
(HTTP 401); reading the forge anonymously`), once, and the rest of the run
reads anonymously: public repos as before, and what the anonymous API
cannot see is `unknown (fj login rejected: run fj auth login)`. Without a
login what the anonymous API cannot see is `unknown`.
swl has no token configuration of its own. A list of open MRs skips an MR
that swl cannot read (a field missing or of the wrong type), with a
warning naming it (`<repo>#<n>`); a read of one MR fails instead.

`ci log` reads the same way: an MR, the runs at a commit or one run (`GET
/repos/{owner}/{repo}/actions/runs`), their jobs and the jobs' logs.

`status`, `ls` and `ws prune` ask each URL once per run, sharing the
answers between `status`'s rows and the `removable` judgement, and ask no
more of a forge that could not be reached (see [Status](#status)). curl
gives up connecting after 5 s in every command.

`land` reads the same way, and writes with fj's login, which it needs: the
title of a draft (`PATCH /repos/{owner}/{repo}/pulls/{n}`) and merge
requests (`POST /repos/{owner}/{repo}/pulls/{n}/merge`; with `--direct`,
`DELETE` there to cancel a scheduled merge, and the `manually-merged`
marking), and the cancels of a landed MR's CI runs (`POST
/repos/{owner}/{repo}/actions/runs/{id}/cancel`), under the same token
rules (stdin, no redirect, only the forge). It lists those runs (`GET
/repos/{owner}/{repo}/actions/runs`) with fj's login too, anonymously only
without one (a dry run needs none). A 403 or 405 to a merge request is a
refusal (see [Landing](#landing)), not a rejected login; a 401 is. `bump` reads and writes as `land` does, and
opens its MRs too (`POST /repos/{owner}/{repo}/pulls`, see [Bump](#bump)).

`check`, `ci env` and `finalize` read MR state anonymously only, also with
an fj login (`GET /api/v1/repos/binarin/<repo>/pulls/<n>`, through curl),
and CI fetches
`refs/pull/<n>/head` anonymously. So every repo named in a manifest must be
public. Should one become private, give CI a dedicated read-only token as a
secret, through nix `access-tokens` or a netrc for the fetch, and the same for
the API; Forgejo's automatic Actions token is scoped to the job's own repo
and is not enough. `publish` reads as `status` does (the list of open MRs,
and the MR of a branch that is not on `origin`), and needs fj's login: it
opens MRs (`POST /repos/{owner}/{repo}/pulls`) under the same token rules
as `land`.

`SWL_FORGE_API` (default `https://forgejo.lynx-lizard.ts.net/api/v1`) and
`SWL_FORGE_GIT` (default `https://forgejo.lynx-lizard.ts.net`, the base of
the override URLs) redirect them, for tests.

## Bump

`swl bump [--dry-run] [--check] [--follow] [--timeout S] [--interval S]` moves
common's inputs forward to their declared branches, keeps each running
experiment level with that, and then moves each consumer's `common` (and
its experiment inputs) after them. It replaced `scripts/relock-chain.py`. Like
`land --from` it needs no workspace: it works in scratch worktrees of the
repos' configured sources (see [Config](#config)), detached at the heads it
fetched, and removes them. The consumers are the config's repos whose base
branch locks common: a root input of `swan-lake-common` by both its
sources, other than the experiment inputs `common-next…`. The branch they
declare for it (`swan-lake-current`) is the one promoted, and their declared
source (the GitHub mirror) the one waited for; they must all declare the
same branch. A run (but a dry run) locks every repo of the config, as
`land` locks its repos (see [Landing](#landing)): a second `bump`, or a
`land` of any of them, stops before it writes anything. `--follow` (`-f`)
keeps going where a step waits for nobody (CI of the bump MRs, the mirror,
the forge), as `land --foreground --follow` does (see
[Following in-process](#following-in-process---foreground---follow)):
`--timeout` the whole run's, 3600 s by default; while it waits, every `--interval` it reads
common's master and promotion branch on the forge and each consumer's bump
MR, its head and CI, and runs `bump` again when they changed (and at least
every minute); a table with the row `bump` on a terminal. A run that fails
(one of its consumers, a fetch) is tried again at the next `--interval`,
as `land --foreground --follow` tries one again: the bump fails after 3 in
a row, or at the deadline.

In the table, here and where `land` runs a bump, the row `bump` (`every
repo`) says how far it is, `N/M consumers merged`, and the first clause of
its most urgent stop (`1/3 consumers merged; beaking-cove#24 waits for
CI`); under it, indented, a sub-row per part of the bump as its last run
left it, from the bump's start, in this order: `common relock` (`queued`,
`running`, `done`, `failed`), `common promotion` (`queued`, `opened`, `CI
pending`, `merged`, `failed`), each running experiment by its branch
(`queued`, `running`, `done`, `failed`), and each consumer in the config's
order, named by its bump MR (a link) once the run has seen it, by its repo
while queued or when it needed none (`queued`, `running` before its MR,
`opened`, `CI pending`, `merge scheduled`, `merged`, `done` when it needed
no bump, `failed`); each with its message and the time since its own work
began. The stage of a consumer comes from where `land`'s merge of its MR
stopped (CI pending, merge scheduled, CI failing), not from the message. A
part `failed` on an error (or its MR's failing CI) only: one that waits for
the owner or anyone stays at its stage, in the colour of the rows that
wait for them. They count in no `N of M landed`. A followed run's messages (the bump's and
the changes' alike) say nothing to rerun, as its loop reruns it; the
spinner's `next look in Ns` says when. `swl land` and `swl bump` without
`--follow` keep their `rerun …` hints.

1. Common, at its base (`origin/master`): for each root input, the head of
   the ref its lock node's `original` names (the forks' `swan-lake-current`,
   `swan-lake-current/nixos-26.05`, …; the default branch without a ref, as
   for zwanenzang and emacs-niri-awareness), by `git ls-remote`. An input
   whose head descends from the locked rev moves there. Ancestry is asked
   as `swl check` asks it: a commit-only fetch for git sources, GitHub's
   compare API for GitHub ones (`SWL_GITHUB_TOKEN` as there). An input whose
   head does not descend from the locked rev (a rebased fork), or that
   cannot be judged (a rev in `flake.nix`, a source that is neither git nor
   GitHub, offline, rate limited), is not bumped: it is reported with its
   old and new revs, left at its rev, and the others still move. The moves
   are locked as `swl check` relocks (`nix flake lock` from the old lock
   without them, each overridden to its new rev), must change nothing else
   in the lock, are checked with `nix flake check --no-build` with
   `--check`, and committed: `swl: bump nixpkgs, zwanenzang`, with the revs
   in the body (and the inputs left). The commit is pushed to master
   directly, fast-forward only.
2. Promotion, as in `land`: `git push origin <rev>:refs/heads/swan-lake-current`
   from common's source when the branch is an ancestor of master, never
   forced; then the declared source must have it, polled every
   `--interval` (default 10 s) for up to `--timeout` (default 300 s).
3. Each running experiment (a branch of common that a consumer's base
   locks as `common-next…`, other than the promotion branch and master;
   see [Landing](#landing)) is kept level with the promoted rev, in a
   scratch worktree of common's source at the branch's head (a checkout is
   never touched):
   - The branch must still contain every rev the consumers lock it at;
     one that does not (it was rewritten), or that is gone, waits for
     anyone.
   - When master has the branch (it has no commits of its own, or they
     landed), the branch is fast-forwarded to the promoted rev, no merge
     commit.
   - Else, when the branch lacks the promoted rev, master is merged into
     it: a merge commit `Merge master (<rev>) into <branch>`, never a
     rebase (the consumers' locks pin the branch's revs). Its `flake.lock`
     is not git's merge of it but a relock of the branch's lock, as step 1
     relocks, deciding each root input three ways, by its declaration (its
     lock node's `original`) and locked rev at the merge base, on master
     and on the branch:
     - declared alike on both sides: master's rev when the branch left the
       input since the merge base; the branch's when master left it; when
       both moved it, master's only if it descends from the branch's
       (asked as in step 1), else the experiment stops;
     - declared otherwise by one side alone: that side's (the branch's own,
       such as a `swan-lake-next/<X>` fork branch, stays at the branch's
       rev); declared otherwise by both, the experiment stops;
     - added by master: master's; removed by master and left by the
       branch: gone; removed by master and changed by the branch, the
       experiment stops.
     The relock must change nothing else. So a conflict in `flake.lock`
     alone (both sides moved inputs) is resolved. A conflict in any other
     file (as `git merge-tree` tells it, before anything is written), an
     input that stops as above, or a merged lock that does not relock so,
     stops that experiment for anyone, with the revs: merge it by hand,
     push it, then rerun.
   - Then each root input of the branch declared at a fork's
     `swan-lake-next` or `swan-lake-next/<X>` moves forward to that
     branch's head, judged and relocked as in step 1, committed on the
     branch as `swl: bump <inputs>`. Only those: the inputs the branch
     declares as master does come with the merge. One
     that cannot move forward (its fork branch rebased, or not judged)
     stops that experiment for anyone, before anything is written (`swl
     fork set` fixes the fork branch).
   - The branch is pushed to common's remote fast-forward only, `git push
     origin HEAD:refs/heads/<branch>`; a refused push waits for the owner,
     with the command, a branch that moved since the fetch for nobody. Then
     the consumers' declared sources of the experiment input (the GitHub
     mirror) must have the head, as in step 2.
   An experiment that stops, or fails, does not stop the other experiments
   or the consumers: its inputs stay where the consumers lock them.
4. Each consumer whose common is behind the promoted rev, or whose
   experiment inputs are behind their targets: a bump MR that moves its
   common inputs to the promoted rev, each `common-next…` input of a
   running experiment to the head of its levelled branch, and an idle
   `common-next…` (declared at the promotion branch, `swan-lake-current`)
   to the promoted rev, all forward moves (rule (ii)) that its `swl check`
   accepts, in one commit. A consumer whose only change is an experiment
   input gets one too; an input of an experiment that stopped stays (`…
   common-next stays at <rev>: <branch> is not level`). On the consumer's
   base, the moved inputs are relocked as above, checked as `finalize`
   checks a landing (nothing else changes, the pin policy) and with
   `--check`, committed as `swl: bump common to <rev>` (with `, <input>
   to <rev>` for each experiment input it moves; the title always starts
   so, which is how bump knows its own commit, also when only an
   experiment input moves), and pushed to the branch `swl-bump-common`.
   The MR's description names only the inputs that move. The MR is
   opened with Forgejo's API (`POST /repos/{owner}/{repo}/pulls`, fj's
   login), titled like the commit, and merged as `land` merges: directly
   when its checks are green, scheduled when they are pending, a refusal
   told by its reason. A bump MR that has landed, merged by this run or on
   its schedule since an earlier one (a rerun finds the consumer's base at
   bump's own commit, and the bump MR there merged, also when common has
   moved on since), has its leftover CI runs cancelled as `land` cancels
   them (see [Landing](#landing)); a failure is a warning. The consumer's other inputs are not touched. A
   consumer that stops, or fails (a relock, the pin policy, the forge),
   does not stop the others; a failure is reported at the end. A consumer whose common is
   not behind the promoted rev, but ahead or diverged, is reported and
   left.

Anyone may run `bump`; it does every step it can and stops at the first
one the forge refuses. The owner's steps are the push to common's master,
the promotion and the consumers' merges (and closing a bump MR that an
agent may not close): like `land`, `bump` tries them,
and a push that branch protection refuses, or a merge refused as `land`
tells (`User not allowed to merge PR`, approvals), waits for the owner,
with the command. For a refused push to master that is `git -C <source>
push origin <rev>:refs/heads/master`, the commit kept unreferenced in the
source's objects, or rerun `swl bump` as the owner (which makes it anew).
So common's master and `swan-lake-current` must be protected against the
agents' pushes for that boundary to hold. The exit status is `land`'s: 0
when everything is bumped or there is nothing to bump (and for a dry run),
3 when a step waits for the owner, 4 for anyone, 5 for nobody, 2 on errors
(also when one consumer or experiment failed and the others went on); with
several consumers or experiments stopping, the most urgent of those, in
that order.

It is stateless and rerunnable: each run reads common's master and
promotion branch, the locks, the bump branches, the forge's MRs and the
mirror, and goes on from there.
- The promotion branch behind master by bump's own commits only: no new
  bump, those are promoted. A commit counts as bump's by its form alone:
  one parent, a change to `flake.lock` only, and a subject starting `swl:
  bump `. So a landed MR whose single commit has that form counts too
  (it is on master, so the owner pushed or merged it).
- Behind master by any other commit (an unpromoted landing): it stops for
  the owner and writes nothing, listing those commits; it does not promote
  that landing as a side effect. Promote it with `swl promote <master rev>`
  (as the message says; see [Promote](#promote)), or wait for its `swl
  land`, then rerun.
  The promotion branch with commits that master lacks stops for the owner
  too.
- Common bumped and promoted, or nothing to bump: on to the experiments,
  then the consumers. An experiment that has the promoted rev and whose
  `swan-lake-next…` inputs are at their branches' heads is level (`has
  master (<rev>) at <head>`), and nothing is pushed. A consumer at the
  promoted rev, with its experiment inputs at their targets, is done; one
  with an open bump MR at the right head goes to its merge.
- A consumer with nothing to bump whose `swl-bump-common` is still there
  (its change landed by another MR, as nixos-config#377 duplicated #376, or
  it is in the base): when the branch is swl's own (the rules below, as for
  rebuilding it) and moves common no further than the base locks it (each
  common input at the base's rev or one of its ancestors), its open bump
  MR is closed (`PATCH /repos/{owner}/{repo}/pulls/{n}` with `{"state":
  "closed"}`, fj's login), then the branch is deleted, `git push
  --force-with-lease=refs/heads/swl-bump-common:<head read> <remote>
  --delete refs/heads/swl-bump-common` from the consumer's source; without
  an open MR it is only deleted. Only the consumer's own bump MR is
  closed: an open MR at the branch's head into another branch, or from
  another repo, waits for anyone, and nothing is closed or deleted. A
  branch with anything else on it is left
  and reported (`… is not needed any more, but it has commits other than
  swl bump's own; left as it is`). One that moves common past this run's
  rev may be another run's newer bump, pushed meanwhile: it is left too,
  and waits for nobody (`… moves lib to <rev>, past <target>, which this
  run bumps to: another run's newer bump, maybe; left as it is; rerun swl
  bump`). When reruns do not clear it (the promotion branch will never
  reach that rev), delete `swl-bump-common` on the forge. A close that the forge refuses (403:
  the agent may not edit the MR) waits for the owner, to close it on the
  forge (its URL is given), then rerun, which deletes the branch; a refused
  deletion (a protected branch) waits for the owner with `git -C <source>
  push --delete <remote> swl-bump-common`; a branch that moved since it
  was read waits for nobody: rerun. When common moved first, the branch is
  needed again: it is rebuilt and its open MR reused, retitled, as below.
- The consumer's base is read again with `git ls-remote` just before the
  bump branch is pushed (after the relock, which takes a while) and just
  before its MR is opened. When it moved since it was read (another bump of
  the same change landed meanwhile, as nixos-config#376 did while a second
  run built #377), nothing is pushed or opened on the old base: the base
  branch is fetched and that consumer's step starts over on it (done when
  the new base has the change, rebuilt on it otherwise), up to three times
  in one run; then it waits for nobody: rerun. The base can still move
  between that read and the push, or after the MR is opened: then the MR is
  rebuilt (or found obsolete and closed) by the next run.
- Nothing new anywhere: `nothing to bump`, and nothing is written but the
  cancels of a landed bump MR's leftover CI runs. An experiment behind
  master or behind its `swan-lake-next…` heads is something to bump.
- Last, after the consumers (or after common, when the run stops there),
  also in a dry run: the open change MRs whose base `flake.lock` moved since
  their merge base, under `open MRs whose base flake.lock moved since their
  merge base (refresh them)`, one line each, `<repo>#<n> (<branch>):
  <command>`. Their green CI tested the old lock (see [Status](#status)).
  They are the open MRs of common and of the consumers, from the forge's
  list of open MRs that `swl ls` reads, into their base branch, other than
  `swl-bump-common` and common's MR of a running experiment (see
  [Landing](#landing)), which is not rebased: the consumers' locks pin its
  revs; each base branch is fetched afresh, and an MR head the
  source lacks by its pull ref. The test is stateless: it lists a lock moved
  by this run, by an earlier one (a bump MR whose scheduled merge happened
  since), or by anything else, such as another change's landing. The
  command is `swl refresh --workspace <name>` when a local workspace holds
  the MR (as `swl ls` tells it: a checkout on its branch, or a `swl.toml`
  entry naming it), else `swl start --from <consumer>#<MR>, then swl
  refresh`, with the consumer MR of the same change (as `swl ls` groups
  them; common's own MR for a change of common alone). A train MR (as
  `swl ls` labels it) has no command: `a train MR: no step, the lander
  builds it again on its base`. A repo whose MRs
  cannot be listed or whose base cannot be fetched (once per repo), or an
  MR that cannot be checked (its head cannot be fetched), is a warning line
  there; none changes the exit status. Nothing is listed when no MR is
  stale.
- At the end of a run that exits 0, but for a dry run, `swl views` runs
  quietly, as at the end of `land` (see [Landing](#landing)).

`--dry-run` reads as a run does, prints the plan and the first write it
would do, and writes nothing on the forge or GitHub: no worktree, commit,
push or forge write, and no fj login is needed but for the private
consumers' reads. It does fetch into the configured sources, as a run and
`land --dry-run` do (their remote-tracking refs, and the bump branch's
objects), and asks `ls-remote`, the compare API and the forge. When it
stops at common's bump, it says which experiments are levelled after it;
when common has nothing to bump, each experiment's merge is tried with `git
merge-tree` (which writes the merged objects into common's source, no ref),
its plan printed, and each consumer's MR planned with the experiment inputs
moving to `the levelled head of <branch>`.

The branch `swl-bump-common` is swl's own. A run updates it only while it
has nothing but swl's bump commit: one commit (one parent, only
`flake.lock`, a subject `swl: bump common to `) on a commit of the
consumer's base branch whose lock change is below the common inputs only
(nothing else in the lock moves, as `finalize` checks a landing), or
nothing that branch lacks. When its base or its
rev is stale, it is rebuilt on the current base and pushed with
`--force-with-lease` to the head it read (as `refresh` pushes the change's
MR branches; nothing else is force-pushed), and
its open MR follows, retitled and its description updated (`PATCH
/repos/{owner}/{repo}/pulls/{n}`). Anything else on it stops that consumer for
anyone: delete the branch on the forge, then rerun (an unneeded one is
only reported, above). When the newest bump MR
at the branch's (current) head was closed without merging, no other is
opened for that head: it waits for the owner, to reopen it or delete the
branch.

Limits:
- Every root input of common is judged against its declared ref; there is
  no list of inputs to bump or skip. A fork moves only to what its
  `swan-lake-current…` has: promote the fork first. An experiment's branch
  moves only its `swan-lake-next…` inputs: one declared at another branch
  that master does not declare is left.
- The lock merge of an experiment compares each root input's declaration
  and locked rev only. A change on master that is below an input (a
  `follows` added to it, say) is not taken over: the relock then changes
  that input's graph, which the check refuses, and the experiment stops
  for anyone, to merge by hand, although nix would lock it.
- An experiment input declared at a branch and a rev (`?ref=<branch>&rev=`
  in `flake.nix`) still makes that branch a running experiment, which bump
  keeps level, but bump never moves the input: that needs `flake.nix`
  changed.
- Bump moves inputs to their branches only; no `swl.toml` is read.
  Zwanenzang also moves with every merge train, to its master and the MRs
  aboard (see [Merge trains](#merge-trains)), so bump finds it current
  unless zwanenzang's master moved since the last train.
- `--check` evaluates each relocked flake (common and every consumer),
  which takes a lot of memory; it is off by default.
- Each moved GitHub input asks the compare API once (anonymously 60
  requests an hour).
- `swl status` does not show pending bumps (inputs that moved upstream);
  `bump --dry-run` is the plan.
- An MR is found by the pull ref at the bump branch's head, as `land` finds
  a consumer's, else in the forge's list of open MRs (`GET
  /repos/{owner}/{repo}/pulls?state=open`, by its head branch) before one is
  opened; one that the pull ref does not show at the pushed head yet waits
  for nobody: rerun.

## Promote

`swl promote [<rev>] [--dry-run] [--timeout S] [--interval S]`
fast-forwards common's promotion branch to `<rev>` (default common's
`origin/master`), for what reached master without a consumer (pushed or
merged directly), and then waits for the declared sources. Like `bump` it
needs no workspace and runs from anywhere: it works in common's source from
the config (see [Config](#config)). The branch (`swan-lake-current`) and the
sources (the GitHub mirror) are those that `bump` promotes to (see
[Bump](#bump)): declared by the config's repos that lock common at their
base, one branch, else it refuses.

It fetches common's remote, then:
- refuses (an error) a `<rev>` that is not a commit of `origin/master`'s
  history, or not known;
- when the branch has the rev already, pushes nothing;
- when the branch is an ancestor of the rev, lists each commit it moves the
  branch over (`<rev> <subject>`), then `git push origin
  <rev>:refs/heads/<branch>` from the source, never forced, and prints
  `next: swl bump`, to move the consumers to it (it does not run `bump`). A
  refused push (a protected branch) waits for the owner, with the command,
  as in `land`; a branch that moved since the fetch waits for nobody:
  rerun;
- else (the branch has commits the rev lacks) it refuses, for the owner;
- then, also when nothing was pushed, each declared source must have the
  rev in the branch: polled every `--interval` (default 10 s) for up to
  `--timeout` (default 300 s), as `land`; after that, rerun.

There is no confirmation prompt. `--dry-run` fetches and reads as a run does
and prints the push it would do, writing nothing. Exit status as `bump`'s: 0
when promoted and in the declared sources, also when it was already (and for
a dry run), 3 when it waits for the owner, 5 for nobody (the mirror), 2 on
errors. Only common is promoted: the forks' `swan-lake-current…` branches
are not (see [Fork](#fork)).

## Fork

Common's inputs point at branches of the owner's GitHub forks: `github:binarin/nixpkgs/swan-lake-current/nixos-26.05`,
`…/swan-lake-current/nixpkgs-unstable`, `github:binarin/home-manager/swan-lake-current/release-26.05`,
and a bare `swan-lake-current` for disko, sops-nix, flake-parts and the
others; an experiment's at `swan-lake-next/<X>`. `swl bump` moves common to
whatever these branches have; `swl fork` moves the branches. It needs no
workspace. A fork is named `<owner>/<repo>` (`binarin/nixpkgs`), or by its
repo name alone when only one of the forks that common declares has it.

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
  anonymous reads are limited to 60 an hour. A run asks about one request
  per fork (its parent) and one per branch whose upstream moved (the
  compare): a dry run of `swl fork set --auto` over common's ten forks
  took 26 in 2026-12. So set
  the token for reads too (any token will do for public forks) when
  running it more than about twice an hour.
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
branch of common that a consumer's base locks as `common-next…` (see
[Bump](#bump) for the consumers), other than the promotion branch
(`swan-lake-current`) and master. By name:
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

The fork step of promoting an experiment: for each root input that
`<common-rev>` (a commit of common's source after a fetch, such as
`origin/<experiment branch>`) declares at `swan-lake-next/<X>`,
`swan-lake-current/<X>` of that fork is created at the rev that
`<common-rev>`'s lock pins (not the next branch's head, which may have
moved), or fast-forwarded there when it exists and is an ancestor of it;
one that has the rev already (`swl fork set --auto` moved it on) is left,
done. Else (the current branch has commits that the rev lacks, and lacks
the rev) it waits for the owner. Two inputs that lock the same next branch at different revs are an
error. The next branches are left; `cleanup` deletes them once nothing
references them.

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
repos (see [Bump](#bump)), so the config must list every one: a configured
repo whose base cannot be read (it names no remote) is an error, as is a
rev of common that a base locks and common's source lacks, and nothing is
deleted. A repo without a `flake.lock` locks nothing and does not count.
The locks are read once, at the start: one that lands during the run is
not seen.

Fork branches are `<owner>/<repo>:<branch>`, of `swan-lake-next/*` or
`swan-lake-current/*` only; `--common-branch` names a branch of common (an
experiment's), not its master or promotion branch, and not the head of an
open MR on the forge (from the list of open MRs, as `ls` reads it; one that
cannot be listed is an error): promote merges the experiment's MR first,
abandon closes it. A branch is deleted with a lease on the head just read,
from common's source, never prompting for credentials: `git -C <source>
push --force-with-lease=refs/heads/<branch>:<head> <url> --delete
refs/heads/<branch>`, with the fork's GitHub URL, or common's remote. A
deletion that fails waits for the owner, with that command; one whose
branch moved meanwhile waits for nobody: rerun. A branch that is gone
already is reported. Common's branch is deleted on its forge only (its
source's remote).

A fork branch just set for an experiment (`swl fork set
swan-lake-next/<X>`, before the experiment's start MR lands in a consumer)
is referenced by no base lock yet: do not name it to `cleanup` until then.

## Experiment

An experiment is a branch of common that a consumer's base locks as a
`common-next…` input (swan-lake's `common-next`), other than the promotion
branch and master (see [Landing](#landing)), with its common MR into master;
its own inputs may point at forks' `swan-lake-next/<X>` branches (see
[Fork](#fork)). Every merge train levels it with what lands, in the same
CI round, and relocks its consumers' inputs (see [Merge
trains](#merge-trains)); `swl bump` levels it too, and moves its
`swan-lake-next/<X>` inputs forward (see [Bump](#bump)). Since the train
pushes its branch, fetch before building it again.
The branch holds only what swl writes: its input declarations, its
`flake.lock` and those merges from master. A fix for what the new
dependencies break lands on master, written so that it works with both
the current and the experiment's dependencies (a version check, an option
or attribute probe), and reaches the experiment with the next train;
`swl publish` refuses commits on the experiment's branch or a branch made
from it, and `swl status` flags them (see [Status](#status)). A fix that
cannot be made conditional is pushed to the branch by the owner, by hand.
To build or inspect a running experiment, join its common MR: `swl start
swan-lake-common#<MR>` gives the consumers that lock it and a
`swan-lake-common@<input>` checkout on its branch (see [Joining a running
experiment](#joining-a-running-experiment)).
`swl experiment start` starts it, `opt-in` and `opt-out` move machines
onto it and off it, `promote` ends it with its promotion, `abandon` without
one. Each is stateless and rerunnable as `land` is: each run reads the
state afresh, does what it can and stops at the first step it cannot do,
with `land`'s exit status (0 when done, and for a dry run; 3 when the next
step waits for the owner, 4 for anyone, 5 for nobody: CI, a mirror, the
forge; 2 on errors); `--dry-run` reads as a run does, prints the first
write and writes nothing. Like `bump` they work in scratch worktrees of the
configured sources (start also pushes from the workspace). Each change of a
consumer is an MR from a branch that swl owns, one commit on its base:
rebuilt on a moved base and pushed with a lease while it has nothing but
that commit (anything else on it waits for anyone), opened, and merged as
`bump` merges its MR, when its checks succeed. The machines' opt-ins are
the lines `<machine> = "<set>"` of the consumer's `common-sets.toml`,
edited with `toml_edit`, the comments kept; a machine without a line there
is refused.

### `swl experiment start <consumer> [<machine>...] [--input common-next[-<label>]] [--workspace W] [--dry-run] [--timeout S] [--interval S]`

Starts the experiment of the workspace's checkout of common (the one there
is, `swan-lake-common` or `swan-lake-common@<input>`), on its branch, in
`<consumer>`'s slot `--input` (default `common-next`), with `<machine>...`
opted in. Steps:

1. Checks, before anything is written: the checkout on a branch (not
   master or the promotion branch), clean, with commits master lacks, its
   origin branch in HEAD (as `swl publish` checks); the consumer's input
   idle (`common-next.follows = "common"`, or a `url` at `common`'s branch,
   such as `github:binarin/swan-lake-common/swan-lake-current`) or at this
   branch (a rerun). One that runs another experiment is refused, naming
   `--input common-next-<label>`; an input `flake.nix` does not declare is
   refused too: start adds no input, declare `common-next-<label>` as the
   idle slot in an MR first. So is a start branch of the input (not in the
   consumer's base) that starts another experiment: abandon that one, or use
   a label. Each machine must have a line in `common-sets.toml`.
2. The branch pushed to origin fast-forward.
3. The declared sources of common (the consumers' `common` URLs: the
   GitHub mirror) waited for, to have the branch's head.
4. The consumer's start MR, from `swl-experiment-start-<input>`, one commit
   `swl: start experiment <branch>: <input> at <rev>, for <machine>, …`:
   the input's URL string in `flake.nix` replaced where it stands (the one
   on a line that names the input, when `common`'s has the same URL) by the
   same source at the branch (`github:<owner>/<repo>/<branch>`, or the
   `ref` query parameter; checked against what nix parses); an input with
   `follows = "common"` gets such a `url` instead, made from `common`'s. The
   declarations are evaluated again: only that input's may change;
   `flake.lock` relocked with the input at the branch's head as `bump`
   relocks, held to the pin policy; the machines' lines set to the input.
   `swl check` accepts it: a retarget of `common-next` (rule (iii)). A
   `flake.nix` this edit cannot change (the URL not found on the input's
   own line, another declaration changed by the edit) waits for anyone, to
   declare it by hand. A start branch of the input that starts another
   experiment by now waits for anyone too.
5. Common's MR into master found, or opened as a draft titled as `swl
   publish` titles it (`WIP: ` and the first subject), whatever step 4
   ended with, but only once a consumer's start branch or base locks the
   branch: before, an MR of it would be an ordinary one, which `land`
   would merge and promote. No `swl.toml` entry is written anywhere: the
   consumers lock the branch itself.

Until the start MR lands, no consumer's base locks the branch: its start
branch makes common's MR a starting experiment instead (`experiment
(common-next of swan-lake, starting in swl-experiment-start-common-next)`
in `status`), which `land` and `refresh` refuse as a running one (see
[Landing](#landing)), and `bump` does not suggest refreshing. A start MR
closed by hand leaves that branch, which still guards common's MR: do not
delete it by hand (common's draft MR would then be an ordinary one, which
`land` merges and promotes), but `swl experiment abandon` the experiment,
which closes common's MR first. Once it lands, a rerun is
done (with machines not yet on it, it opts them in, as `opt-in`). HEAD must
then keep the rev the consumer locks. A pushed head that moved on is
pushed again, and the start MR, while open, rebuilt at it.

### `swl experiment opt-in <consumer> <machine>... [--input I]`, `swl experiment opt-out <consumer> <machine>... [--input I]`

Moves machines of `<consumer>`'s `common-sets.toml` onto the input
(default `common-next`), which its base must run as an experiment (declared
at a branch of common other than the promotion branch and master; else
refused), or, with `opt-out`, those of them on it back to `common`. One MR
of that file alone, from `swl-experiment-opt-in-<input>` (or `-opt-out-`),
one commit `swl: opt in to <input> (<branch>): <machine>, …` (`opt out
of`); nothing when every machine is so already. A machine without a line
is refused. Deploying the machines is the owner's.

### `swl experiment promote [<experiment>] [--dry-run] [--direct] [--timeout S] [--interval S]`

Promotes a running experiment: it becomes common's master and
`swan-lake-current`, and each consumer goes back to common alone. One that
a consumer at common's master runs lands by plain merges instead (see
[Consumers at common's master](#consumers-at-commons-master)): promote
refuses it.
`<experiment>` is `swan-lake-common#<MR>` or the experiment's branch;
without it, the one running experiment (an error when none or several run).
Once the consumers' end MRs have landed no experiment runs any more: name it
then, as every rerun to the end may; the messages name it in the command to
rerun (`rerun swl experiment promote <branch>`). Like `bump` it needs no workspace and
works in scratch worktrees of the configured sources. Stateless, as `land`:
each run reads the state afresh and goes on from the first step not done;
rerun it to continue. Steps:

0. Checks: the branch, its MR into master (one closed without merging
   waits for anyone; none is an error), and the consumers' inputs that lock
   the branch. An open MR whose branch only a consumer's start branch
   locks is a starting experiment: refused (an error), its start MR lands
   first (`swl experiment start`), or abandon it. An open MR whose branch
   no consumer's base or start branch locks is no running experiment:
   refused (an error; `swl land` lands it). A merged
   one, on a rerun, needs no consumer to lock it any more, but one must
   have once: a commit of a consumer's base history that adds or removes
   `"ref": "<branch>"` in `flake.lock` (`git log -S`), at which (or at its
   parent) the lock runs the branch as a `common-next…` input. Else it was
   never an experiment, and is refused (`swl promote` and `swl bump` finish
   an ordinary MR). For each such consumer that has
   a `common-sets.toml` at its base, the machines still on `common` there
   are a warning (they have not run the experiment); promoting is the
   owner's call.
1. While the MR is open: when master has commits the branch lacks, master
   is merged into it as `bump` levels an experiment (see [Bump](#bump)),
   but its `swan-lake-next…` inputs stay at the revs the branch locks, and
   pushed fast-forward. Then the CI of the branch's head: pending (or none
   yet) waits for nobody, failing for anyone.
2. For each root input the branch declares at a GitHub fork's
   `swan-lake-next/<X>`, `swan-lake-current/<X>` is created or
   fast-forwarded to the rev the branch locks, as `swl fork promote` does
   (see [Fork](#fork)): without `SWL_GITHUB_TOKEN`, or refused, it waits for
   the owner, with the `gh api` command.
3. The URL flip: one commit on the branch, `swl: experiment <branch>: its
   swan-lake-next inputs at swan-lake-current`, the inputs listed in its
   body. Each such input's `url` in `flake.nix` (a string, beside which its
   declaration may have more, such as home-manager's
   `inputs.nixpkgs.follows`; the string found where it stands: its one
   occurrence, else the one on a line that names the input) gets
   `swan-lake-current…` for `swan-lake-next…`, and the declarations are
   evaluated again: each must be the old one with only that `url` changed,
   and nothing else may change. One that is not so waits for anyone, to
   flip by hand. Its lock
   node gets the new `original` (as nix parses the new URL) and, for a git
   source, the new `locked.ref`; the rev, and everything else in the lock,
   stays: what `nix flake lock` locks for the same rev, without fetching
   anything. Each `swan-lake-current…` branch must have the locked rev
   first (asked as `swl check` asks), else it waits for the owner: step 2
   for a GitHub fork, a push by hand for any other source (the command is
   given). Pushed fast-forward; then its CI, as in step 1. A master that
   moves on meanwhile is merged in again by step 1. A branch without
   `swan-lake-next…` inputs (flipped already, by hand too) skips steps 2
   and 3.
4. The MR is merged as `land` merges a shared MR (marked ready, merged by
   fast-forward when green), or with `--direct` pushed to master by the
   owner as `land --direct` pushes it, but its branch is kept
   (`delete_branch_after_merge` false; `--direct` does not delete it
   either): the consumers' locks pin it until their end MRs land. A
   refused merge names `swl experiment promote --direct <branch>` for the
   owner. `land` refuses this MR (see [Landing](#landing)), and any head
   that declares a `swan-lake-next…` fork branch; promote merges it below
   those guards, after step 3 declared them at `swan-lake-current…`. The
   merge commit is then promoted to `swan-lake-current` (unless that has
   it already) and the branch's tip waited for in the declared sources, as
   `land` and `swl promote` do.
5. Each consumer (see [Bump](#bump)), with the tip of `swan-lake-current`
   as the promoted rev (the merge commit, or a later promotion that has
   it):
   - one whose base locks the experiment gets one end MR, from the branch
     `swl-experiment-end-<input>`: its common inputs moved forward to the
     promoted rev, each input that locks the experiment declared as
     `common` is (`github:binarin/swan-lake-common/swan-lake-current`, the
     idle slot; its URL string replaced in `flake.nix` where it stands, as
     the flip finds it, and the declarations evaluated again) and locked at `common`'s new rev, and
     its `common-sets.toml` lines naming that input set to `"common"`
     (edited with `toml_edit`, comments kept); relocked as `bump` relocks,
     held to the pin policy, one commit `swl: end experiment <branch>:
     common, common-next at <rev>`. `swl check` accepts it: a forward move
     of `common` and a retarget of `common-next` (rule (iii)). The branch
     is swl's own, as `swl-bump-common` is for bump: rebuilt on a moved
     base and pushed with a lease while it has nothing but that commit;
     anything else on it waits for anyone. It is not the bump branch, so
     that `bump` keeps its own rules for that one;
   - any other gets a plain bump MR, as `bump` makes it (`swl-bump-common`),
     unless its bump branch, not in its base, moves common past that rev
     already (a later bump): that is left as it is, never moved back, and
     the consumer waits for nobody until that bump MR merges.

   Each is merged as `bump` merges: when its checks succeed (waiting for
   nobody until then; failing CI waits for anyone), also with `--direct`.
6. Cleanup, after step 5 also while its MRs wait, as `swl fork cleanup`
   (see [Fork](#fork)), of: the experiment's branch; the
   `swan-lake-next/<X>` fork branches that `flake.lock` declares at any
   commit of the experiment (from where its commits begin to the merge
   commit); and the `swan-lake-current/<X>` fork branches that master
   declared where the experiment's commits begin and the merge commit does
   not (`nixos-26.05`, `release-26.05`). Bare `swan-lake-next` and
   `swan-lake-current` branches are never candidates. Where its commits
   begin is the MR's merge base as the forge gives it (Forgejo keeps the
   one from before a fast-forward merge), unless that is the merge commit
   itself (as after a push to master, `--direct`), or it gives none: then
   only the branch is a candidate, said so, and the fork branches are `swl
   fork cleanup`'s, by name. No merge in the history is taken for it: one
   on master's first-parent line may be another branch's. A flip done by
   hand is cleaned up too. A branch that a base lock still references (the experiment's while
   swan-lake's end MR is open; 26.05 while nixos-config's bump MR is) is
   reported and left, which is no wait: a later run deletes it, and says
   so. A fork branch that another experiment needs before any base lock
   references it is kept, and said so, as `abandon` keeps it (see below):
   one that the head of another open MR of common declares (also a
   `swan-lake-current/<X>` an MR not yet rebased onto the promotion still
   declares), or common's lock at a rev a consumer's start branch locks;
   when those cannot all be read, no fork branch is a candidate. A later
   run deletes it once nothing declares it. Common's branch is deleted on its forge; when a declared source
   (the GitHub mirror) still has it afterwards, that is reported: its push
   mirror deletes it on its next sync, else delete it there by hand.

`--direct` (the owner) changes how common's MR lands only (step 4): steps
1 and 3 still wait for CI, so what lands on master was built, and the
consumers' MRs still merge when green. `--dry-run` reads as a run does,
prints the plan (each step, with the fork branches, the inputs to flip, the
consumers' MRs and the cleanup candidates) and the first write, and writes
nothing. The exit status is `land`'s: 0 when everything is done (also with
branches left for a later run) and for a dry run, 3 when the next step
waits for the owner, 4 for anyone, 5 for nobody (CI, a mirror, the forge:
rerun later), 2 on errors. A run that exits 0 updates the views quietly,
as `land` does.

### `swl experiment abandon [<experiment>] [--dry-run] [--timeout S] [--interval S]`

Gives up a running (or starting) experiment, named as for `promote`
(without it, the one that runs; once no consumer runs it, name it). A
merged MR is refused (it landed); an open one that no base or start branch
locks is no experiment (close it on the forge); a closed one, on a rerun,
must have been one, as `promote` tells it. Steps:

1. Common's MR closed (its branch stays until the cleanup). The forge
   refusing it waits for the owner, with the MR's page, and the run stops
   there: with the consumers' MRs merged and it open, nothing would keep
   `land` from merging it.
2. Each consumer: a start branch that starts it has its open MR closed and
   is deleted with a lease, so that it never merges; where its base locks
   the experiment, an abandon MR from `swl-experiment-abandon-<input>`,
   built as promote's end MR (step 5 there) but with `common` left where
   it is: the inputs that run it declared as `common` is and locked at
   `common`'s rev, or following `common` in a consumer that declares it at
   common's master, their machines in `common-sets.toml` back on `common`;
   one commit `swl: abandon experiment <branch>: common-next at <rev>`.
   `swl check` accepts it (a retarget of `common-next`).
3. Once common's MR is closed and no start branch starts it any more (its
   locks are no references: one merged later would lock deleted
   branches), the cleanup, as promote's step 6, of the experiment's
   branch and the `swan-lake-next/<X>` fork branches `flake.lock` declares
   at any commit of the MR's head not in master; no `swan-lake-current/<X>`
   branch is a candidate. A fork branch that another experiment needs
   before any base lock references it is kept, and said so: one that the
   head of another open MR of common declares, or common's lock at a rev a
   consumer's start branch locks (another than the experiment's own); when those cannot all be read, no fork
   branch is a candidate (`swl fork cleanup` takes them by name). A branch
   a base lock still references (the experiment's while the abandon MR is
   open) is left for a later run, which is no wait. Common's branch is
   deleted on its forge only, as promote deletes it: a declared source (the
   GitHub mirror) that still has it afterwards is reported, and its push
   mirror deletes it on its next sync (else delete it there by hand).

`--dry-run` also prints the plan (the MR to close, the consumers' MRs, the
cleanup candidates). The fork branches are not moved, and the machines
not deployed: moving them back is the owner's.

## Limits

- Only checkouts listed directly in the workspace count. An input that is in
  `flake.nix` but not yet in the lock cannot be derived by the workspace
  shim; CI gets it from the manifest.
- `git+file:` sees tracked files only. Use `git add -N` for new files.
- Only `.nix` files and the lock of overridden checkouts are watched. After
  changing other sources (for example a Rust tool in common), run
  `nix-direnv-reload`.
- The wrappers name the `swl` store path that ran `swl env`, which `env`
  keeps alive with the workspace's GC root. Rerun `swl env` after updating
  swl; until then the wrappers run the old one, and `status` warns about it.
  A swl run from outside the store (a cargo build) is not rooted.
- The nix option table is finite. The value of an unknown option can be taken
  for an installable, so the shim may then add overrides to a store-path call
  (harmless) or miss the default `.`. Before the subcommand, only words that
  are nix subcommands are taken as one.
- `nix profile`, `nix fmt` and the legacy `nix-*` commands pass through.
- nh's lock-flag refusal applies to any flake, not only to workspace ones.
- Not verified: `nh os switch/boot/test` activation, `--build-host`,
  `--target-host`, and deploy-rs `--remote-build`.
- No stacked MRs: `publish` opens MRs against the base branch only, and
  stops at a branch whose open MR merges into another branch (see `swl
  publish` under [Manifest and landing](#manifest-and-landing));
  `status` shows such an MR as `MR stacked onto <branch>`; the landing
  leaves it out. swl never retargets an MR: retarget it by hand once its
  parent landed. `ws prune` and the `status` lookups of a branch gone on
  the remote ask for its MR into the base only: a branch whose MR merged
  into another branch is kept, as not landed.
- `finalize`'s history fetch is cheap for swan-lake-common, but would fetch
  the whole commit history of a large fork such as nixpkgs.
- `ls` reads the workspaces one after another, each as `status` does, so
  it takes as long as their `status` runs together (less the repeated
  fetches), and it fetches the base remote of every repo of the config for
  the experiments behind common; `--no-fetch` is the quick view. It lists
  up to 20 pages of 50 open MRs per repo. Which MRs a workspace holds it
  tells by its checkouts' branches, the workspace's branch in its consumer
  repos and its `swl.toml` entries only: an MR of the workspace's ticket on
  a repo it has no consumer checkout of, on another branch than its
  checkout's, and that no entry names, is listed.
- `land` follows one change in one workspace, step by step: an MR that waits
  for CI stops the run, also when later MRs could proceed (`--follow`
  waits in the same process instead; several changes land in a lane per
  consumer repo, side by side, but in one process, so one lane's long step
  delays the others' next look). It knows a
  merge's outcome from Forgejo's answer (200 merged, 201 scheduled, 409
  conflict, 403/405 refused, the reasons of a 405, a 500 by git
  ancestry) and messages; a
  scheduled auto-merge that fails shows as the MR still open on the next
  run. These answers, Forgejo's scheduled merge that waits for a status
  event, and the schedule that a direct merge deletes, are tested against
  the fake forge of the tests only, not against Forgejo itself; so are
  `--direct`'s cancel (204, 404 for none) and marking (405 when manual
  merges are not allowed, 409 for a commit not in the base), and branch
  protection, which the tests fake with a pre-receive hook.
- `refresh` (and `land`'s rebase) knows a protected MR branch only from a
  refused push. It refuses branches with merge commits rather than
  linearizing them. It rebases with the user's git identity and signing
  configuration, as a rebase by hand does. A consumer's CI that ran against
  a shared MR's old head is not rerun by the shared MR's push.
- `land` tells a landed consumer from the forge's pull refs and its
  remote-tracking branch, or, once the merge deleted the branch, from the
  MR of the branch (`GET /repos/{owner}/{repo}/pulls/{base}/{branch}`): a
  topic branch at the base whose name an older, merged MR had, with its
  merge commit in HEAD, reads as landed too.
- `status`, `land` and `publish` look up the MR of a branch with `GET
  /repos/{owner}/{repo}/pulls/{base}/{branch}` (percent-encoded), which
  Forgejo answers with any one MR of that head and base: for a branch name
  used again, possibly an older one. The tests' fake forge answers with the
  highest-numbered, so which one Forgejo picks is not tested. A base branch
  with a `/` is sent as `%2F`, also not tested against Forgejo: should its
  router not decode it, the lookup finds no MR.
- `swl check` guards against mistakes, not against a hostile MR author: on
  `pull_request` the MR's own workflow runs it, with the swl of the MR's own
  lock (`nix run --inputs-from . common#swl`), so the MR can change both. A
  hardened setup would run it from `pull_request_target`, with swl from the
  base branch and no secrets in that job.
- `check` refuses moves of inputs that are not GitHub or `https://` git
  sources (tarballs, GitLab, sourcehut, …), even legitimate ones: bump
  those on master directly.
- `finalize` relocks a root input as a whole: nested entries land when the
  parent (common) has bumped and promoted them.
- `status` tells a landing from a plain lock bump by the branch's history:
  commits since the merge base must touch `swl.toml`. A bump on a branch
  that once had entries for other reasons looks like a landing.
- `status` knows a shared MR only through a consumer's `swl.toml` entry, or,
  for a running (or starting) experiment's MR of common, by the consumers'
  locks (their bases', their start branches'): an MR opened by hand
  without either shows as `needs publish`. It tells an obsolete MR (its
  change in its base already) for consumer MRs only; an
  obsolete shared MR shows as open, and `land` (or `refresh`) stops at it
  when its rebase leaves nothing: close it. A consumer's MR is
  the pull ref at its branch head, so a push that Forgejo has not recorded
  yet hides it for a moment.
- `status --from` reads the declared branch of a nested entry
  (`common/zwanenzang`) from its parent entry's MR; without a parent entry
  the promotion is `unknown`.
- `start` keeps an existing checkout as it is, also on another branch; it
  says so, and switching is left to you.
