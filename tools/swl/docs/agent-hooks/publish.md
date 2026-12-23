# Publishing

## `swl publish <consumer>`

Run it in the workspace (or pass `--workspace`) once the work is
committed. For the consumer checkout `<consumer>`:

1. Each shared checkout that overrides one of the consumer's inputs and
   whose HEAD differs from the rev the consumer locks: its branch is
   pushed to `origin`, fast-forward only, and its MR into the base is
   found or opened as a draft (`WIP: <first commit's subject>`). A HEAD
   already in the base is skipped.
   A ticket ID in the branch name is named in a new MR's title and body
   (`WIP: SL-123: <subject>`, `Ticket: SL-123`), consumer MRs included;
   the title names it once when the subject has it already (`(SL-123)`).
2. The MRs are written into the consumer's `swl.toml`, committed alone on
   the consumer branch (`swl: manifest for swan-lake-common#24`).
3. The consumer branch is pushed and its MR found or opened (not a draft;
   the body lists the dependencies).

Everything is checked before anything is pushed. It refuses a detached
HEAD, the base branch itself, uncommitted changes to tracked files, a
consumer branch that changes `flake.lock`, and a remote branch that HEAD
does not contain: it never force-pushes, so fetch and rebase or merge
first. It refuses a branch whose MR merged without these commits (they
predate a rebase): put new work on a new branch, in a new workspace. It
refuses a branch whose open MR merges into another branch (stacked). It
needs fj's login (`swl agent-hooks show-document forge`) and refuses
without one, before pushing.

Rerunnable: rerun it after new commits. It finds the existing MRs, pushes
only what is new and leaves a current `swl.toml` as it is. A shared branch
behind its base is published with a warning (`swl refresh` rebases it
once its MR is open).

Work on common alone (no consumer beside it) is published with
`swl publish swan-lake-common`: no `swl.toml` entries, just its MR.

## `swl.toml`

A consumer branch that needs unmerged shared changes names their MRs:

```toml
[inputs.common]
repo = "swan-lake-common"
mr = 24

[inputs."common/zwanenzang"]
repo = "zwanenzang"
mr = 7
```

- `publish` writes it (adds or updates entries, never removes one) and
  rewrites it in a fixed form. Master never has one.
- CI builds the consumer MR with those inputs overridden by the MRs'
  heads, and `swl check` gates it.
- The owner lands the change (`swl land`), which queues it for the
  owner's lander daemon: everything queued lands together in a merge
  train, a branch `swl-train/<repo>` and draft MR `swl: train <repo>`
  per repo (master plus a merge of each MR; consumers relocked to
  common's train head, `swl.toml` dropped) with one CI round; each
  running experiment's branch gets common's head merged in (pushed as
  `swl-train-next/<branch>`, no CI gate) and the consumers' `common-next…`
  relock to it, one that does not merge is left as it is; once all
  are green, each master lands at its train head, the experiment
  branches with common's. A shared change boards
  whole or not at all; queuing is the go-ahead for its `WIP:` drafts,
  which the lander marks ready
  as they board (title without the prefix); a draft without `WIP:`
  leaves the change out until someone marks it ready. Changes
  queued with `--direct`, or naming `common/zwanenzang`, land on their
  own: shared MRs merge, common is promoted, `swl finalize`. A change
  that stops stays in the queue (`swl ls`). `swl land --all` queues
  every change that waits only on the owner or CI (`WIP:` drafts too):
  publish only what is meant to land. The lander moves the views to
  master after each landing. Not for agents: report the MRs and stop;
  never push `swl-train/*` or `swl-train-next/*`, or touch the train MRs.

## After publishing

`swl status` shows each MR's stage, CI and next step
(`swl agent-hooks show-document status`). Typical next steps for you:
`swl publish <consumer>` again (new or unpushed commits), fixing CI,
or `swl refresh` (below). Steps that wait for the owner (merge, promote,
land) are not yours.

## `swl refresh [--dry-run]`

Rebases the change's open MR branches onto their bases' current tips and
pushes them with a lease, shared MRs first, then the consumers; use it
when `status` says a branch is behind its base or the base moved
`flake.lock`. `--dry-run` says what it would rebase and writes nothing.
Each checkout must be clean, on the MR's branch and at its remote head;
an MR with merge commits since its base waits for you to rebase it by
hand. A conflict that rerere resolves from a recorded resolution does
not stop it; it names those files, to review. With nothing to rebase it
names each MR and why (contains its base, already in it, merged or
closed), or a checkout without an MR with its stage and next step. A
running experiment's MR is never rebased (exit 3). Exit 0 when every MR
branch contains its base or was rebased; otherwise the overview's exit
statuses.

## swl's version bumps

A change to swl's user-visible behaviour bumps `tools/swl/version.nix`
(its header says how). A bump on both sides of a rebase or merge is no
conflict: swl's merge driver (interim until SL-493) takes the larger
`changeNumber` plus one and the later time, in `swl refresh` and the
train, and in a plain `git rebase` once `swl views` has set the git
config. A conflict in it means the config is missing: resolve it so.
