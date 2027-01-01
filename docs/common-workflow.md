# Common upgrades across repositories

Consumers declare `github:binarin/swan-lake-common/master` as `common` and
lock a revision of it. Forgejo push-mirrors common to GitHub. A consumer may
also carry experiment inputs, `common-next` or `common-next-<label>`, at any
ref or revision of swan-lake-common; machines opt in to one by building from it
instead of `common`. An idle experiment input follows `common`.

swl runs this workflow; `tools/swl/README.md` is its reference:

- A change spanning common and consumers is a workspace (`swl start`), whose
  `nix`, `nh` and `deploy` wrappers build each consumer against the workspace's
  common checkout without touching `flake.nix` or `flake.lock`.
- `swl publish` opens the MRs. The consumer's `flake.lock` names the head of
  common's MR, which CI builds it with, and its MR depends on common's.
- The owner merges common's MR, then the consumer's, with the forge's merge
  button.
- `swl check` is the CI gate. On an MR, `flake.lock` changes only by forward
  moves, a move of `common` or an experiment's changes. `common` is declared at
  common's `master`, and each experiment input is a plain swan-lake-common URL
  matching its lock, or follows `common`.
- Each push to zwanenzang's `master` refreshes common's MR "update zwanenzang".
  `swl bump` moves all of common's inputs forward, as one MR of common.
- Experiments are branches `experiment/<name>` of common, started and abandoned
  with `swl experiment`. Each push to common's `master` is merged into them, and
  a push to one refreshes the "update common-next" MR of each consumer that
  runs it.
