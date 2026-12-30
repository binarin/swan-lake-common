# Experiments and forks: dry runs only

Agents run these commands with `--dry-run` only (and `swl fork set --auto`
without `--apply` and without forks named, which is a dry run). Every run
that writes, opening or merging consumer MRs or writing or deleting fork
branches, is the owner's. Never edit `common-sets.toml`, the experiment
inputs in `flake.nix`, or `flake.lock` by hand. A dry run reads as a real
run does, prints the plan and the first write it would make, writes
nothing, needs no fj login, and exits 0 (2 on errors).

## Experiments

An experiment is a branch of common that a consumer's base locks as a
`common-next` input (or `common-next-<label>`), with its common MR into
master as a draft. Machines opt in through the lines `<machine> = "<set>"`
of the consumer's `common-sets.toml`. Each command is stateless and
rerunnable: it reads the state, does what it can and stops at the first
step it cannot do (exit 3 owner, 4 anyone, 5 nobody, 2 error).

```
swl experiment start swan-lake [<machine>...] [--input common-next-<label>] --dry-run
swl experiment opt-in swan-lake <machine>... [--input <input>] --dry-run
swl experiment opt-out swan-lake <machine>... [--input <input>] --dry-run
swl experiment promote [<experiment>] --dry-run
swl experiment abandon [<experiment>] --dry-run
```

- `start` runs in a workspace whose common checkout is on a branch with
  commits master lacks, and clean. A real run pushes the branch,
  opens the consumer's MR retargeting its idle slot (`common-next`, declared
  as `common` or following it) to the branch with the machines set, then
  common's draft MR. A slot already running another experiment is
  refused, naming `--input common-next-<label>`.
- `opt-in`/`opt-out` move machines onto the running experiment or back to
  common, by an MR of `common-sets.toml` alone.
- Each merge train merges what lands into every running experiment's
  branch and relocks the consumers' inputs of it; the branch moves then,
  so fetch before building it again. `swl bump` levels it too
  and moves its `swan-lake-next` inputs.
- `promote` lands a running experiment: its branch brought level, its fork
  branches promoted, its inputs declared at `swan-lake-current…` again, its
  common MR landed, each consumer back on common. It refuses one that a
  consumer at common's `master` runs: merge common's MR, then a consumer MR
  that moves `common` to it and restores `common-next.follows = "common"`.
  `swl land` refuses any head that declares a `swan-lake-next…` fork branch.
- `abandon` closes common's MR and puts the consumers' slots back to idle.
- `<experiment>` is `swan-lake-common#<MR>` or the branch; without it, the
  one running experiment.

In `swl status`, common's MR or checkout of a running experiment is
`experiment (common-next of swan-lake)`, next `swl experiment promote`,
waiting for the owner.

An experiment's branch holds only what swl writes: its inputs, its
`flake.lock` and merges from master. Fix what the new dependencies break
on master, in a workspace off master, so that it works with both the
current and the experiment's dependencies (a version check, an option
probe); the next train brings it in. `swl publish` refuses local commits
or changes on the experiment's branch or a branch made from it; `swl
status` flags them. A fix that cannot be conditional is the owner's.

## Joining a running experiment

To build or inspect one, join its common MR, as `swl ls` names it:
`swl start swan-lake-common#<MR>`.
The workspace has the consumers that lock it and
`swan-lake-common@common-next` on its branch, to build their machines
against it (`swl agent-hooks show-document start`). Not `swl start
<branch>`, nor common alone with `--branch`.

## Forks

Common's inputs point at branches of the owner's GitHub forks:
`swan-lake-current/<X>` (or a bare `swan-lake-current`) for common, and
`swan-lake-next/<X>` for an experiment's inputs. `swl bump` moves common
to them; `swl fork` moves the branches, by fast-forward only. It needs no
workspace.

```
swl fork set --auto [--dry-run]
swl fork set <fork> <branch> <upstream-ref>[@rev] --dry-run
swl fork promote <common-rev> --dry-run
swl fork cleanup <fork>:<branch>... [--common-branch <branch>] --dry-run
```

- `set --auto` with no fork named is a dry run: for each fork branch that
  common's master and running experiments declare, whether it can be
  fast-forwarded to the upstream branch it follows. A branch with patches
  on top, or missing, waits for the owner.
- `set <fork> <branch> <upstream-ref>` creates or fast-forwards one
  `swan-lake-current*` or `swan-lake-next*` branch to an upstream ref.
- `promote` creates or moves the `swan-lake-current/<X>` branches to the
  revs an experiment's lock pins at `swan-lake-next/<X>`.
- `cleanup` deletes fork branches and experiment branches that no base
  branch's lock references.

A fork is `<owner>/<repo>` or its repo name. A fork branch that waits or
fails does not stop the others. GitHub limits anonymous reads to 60 an
hour, and a dry run of `set --auto` takes about 26
(`swl agent-hooks show-document forge`).
