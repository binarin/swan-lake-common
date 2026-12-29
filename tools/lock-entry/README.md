# lock-entry

Knows how a `flake.lock` entry is built for an input whose git repository is
at hand, and uses that to write, check and merge entries. It evaluates no
Nix, uses no network and needs only `git`.

`lock-entry --help` describes the commands. The input has to be a `github:`
one, declared with an owner, a repository and at most a `ref`.

## What an entry is made of

The commit gives `rev`, `lastModified` (its committer time), `narHash` (of
the tree that `git archive` gives, as in GitHub's tarball) and the nested
inputs (its own `flake.lock`, with the paths moved below the input). Only two
things come from the old entry: the declaration (`original`) and the nested
inputs that the consumer makes follow an input of its own. An override that
leads back into the same input (`inputs.common.inputs.a.follows =
"common/b"`), or that names another URL, is not supported: such an entry is
refused, not changed.

`write` also reads the commit that the old entry locks. It replaces a wrong
hash or time, but refuses an entry that differs from that commit in anything
else, such as `flake = false`, as the difference would be lost. Restore a correct entry first.

A commit with a submodule, or without a `flake.lock`, is refused. Files that
use `export-subst` with `%h`, `%d` or `%D` can hash differently at GitHub.

## The merge driver

It merges each root input on its own:

| Input | Changed on one side | Changed on both sides |
|---|---|---|
| ours (`--ours`) | that side's entry, if it equals the one built from its commit | the tip of the branch it is declared with |
| any other | that side's | that side's if both are the same, else a conflict |

- The branch is `master`, also when no `ref` is declared, or an
  `experiment/*`. With another `ref`, a change on both sides is a conflict.
- Declarations and overrides of our inputs are merged separately from the
  commit; incompatible changes are a conflict. So is one of our inputs that
  is on one side only, a `follows` that leads nowhere in the result, and
  a version that is not a well-formed lock.
- When neither side nor the merge base has one of our inputs, `git
  merge-file` merges the text as if there were no driver.
- On a conflict the exit status is 1. Except after that text merge, the file
  is then a single conflict between the two whole versions.

The versions may come from anybody who can open a merge request, and the
driver runs with the forge's rights. So it parses them within limits on size,
depth and number of inputs, and takes from them no unchecked path, option or
branch. A changed entry of our inputs has to match its commit, hash and time
included; the entries of other inputs are not verified.

### In Forgejo

```ini
[git.config]
core.attributesFile = /etc/forgejo-gitattributes
merge.flakelock.driver = /nix/store/…/bin/lock-entry merge --repositories /var/lib/forgejo/repositories --ours common=<owner>/<repo> --ours common-next=<owner>/<repo> %O %A %B
```

with `flake.lock merge=flakelock` in the attributes file.

- The attributes file has to be the global one: the conflict check runs in a
  bare repository, where git does not read `.gitattributes`.
- The driver's name has to be in lower case, as Forgejo changes it to that.
- `--repositories` is Forgejo's `[repository] ROOT`. The tool looks for
  `<owner>/<repo>.git` there, in lower case.
- If the attribute is set and the driver is not, git merges the text.
- Forgejo keeps the result of its conflict check until the head or the base
  of the merge request is pushed to.

## Tests

`tests.lock-entry` runs the commands on throwaway git repositories;
`tests.lock-entry-forgejo` runs nixpkgs' Forgejo with the driver and lands
changes that span two toy repositories (`tests/forgejo.py`, which takes
`forgejo` from `PATH`, so any version can be tried). With `--demo PORT` it stops
once the merge requests are open and leaves the merging to you.
