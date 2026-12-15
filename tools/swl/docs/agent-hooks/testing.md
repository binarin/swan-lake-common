# Building and testing

## In a consumer

Run nix, nh and deploy in the consumer checkout through its dev shell, so
that the workspace's wrappers apply the shared checkouts' overrides:

```
direnv exec . nix flake check
direnv exec . nix build -L .#legacyPackages.x86_64-linux.tests.<test>
direnv exec . nix build .#nixosConfigurations.<machine>.config.system.build.toplevel
```

- The consumer's `.envrc` sources the `.envrc.local` that `swl env`
  wrote, which puts the workspace's `.swl/bin` first on `PATH` and passes
  the overrides to the dev shell. `swl start` runs `direnv allow`; if
  direnv says the `.envrc` is blocked, run `direnv allow` there.
- The wrappers run `swl shim`: for a local flake that is a checkout of the
  workspace, nix gets `--override-input <input> git+file:<checkout>` for
  each overridden input, and `--no-write-lock-file`. Other calls pass
  through unchanged.
- Uncommitted changes in a shared checkout count (`git+file:` sees the
  working tree), but new files must be `git add`ed: a flake sees tracked
  files only, in consumers and shared checkouts alike.
- While overrides apply, the shim refuses lock updates (exit 1):
  `nix flake lock`, `nix flake update`, `--update-input`,
  `--recreate-lock-file`, `--commit-lock-file`, `--output-lock-file`, and
  nh's `-u`/`-U`. A change that needs a new lock goes through its MR and
  landing, not by hand.
- `swl status` shows, per shared checkout, the rev each consumer locks and
  how far HEAD is ahead of it, which tells what the overrides change.
- After adding or removing a checkout, rerun `swl env` (then
  `direnv reload` in the consumers).
- A shared checkout has no `.envrc.local`. To build it with the
  workspace's overrides (common with a zwanenzang checkout), call the
  wrapper by its path from inside it: `../.swl/bin/nix build ...`.
- `nh` and `deploy` go through the same wrappers; their own nix calls get
  the overrides too.

## What to run

A flake's `checks` hold only formatting and evaluation. Tests are in two
tiers outside `checks`: `legacyPackages.<system>.tests.<name>`, which gate
MRs, and `legacyPackages.<system>.heavy.<name>`, long-running ones (VM
tests and the like), which run nightly on master and on dispatch.

`nix flake check` evaluates the packages, devShells and tests, and builds
none of them. It does not evaluate the systems: no machine, deploy
profile, home or system-manager configuration, and no test or heavy
entry that evaluates one (VM tests, guest toplevels, checks of the
machines' configurations), which the flake names in
`perSystem.ciMatrixSystems`. Nix keeps every configuration it evaluates
in memory until the process ends, so several systems in one process
take minutes and many GB; evaluate a system alone, one per command:

```
direnv exec . nix eval --raw .#nixosConfigurations.<machine>.config.system.build.toplevel.drvPath
direnv exec . nix eval --raw .#deploy.nodes.<node>.profiles.<profile>.path.drvPath
direnv exec . nix eval --raw .#ciMatrix.x86_64-linux.<entry>.drvPath
```

The last form takes any CI matrix entry, such as `deploy-system-<node>`
or `test-<name>`.

- Always run `nix flake check`.
- If the change touches a machine, or a module or package a machine
  uses, also evaluate that machine's system as above (its deploy
  profile, or its nixosConfiguration where it has no deploy node), and
  each touched test named in `ciMatrixSystems`.
- Otherwise build only the tests for what the change touched, named in
  the brief where it names them, and the outputs you changed.
- Do not build `heavy` tests during development unless one is crucial to
  the change.
- Leave the full matrix to CI: `nix eval --json
  .#ciMatrix.x86_64-linux --apply builtins.attrNames` lists its entries,
  and CI evaluates and builds each one, every system included, by its own
  job as `.#ciMatrix.x86_64-linux.<entry>`; `ciMatrixHeavy` is the heavy
  set.

## CI

CI builds an MR against the heads of the MRs its `swl.toml` names, and
gates the MR with `swl check`: `flake.lock` may change only by a landing,
a forward move, an experiment retarget or a merge train's relock, which
swl makes. `CI green`,
`CI failing` or `CI pending` in `swl status` is the MR head's combined
commit status.

## Testing swl itself

swl lives in swan-lake-common under `tools/swl` (Rust). From a checkout of
swan-lake-common:

```
nix build -L .#legacyPackages.x86_64-linux.tests.swl-lint
```

runs `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`
and checks of these documents (sizes, references): run it after
editing them. `tests.swl-<area>` (land, bump, status, workspace) runs
the other tests in `tests/` of that area, as CI does. `nix build .#swl`
builds `./result/bin/swl` and runs the unit tests in `src/`. The default
dev shell has no cargo. The nix build sees only the tracked files of the
paths in `tools/swl/src-fileset.json`: `git add` a new file first.

## Diagnostics

`SWL_LOG=debug` logs every command swl runs (git, nix, curl) and every
forge request on stderr; `SWL_LOG=swl::forge=trace` adds the answers.
`SWL_SHIM_LOG=<file>` appends a line per wrapper call.
