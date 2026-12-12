{ self, inputs, ... }:
{
  # Refuses to switch to (or boot, test, dry-activate) a configuration built
  # for another machine: its `networking.hostName`, fixed when it was
  # evaluated, must be the running hostname. This catches deploying
  # `.#a` to host b with any tool, since every one of them ends in the new
  # configuration's switch-to-configuration, which runs the pre-switch checks.
  #
  # Renaming a machine on purpose: run `hostname <new name>` on it first (it
  # lasts until the next boot), then deploy; or set NIXOS_NO_CHECK=1, which
  # skips all pre-switch checks.
  #
  # The one case let through is nixos-install (and so nixos-anywhere): it runs
  # `switch-to-configuration boot` in a chroot of the new system with
  # NIXOS_INSTALL_BOOTLOADER=1, while the hostname is still the installer's.
  flake.nixosModules.hostname-guard =
    {
      config,
      lib,
      pkgs,
      ...
    }:
    let
      inherit (config.networking) hostName;
      coreutils = lib.getBin pkgs.coreutils;
    in
    {
      key = "swan-lake-common.modules.nixos.hostname-guard";

      assertions = [
        {
          assertion = hostName != "";
          message = "hostname-guard compares networking.hostName with the running hostname, so it must be set";
        }
      ];

      # The new configuration's switch-to-configuration runs it as
      # `<check> <new toplevel> <action>`, in the caller's environment, so
      # NIXOS_INSTALL_BOOTLOADER reaches it.
      system.preSwitchChecks.hostnameGuard = ''
        expected=${lib.escapeShellArg hostName}
        running=$(${coreutils}/bin/uname -n)
        action=''${2-}

        # NIXOS_INSTALL_BOOTLOADER=1 alone does not mean an install:
        # `nixos-rebuild --install-bootloader` sets it on a running host too.
        # So the chroot is needed as well, told apart as systemd's
        # running_in_chroot() does: the root of PID 1 is not our root
        # (`systemd-detect-virt --chroot` itself would also obey
        # SYSTEMD_IGNORE_CHROOT).
        # nixos-enter shares the installer's PID 1 and bind-mounts its /proc
        # into the chroot. Its own NIXOS_ENTER_REEXEC would not tell an install
        # from a manual nixos-enter, so it is not used. If /proc/1/root cannot
        # be read, this is no chroot: the guard stays on.
        in_chroot=
        if init_root=$(${coreutils}/bin/stat -L -c %d:%i /proc/1/root 2>/dev/null) \
          && [ "$init_root" != "$(${coreutils}/bin/stat -c %d:%i /)" ]; then
          in_chroot=1
        fi

        if [ "$running" = "$expected" ]; then
          :
        elif [ "''${NIXOS_INSTALL_BOOTLOADER-}" = 1 ] && [ -n "$in_chroot" ]; then
          echo "hostname guard: skipped in the nixos-install chroot (configuration for '$expected', installer '$running')"
        else
          echo "hostname guard: refusing to $action a configuration for host '$expected' on host '$running'."
          echo "To rename this machine on purpose, run 'hostname $expected' on it first, then deploy again;"
          echo "or set NIXOS_NO_CHECK=1 to skip all pre-switch checks."
          exit 1
        fi
      '';
    };

  perSystem =
    { pkgs, lib, ... }:
    let
      evalWith =
        hostName:
        (inputs.nixpkgs.lib.nixosSystem {
          modules = [
            inputs.nixpkgs.nixosModules.readOnlyPkgs
            self.nixosModules.hostname-guard
            {
              nixpkgs.pkgs = pkgs;
              system.stateVersion = "26.05";
              boot.loader.grub.enable = false;
              fileSystems."/" = {
                device = "none";
                fsType = "tmpfs";
              };
              networking.hostName = hostName;
            }
          ];
        }).config;
      failedAssertions = config: map (a: a.message) (lib.filter (a: !a.assertion) config.assertions);
      named = evalWith "alpha";
    in
    {
      ciMatrixSystems = [
        "test-hostname-guard"
        "heavy-hostname-guard-vm-test"
      ];
      # The VM test below covers the behaviour; this keeps the script's
      # shellcheck and the assertion in the merge request tests.
      tests.hostname-guard =
        assert lib.assertMsg (
          failedAssertions named == [ ]
        ) "hostname-guard: failing assertions: ${builtins.toJSON (failedAssertions named)}";
        assert lib.assertMsg (lib.any (lib.hasPrefix "hostname-guard ") (
          failedAssertions (evalWith "")
        )) "hostname-guard: an empty networking.hostName is not rejected";
        assert lib.assertMsg (lib.hasInfix "expected=alpha" named.system.preSwitchChecks.hostnameGuard)
          "hostname-guard: the check does not carry the configuration's hostname";
        pkgs.runCommand "hostname-guard-check" { } ''
          test -x ${named.system.preSwitchChecksScript}
          touch $out
        '';

      # A heavy test (modules/ci-matrix.nix); run it with
      # `nix build -L .#legacyPackages.x86_64-linux.heavy.hostname-guard-vm-test`.
      heavy.hostname-guard-vm-test = import ./_vm-test.nix {
        inherit pkgs inputs;
        module = self.nixosModules.hostname-guard;
      };
    };
}
