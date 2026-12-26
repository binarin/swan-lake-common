# Starting and joining a change

## A new change

```
swl start SL-0122-x swan-lake-common
swl start SL-0123-short-name swan-lake swan-lake-common@common
swl start SL-0124-x nixos-config swan-lake-common@common zwanenzang@zwanenzang
```

- Arguments: the workspace name (the ticket and a short name), at least
  one consumer, and the `<repo>@<input>` shared checkouts the change
  touches (`swl agent-hooks show-document workspace` for the naming).
  A change to common alone has common as its only consumer and no
  `@common` checkout; a consumer is in the workspace only when the change
  edits it, or all of them when common is to be tested against every
  consumer.
- It works from any directory: the workspace is created below the
  configured `workspaces/` directory. `--workspace <dir>` picks another
  directory instead.
- Every checkout goes on the branch named after the workspace, lower-cased
  (`sl-0123-short-name`; `--branch` sets another). An existing local
  branch is used, else the remote's, else a new one at the base. The
  sources are fetched first (`--no-fetch` uses the refs already there).
- Then it runs `swl env` and `direnv allow` in each consumer, and ends
  with the checkouts and a `cd` hint. Only an interactive shell with the
  `swl` shell function changes directory; you `cd` yourself.
- Rerunnable: rerun the same command to finish an interrupted start, or
  with more checkouts to add them. Existing checkouts are kept as they
  are, and one on another branch is reported, never changed.
- It refuses, before adding anything: a name that differs from an existing
  workspace's only in case or zero-padding (use that workspace); an
  existing directory that is not a worktree of the repo's configured
  source; a misnamed checkout, naming the right name; a branch checked out
  in another worktree, naming that worktree and the command that frees it.

## Joining a published change

```
swl start swan-lake#12
```

- An argument `<consumer>#<MR>` is a consumer MR, never a workspace
  name; `--from swan-lake#12` is the explicit form, and giving both is an
  error. It takes no checkouts and no `--branch`: the MR's `swl.toml`
  names them. A consumer that is not configured is an error. `#` is
  reserved for this: a new workspace's name or `--branch` with one is
  refused.
- Reads the consumer MR's head branch and its `swl.toml`. Without
  `--workspace`, it reuses a workspace whose full directory name matches
  that branch, ignoring case and ticket zero-padding; several matches are
  an error. It does not match by ticket alone. If none matches, it makes
  `workspaces/<consumer branch>`.
- The consumer tracks its MR branch; each `swl.toml` entry gets its
  `<repo>@<input>` checkout on the entry's MR branch when open, detached
  at its merge commit when merged. A closed or unknown MR is an error
  before anything is added.
- For a nested entry (`common/zwanenzang`) without a parent entry, it adds
  the parent's checkout too, detached at the rev the consumer locks, as CI
  builds it.
- Rerunning moves a clean checkout without commits of its own to the MR's
  current head: a fast-forward, or a reset when the MR was force-pushed.
  A checkout that is dirty or has commits of its own stops the run,
  nothing changed, naming the commits and how to keep (rebase, then
  `swl publish`) or drop them.
- An AGit MR's checkout (the consumer's or an entry's) goes on a local
  branch named after its topic, at the MR head, without an upstream:
  `swl publish` pushes to the MR again.
- It refuses an MR whose branch is gone (merged and deleted) or ambiguous
  (`swl-train*` branches do not count).

## Joining a running experiment

`swl start swan-lake-common#<MR>` of a running experiment gives, not
common alone, each consumer whose base locks it (on the workspace's
branch) and `swan-lake-common@<input>` on its branch, so they build
against it. One workspace per experiment, its branch's name, is for
building and inspecting; fixes go to master (`swl agent-hooks
show-document experiment`).

Joining needs the forge for MR state; private consumer repos need fj's
login (`swl agent-hooks show-document forge`).

## Getting the workspace path

For scripts and runbooks, use `--print-workspace` with either form of
`start`, including reruns. On success stdout is one newline-terminated
absolute workspace root, with the actual directory spelling, not a
checkout path. Progress and diagnostics go to stderr; a failed start
prints no path. Paths containing a newline cannot be printed in this mode.

```sh
workspace=$(command swl start --print-workspace 'swan-lake#12') &&
  cd "$workspace/swan-lake"
```

Check for the option with `swl start --help` on the host running the
command. Do not construct the path from an MR branch or parse human
output. `command swl` bypasses the interactive shell function; that
function still gets its first consumer checkout through `SWL_CD_FILE`,
not through stdout.

## Next

Edit and commit in the checkouts, build and test from the consumer
(`swl agent-hooks show-document testing`), then publish
(`swl agent-hooks show-document publish`).
