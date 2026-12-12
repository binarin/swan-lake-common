# swl for agents

swl makes a workspace per change across swan-lake, swan-lake-common,
nixos-config and beaking-cove (zwanenzang through common): side-by-side checkouts whose
consumers build against each other, MRs tied together in `swl.toml`.
These documents come with the swl that runs; `swl <cmd> --help` has flags.

## Rules

- Every change to those repos starts with `swl start` (it creates the
  workspace under the umbrella's `workspaces/`), or
  `swl start <consumer>#<MR>` to join a published change (`--from` is the
  explicit form). No worktrees by hand; not the `wts-*` directories.
- Build and deploy from the consumer's dev shell in the workspace, so the
  workspace's `nix`, `nh` and `deploy` wrappers apply the overrides. Never
  edit `flake.lock`, or the shared inputs in `flake.nix`, by hand.
- Experiments (`common-next*` inputs) only through `swl experiment`; the
  forks' `swan-lake-current*`/`swan-lake-next*` branches only through
  `swl fork`. Never edit `common-sets.toml` by hand. Agents run these with
  `--dry-run` only, and `swl fork set --auto` without `--apply` or forks
  named. Every run that writes is the owner's.
- Owner only, do not run: `swl land` (also `--follow`, or with several
  changes), `swl bump` (also `--follow`), `swl promote`, `swl finalize`,
  and experiment or fork runs that write. A running `land` or `bump` locks
  its repos; another one stops, exit 2, naming it.
- Never push master or `swan-lake-current`; never merge or promote. Your
  work ends with the published MRs, which you report.

## Flow

1. Start with the checkouts the change touches, from anywhere (branch
   `sl-0123-short-name` in every checkout):
   - common alone: `swl start SL-0123-short-name swan-lake-common`,
     no consumer;
   - consumers too: each consumer the change edits, plus
     `swan-lake-common@common`, e.g.
     `swl start SL-0123-short-name swan-lake swan-lake-common@common`.
   Never add a consumer the change does not edit just to build common
   against it; to test common against the consumers, add all of them
   (swan-lake, nixos-config, beaking-cove), not one.
   Or join a published change: `swl start swan-lake#12`. Then work in
   that directory.
2. Edit and commit in the checkouts. Build and test from the consumer
   checkout: `direnv exec . nix build ...`.
3. `swl publish <consumer>`: pushes, finds or opens the MRs, writes
   `swl.toml`. Rerun after new commits.
4. `swl status`: each checkout's stage, who it waits for, the next step;
   `swl status swan-lake#12` for a published change.
   `swl ls`: all work in progress. With `--follow` either keeps
   watching until nothing moves on its own (read-only: agents may run
   it).

## Exit status

0 is done, also when a warning was printed; anything else is not. 2 is an
error or refusal (on stderr, `swl: ...`). Multi-step commands and
`--follow` also use 3 (waits for the owner), 4 (anyone: you), 5 (nobody:
CI, a mirror, the forge; rerun later). Progress is on stdout; errors and
some warnings on stderr.

## Topics

| task | read |
|---|---|
| layout, `ws add/remove/prune`, `env`, selecting a workspace | `swl agent-hooks show-document workspace` |
| `start`, joining an MR, rerunning them | `swl agent-hooks show-document start` |
| building and testing, the wrappers, testing swl | `swl agent-hooks show-document testing` |
| `publish`, `swl.toml`, `refresh` | `swl agent-hooks show-document publish` |
| `status` and `ls`: stages, waits, next steps | `swl agent-hooks show-document status` |
| watching them: `--follow`, read-only | `swl agent-hooks show-document follow` |
| forge logins, "must be public" errors | `swl agent-hooks show-document forge` |
| experiments and forks, dry runs | `swl agent-hooks show-document experiment` |
| runbooks: landing, views, deploys | `swl agent-hooks show-document runbooks` |

## Delegating

When you hand swl work to another agent, paste this overview (and the
topics it needs) into its task instead of having it read the docs again.
