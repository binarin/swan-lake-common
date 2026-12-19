{
  self,
  inputs,
  lib,
  ...
}:
let
  common = self;

  # Bound to common's system-manager and nixpkgs. The caller passes pkgs,
  # normally common's configured-pkgs.<system>.system-manager, which carries
  # nixgl's overlay.
  makeSystemConfig =
    (import ../../lib/make-system-config.nix {
      inherit lib;
      nixos = "${inputs.nixpkgs}/nixos";
      inherit (inputs.system-manager.inputs) userborn;
      system-manager-src = inputs.system-manager;
    }).makeSystemConfig;
in
{
  # The system-manager stack for non-NixOS hosts, as a flake-parts module for
  # consumers: it declares the flake outputs `systemModules` and
  # `systemConfigs` and defines the system modules (the `bentos` and `bubuntu`
  # baselines and their parts) in the consumer's flake, as `self.systemModules.*`
  # there. Build a configuration with common's `lib.makeSystemConfig`.
  #
  # Everything, system-manager included, comes from common itself (`common`
  # below is common's flake `self`).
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
      (import ./_bentos.nix common)
      (import ./_bubuntu.nix common)
    ];
  };

  flake.lib.makeSystemConfig = makeSystemConfig;

  perSystem =
    { system, lib, ... }:
    let
      pkgs = common.configured-pkgs.${system}.system-manager;
      systemModule = file: (file { self = common; }).flake.systemModules;
      systemConfig = makeSystemConfig {
        inherit pkgs;
        modules = [
          (systemModule (import ./_home-manager.nix common)).home-manager
          (systemModule (import ./_compat.nix)).compat
          {
            services.graphical-desktop.enable = true;
            users.users.alice = {
              isNormalUser = true;
              home = "/home/alice";
            };
            home-manager.useGlobalPkgs = true;
            home-manager.users.alice = {
              imports = [ common.homeModules.swayidle ];
              home.stateVersion = "26.05";
            };
          }
        ];
      };
      hm = systemConfig.config.home-manager.users.alice;
    in
    {
      ciMatrixSystems = [ "test-system-manager-swaylock-host" ];

      # swayidle's lock on a system-manager host runs the host's swaylock
      # without the home configuration naming it.
      tests.system-manager-swaylock-host =
        let
          lockScript = hm.services.swayidle.events.lock;
        in
        assert lib.assertMsg (
          hm.programs.swaylock.package == pkgs.swaylock-host
        ) "programs.swaylock.package is ${hm.programs.swaylock.package}, not swaylock-host";
        pkgs.runCommand "system-manager-swaylock-host-check" { } ''
          grep -qF ${pkgs.swaylock-host}/bin ${lockScript}
          touch $out
        '';

      tests.uwsm-user-units =
        pkgs.runCommand "uwsm-user-units"
          {
            expected = builtins.concatStringsSep "\n" (import ./_uwsm-user-units.nix) + "\n";
            passAsFile = [ "expected" ];
          }
          ''
            LC_ALL=C ls -1 ${pkgs.uwsm}/lib/systemd/user | LC_ALL=C sort > actual
            LC_ALL=C sort "$expectedPath" > expected
            if ! diff -u expected actual; then
              echo "modules/system-manager/_uwsm-user-units.nix differs from ${pkgs.uwsm.name}'s lib/systemd/user (- list, + package)" >&2
              exit 1
            fi
            touch $out
          '';
    };
}
