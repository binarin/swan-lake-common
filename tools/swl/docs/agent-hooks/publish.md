# Publishing

## `swl publish <consumer>`

Run it in the workspace (or pass `--workspace`) once the work is
committed. For the consumer checkout `<consumer>`:

1. Common's checkout, when its HEAD differs from the rev the consumer
   locks: its branch is pushed to `origin`, fast-forward only, and its MR
   into the base is found or opened. A HEAD already in the base is skipped.
2. The consumer's `flake.lock` is committed with `common` at the head of
   common's MR (`flake.lock: common at <rev>`). Leave that file to it.
3. The consumer branch is pushed and its MR found or opened. It depends on
   common's; when your login may not set that, CI does.

MRs are opened ready to merge, titled by the first commit's subject. A
ticket ID in the branch name is named in a new MR's title and body
(`SL-123: <subject>`, `Ticket: SL-123`); the title names it once when the
subject has it already. In a repo with `ticket_ids = false` in the config
(beaking-cove) they name none; leave the ID out of its branch name too.

Everything is checked before anything is pushed. It refuses a detached
HEAD, the base branch itself, uncommitted changes to tracked files, and a
remote branch that HEAD does not contain (it never force-pushes): fetch and
merge or rebase first. It refuses a common checkout that lacks the commit
the consumer's base locks: bring it up to master. It refuses a branch whose
MR merged without these commits: put new work on a new branch, in a new
workspace. It refuses a branch whose open MR merges into another branch
(stacked), and local work on a running experiment's branch or one made from
it (`swl agent-hooks show-document experiment`). It needs fj's login (`swl
agent-hooks show-document forge`). Without write access, MRs go through
AGit (`refs/for/<base>/<branch>`).

Rerun it after new commits: it pushes only what is new, and moves the
consumer's lock to common's new head.

Common alone (no consumer beside it) is published with
`swl publish swan-lake-common`: its MR, with no consumer MR.

## zwanenzang

With a `zwanenzang@zwanenzang` checkout, `publish` opens its MR too, and
leaves common's `flake.lock` alone. The change lands first; CI then
opens or refreshes common's MR "flake.lock: update zwanenzang".

## After publishing

Report the MRs and stop: the owner merges common's first, then the
consumer's, unchanged. The landing check of a consumer's MR is red until
common's has merged, and then runs again by itself.

`swl status` shows each MR's stage and next step (`swl agent-hooks
show-document status`). Typical for you: `swl publish <consumer>` again
(new or unpushed commits), or fixing CI.

## Keeping up with master

A branch that is only behind its base needs nothing. When it conflicts, or
needs what master has, merge the base into it, in common first, then
publish again:

```
git fetch origin && git merge origin/master
```

A rebase of a pushed branch needs a force-push, which `publish` does not
do. When `flake.lock` conflicts in a consumer, take master's
(`git checkout --theirs flake.lock` in a merge), and `swl publish` locks
common again.

## `swl bump [--dry-run]`

Moves common's inputs forward to the heads of their declared branches, and
opens one common MR with that, from the branch `swl-bump`; a rerun updates
the MR. Inputs whose branch was rewritten are left and reported. Run it when
asked to, or to see with `--dry-run` what would move.

## swl's version bumps

A change to swl's user-visible behaviour bumps `tools/swl/version.nix`
(its header says how). Once `swl views` has set the git config, git merges
bumps on both sides by itself. On a conflict, take the larger
`changeNumber` plus one and the later time.
