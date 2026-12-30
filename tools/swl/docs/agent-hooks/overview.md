# swl for agents

swl gives each change side-by-side checkouts across swan-lake,
swan-lake-common, nixos-config and beaking-cove (zwanenzang through
common). Consumers build against the workspace's common; a consumer's
`flake.lock` names the common MR it needs. Docs match the running swl; `swl
<cmd> --help` lists flags.

## Rules

- Start every change with `swl start` (creates a workspace under the
  umbrella's `workspaces/`), or join a published change with
  `swl start <consumer>#<MR>`. No manual worktrees; don't use `wts-*`.
- Move umbrella master checkouts (views) only with `swl views`, never
  `git merge` or `git pull`.
- Build and deploy in the workspace consumer's dev shell: `nix`, `nh`
  and `deploy` wrappers apply overrides. Never hand-edit `flake.lock` or
  shared inputs in `flake.nix`.
- Don't restate configuration or put ticket history in code. Keep reasons,
  constraints, user-facing behavior and procedures worth explaining.
  For ordinary preferences, favor eval, builds and daily use over fixtures.
  Keep safeguards against lockout, data loss and unauthorized access.
- Use only `swl experiment` for `common-next*` inputs and `swl fork` for
  forks' `swan-lake-current*`/`swan-lake-next*` branches. Never hand-edit
  `common-sets.toml`. Agents use `--dry-run` only, and `swl fork set --auto`
  without `--apply` or named forks. Write runs are owner-only.
- Changes land by the merge button, which is the owner's: common's MR
  first, then the consumer's. `swl bump`: run it when asked to.
- Never push to a master, and never merge. Your work ends with the
  published MRs, which you report.

## Flow

1. `swl start SL-0123-x swan-lake-common` for common alone; a consumer
   (`swan-lake swan-lake-common@common`) only if the change edits it, all
   three to test common. Or `swl start swan-lake#12`. Then work there.
2. Edit and commit in the checkouts. Build and test from the consumer:
   `direnv exec . nix build ...`.
3. `swl publish <consumer>`: pushes, finds or opens the MRs, locks
   common's in the consumer. Rerun after new commits.
4. `swl status`: each checkout's stage, who it waits for, the next step;
   `swl status swan-lake#12` for a published change.
   `swl ls`: all work in progress.

## Exit status

0 is done, even with a warning; anything else is not. 2 is an error or
refusal (on stderr, `swl: ...`), 1 a failed `swl check` or `swl ci` check. `experiment`, `fork` and `--follow` also
use 3 (waits for the owner), 4 (anyone: you), 5 (nobody: CI, a mirror, the
forge; rerun later). Progress is on stdout; errors and some warnings on
stderr.

## Topics

| task | read |
|---|---|
| layout, `ws`, `env`, selecting a workspace | `swl agent-hooks show-document workspace` |
| `start`, joining an MR, rerunning them | `swl agent-hooks show-document start` |
| building and testing, the wrappers, testing swl | `swl agent-hooks show-document testing` |
| `publish`, keeping up with master, `bump` | `swl agent-hooks show-document publish` |
| `status` and `ls`: stages, waits, next steps | `swl agent-hooks show-document status` |
| following them: `--follow`, read-only | `swl agent-hooks show-document follow` |
| forge logins, CI logs, "must be public" errors | `swl agent-hooks show-document forge` |
| experiments and forks, dry runs | `swl agent-hooks show-document experiment` |
| writing or reviewing runbooks | `swl agent-hooks show-document runbooks` |

## Delegating

When delegating swl work, paste this overview and the relevant topics
into the task.
