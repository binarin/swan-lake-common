# `alpha` runs a configuration with the guard and carries, as a
# specialisation, the same configuration for host `beta`: the guard refuses
# beta's for every action until the machine is renamed by hand. `installer`
# runs nixos-install for a system called `target`, which the guard lets
# through only in its chroot.
{
  pkgs,
  inputs,
  module,
}:
let
  inherit (pkgs) lib;

  target =
    (inputs.nixpkgs.lib.nixosSystem {
      modules = [
        inputs.nixpkgs.nixosModules.readOnlyPkgs
        module
        (
          { modulesPath, ... }:
          {
            imports = [ (modulesPath + "/profiles/minimal.nix") ];
            nixpkgs.pkgs = pkgs;
            system.stateVersion = "26.05";
            networking.hostName = "target";
            # No boot loader: the install's `switch-to-configuration boot`
            # then only runs the pre-switch checks and syncs.
            boot.loader.grub.enable = false;
            fileSystems."/" = {
              device = "/dev/disk/by-label/nixos";
              fsType = "ext4";
            };
          }
        )
      ];
    }).config.system.build.toplevel;
in
pkgs.testers.runNixOSTest {
  name = "hostname-guard";

  nodes.alpha = {
    imports = [ module ];
    networking.hostName = "alpha";
    documentation.enable = false;
    system.stateVersion = "26.05";
    boot.loader.grub.enable = false;
    specialisation.beta.configuration.networking.hostName = lib.mkForce "beta";
  };

  nodes.installer = {
    documentation.enable = false;
    system.stateVersion = "26.05";
    virtualisation.diskSize = 4096;
    virtualisation.additionalPaths = [ target ];
    nix.settings.substituters = lib.mkForce [ ];
  };

  testScript =
    { nodes, ... }:
    let
      toplevel = nodes.alpha.system.build.toplevel;
    in
    ''
      own = "${toplevel}/bin/switch-to-configuration"
      beta = "${toplevel}/specialisation/beta/bin/switch-to-configuration"
      failed = "Pre-switch check 'hostnameGuard' failed"

      def refused(machine, command, action, expected, running):
          out = machine.fail(f"{command} 2>&1")
          print(out)
          assert failed in out, out
          assert f"refusing to {action} a configuration for host '{expected}' on host '{running}'" in out, out
          assert f"run 'hostname {expected}' on it first" in out, out
          assert "NIXOS_NO_CHECK=1" in out, out

      start_all()
      alpha.wait_for_unit("multi-user.target")
      installer.wait_for_unit("multi-user.target")

      with subtest("another host's configuration is refused for every action"):
          for action in ["switch", "boot", "test", "dry-activate"]:
              refused(alpha, f"{beta} {action}", action, "beta", "alpha")
          # nixos-rebuild --install-bootloader sets it on a running host.
          refused(alpha, f"NIXOS_INSTALL_BOOTLOADER=1 {beta} boot", "boot", "beta", "alpha")
          alpha.succeed("test \"$(uname -n)\" = alpha")
          alpha.succeed("test \"$(readlink /run/current-system)\" = ${toplevel}")

      with subtest("its own configuration is accepted for every action"):
          for action in ["dry-activate", "test", "boot", "switch"]:
              out = alpha.succeed(f"{own} {action} 2>&1")
              assert failed not in out, out
          alpha.succeed("test \"$(readlink /run/current-system)\" = ${toplevel}")

      with subtest("NIXOS_NO_CHECK=1 skips the guard"):
          alpha.succeed(f"NIXOS_NO_CHECK=1 {beta} dry-activate")

      with subtest("renaming by hand first lets the new configuration in"):
          alpha.succeed("hostname beta")
          alpha.succeed(f"{beta} switch")
          alpha.succeed("test \"$(readlink /run/current-system)\" = \"$(readlink -f ${toplevel}/specialisation/beta)\"")
          refused(alpha, f"{own} switch", "switch", "alpha", "beta")
          alpha.succeed("hostname alpha")
          alpha.succeed(f"{own} switch")
          alpha.succeed("test \"$(readlink /run/current-system)\" = ${toplevel}")

      with subtest("nixos-install with another hostname is let through in its chroot"):
          installer.succeed("mkdir -p /mnt")
          out = installer.succeed(
              "nixos-install --root /mnt --system ${target} --no-channel-copy --no-root-passwd 2>&1"
          )
          print(out)
          assert "hostname guard: skipped in the nixos-install chroot (configuration for 'target', installer 'installer')" in out, out
          installer.succeed("test \"$(readlink -f /mnt/nix/var/nix/profiles/system)\" = ${target}")

      with subtest("the chroot alone does not skip the guard"):
          refused(
              installer,
              "nixos-enter --root /mnt -- ${target}/bin/switch-to-configuration boot",
              "boot",
              "target",
              "installer",
          )
    '';
}
