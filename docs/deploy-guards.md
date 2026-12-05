# Deploy guards

A deploy guard refuses, on the host, to activate a configuration meant for
other hosts. It runs when the configuration activates, so it catches every
tool that deploys it.

## Which guard to import

- NixOS: `nixosModules.hostname-guard`. The configuration's
  `networking.hostName` must be the running hostname. A NixOS configuration
  is for one host; profiles applied to many NixOS hosts are not supported.
- system-manager: `modules.systemManager.profile-guard`, for every profile,
  whether it goes to one host or many. The profile names itself; the host
  lists the profiles it accepts.

```nix
modules = [
  common.modules.systemManager.profile-guard
  { swanLake.profileGuard.profileName = "b-db-k"; }
];
```

The name is made of `A-Z a-z 0-9 . _ -`. The guard is a system-manager
pre-activation assertion: `bin/activate` (so also `system-manager switch`)
and `bin/prepopulate` run it before they change anything.

Deploy a system-manager profile with deploy-rs through
`(common.lib.deployRs pkgs).activate.systemManager systemConfigs.<name>`:
a switch runs `bin/activate`; dry-activate, boot and test run
`bin/preActivationAssertions` alone, as system-manager has no such modes. A
client repo that adds its own steps after `bin/activate` uses
`activate.custom` with the same `dryActivate`, `boot` and `test`.

## Accepting a profile on a host

A host accepts a profile when it has the empty, root-owned file
`/nix/var/nix/accepted-profiles/<name>`; it may accept several. Only a person
or a bootstrap writes it, on purpose: neither deploy-rs nor the profile does,
and nothing else gets past the guard.

A bootstrap writes the marker before the profile's first `bin/activate`, for
example:

```sh
ssh "$HOST" "sudo bash -c '
  install -D -m 0644 /dev/null /nix/var/nix/accepted-profiles/$NAME
  nix-env --profile $SM_PROFILE --set $STORE_PATH
  $STORE_PATH/bin/activate
'"
```

where `$NAME` is the profile's `swanLake.profileGuard.profileName`
(`nix eval --raw .#systemConfigs.<config>.config.swanLake.profileGuard.profileName`).

On a host bootstrapped before the profile had the guard, accept it once by
hand; the guard prints this command when it refuses:

```sh
sudo install -D -m 0644 /dev/null /nix/var/nix/accepted-profiles/<name>
```

## When the guard refuses

- `bin/activate` and `system-manager switch` fail before changing anything.
- deploy-rs ignores how the activation ends on `--dry-activate` and reports
  success even when a guard refused: read its output.
- deploy-rs points the profile link at the new closure before it activates
  it (also for boot and test), and its auto-rollback, on by default, points
  it back after a refusal. With `--auto-rollback false` a refused deploy
  leaves the link on the refused closure, although nothing was activated;
  roll the profile back by hand
  (`sudo nix-env --profile <profile> --rollback`).
