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
- The owner lands the change (`swl land`): once each consumer MR is on its
  base and its CI is green against the shared MRs' current heads (a
  failing consumer stops it before anything merges), the shared MRs merge,
  common is promoted, and the entries become a lock commit on the consumer branch
  (`swl finalize`). `swl land A B` queues changes for the owner's lander,
  a daemon. Consumer MRs without `swl.toml` entries land together in a
  merge train per repo: `swl-train/<repo>`, master plus a merge of each
  MR (never rebased), whose draft MR `swl: train <repo>` runs the one CI
  round that gates them all; master gets merge commits. The other changes
  land one by one in a lane per consumer, common first, then `swl bump`
  runs when a consumer is behind the promoted common. A change that stops
  stays in the queue (`swl ls`). Not for agents: report the MRs and stop;
  never push `swl-train/*` or touch the train MRs.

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
hand. A running experiment's MR is never rebased (exit 3). Exit status:
0 when every MR branch contains its base or was rebased, 3 waits for the
owner, 4 for anyone, 5 for nobody (rerun later), 2 on errors.
