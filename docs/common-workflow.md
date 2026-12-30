# Common upgrades across repositories

Common stages changes on Forgejo master; the human promotes a master revision
by advancing `swan-lake-current`, and Forgejo push-mirrors it to GitHub.
Consumers declare `github:binarin/swan-lake-common/swan-lake-current` as
`common` and lock a revision of it. A consumer may also carry experiment inputs,
`common-next` or `common-next-<label>`, at any ref or revision of
swan-lake-common; machines opt in to one by building from it instead of
`common`. An idle experiment input is declared as `common` is, or follows it.

A consumer may instead declare `common` at `master`. Its changes land by plain
merges on the forge, with no promotion: see "Consumers at common's master" in
`tools/swl/README.md`.

swl runs this workflow; `tools/swl/README.md` is its reference:

- A change spanning common and consumers is a workspace (`swl start`), whose
  `nix`, `nh` and `deploy` wrappers build each consumer against the workspace's
  common checkout without touching `flake.nix` or `flake.lock`.
- `swl publish` opens the MRs and records the consumer's dependencies on common
  MRs in its `swl.toml`; CI builds the consumer against those MRs' heads.
- `swl check` is the CI gate. On an MR, `flake.lock` changes only by swl's own
  relocks; on master, `common` is the canonical promoted pin, or is
  declared at common's `master`, and each experiment input is a plain
  swan-lake-common URL matching its lock, or follows `common`.
- The owner lands changes (`swl land`), which merges the MRs, promotes common
  and relocks the consumers onto it; routine upgrades use `swl bump`.
- Experiments are started, promoted and abandoned with `swl experiment`.
