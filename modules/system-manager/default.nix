{ self, ... }:
let
  common = self;
in
{
  # The system-manager stack for non-NixOS hosts, as a flake-parts module for
  # consumers: it declares the flake outputs `systemModules` and
  # `systemConfigs` and defines the system modules (the `bentos` and `bubuntu`
  # baselines and their parts) in the consumer's flake, as `self.systemModules.*`
  # there. Build a configuration with lib/make-system-config.nix.
  #
  # common does not declare a system-manager input yet, so `bentos` and
  # `bubuntu` take it from the consumer's `inputs.system-manager`. Everything
  # else comes from common itself (`common` below is common's flake `self`).
  flake.flakeModules.system-manager = {
    key = "swan-lake-common.flakeModules.system-manager";
    imports = [
      ./_system-modules.nix
      ./_apt.nix
      ./_yum.nix
      ./_sysctl.nix
      ./_nix-path.nix
      ./_logind.nix
      ./_uwsm.nix
      ./_compat.nix
      ./_chrome-policies.nix
      (import ./_home-manager.nix common)
      (import ./_sops.nix common)
      (import ./_sshd.nix common)
      ./_bentos.nix
      (import ./_bubuntu.nix common)
    ];
  };
}
