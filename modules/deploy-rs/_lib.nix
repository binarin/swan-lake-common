# SPDX-FileCopyrightText: 2020 Serokell <https://serokell.io/>
# SPDX-FileCopyrightText: 2020 Andreas Fuchs <asf@boinkor.net>
#
# SPDX-License-Identifier: MPL-2.0
#
# deploy-rs v1.0.0's `lib.activate.custom` and `lib.activate.nixos`, from its
# flake.nix, built on nixpkgs' `deploy-rs` package: the package has only the
# `deploy` and `activate` binaries, and the flake's lib is what makes a profile
# deployable (`/deploy-rs-activate`, `/activate-rs`). Keep it in step with
# upstream when `pkgs.deploy-rs` moves to a new release.
#
# `activate.systemManager` is not upstream's: see there.
#
# `pkgs` is the target's package set (such as `nixosConfigurations.<name>.pkgs`):
# `/activate-rs` runs its `activate` there.
pkgs:
let
  inherit (pkgs) lib;
in
{
  activate = rec {
    # `custom base activate`: `base` plus the scripts deploy-rs runs on the
    # target. `activate` runs on a plain deploy; DRY_ACTIVATE, BOOT and TEST
    # run `dryActivate`, `boot` and `test` from the attribute set, or only
    # print the activation script when they are not set.
    custom = {
      __functor =
        customSelf: base: activate:
        pkgs.buildEnv {
          name = ("activatable-" + base.name);
          paths = [
            base
            (pkgs.writeTextFile {
              name = base.name + "-activate-path";
              text = ''
                #!${pkgs.runtimeShell}
                set -euo pipefail

                if [[ "''${DRY_ACTIVATE:-}" == "1" ]]
                then
                    ${customSelf.dryActivate or "echo ${pkgs.writeScript "activate" activate}"}
                elif [[ "''${BOOT:-}" == "1" ]]
                then
                    ${customSelf.boot or "echo ${pkgs.writeScript "activate" activate}"}
                elif [[ "''${TEST:-}" == "1" ]]
                then
                    ${customSelf.test or "echo ${pkgs.writeScript "activate" activate}"}
                else
                    ${activate}
                fi
              '';
              executable = true;
              destination = "/deploy-rs-activate";
            })
            (pkgs.writeTextFile {
              name = base.name + "-activate-rs";
              text = ''
                #!${pkgs.runtimeShell}
                exec ${pkgs.deploy-rs}/bin/activate "$@"
              '';
              executable = true;
              destination = "/activate-rs";
            })
          ];
        };
    };

    # `nixos nixosConfigurations.<name>`
    nixos =
      base:
      (
        custom
        // {
          dryActivate = "$PROFILE/bin/switch-to-configuration dry-activate";
          boot = "$PROFILE/bin/switch-to-configuration boot";
          test = "$PROFILE/bin/switch-to-configuration test";
        }
      )
        base.config.system.build.toplevel
        ''
          # work around https://github.com/NixOS/nixpkgs/issues/73404
          cd /tmp

          $PROFILE/bin/switch-to-configuration switch

          # https://github.com/serokell/deploy-rs/issues/31
          ${
            with base.config.boot.loader;
            lib.optionalString systemd-boot.enable "sed -i '/^default /d' ${efi.efiSysMountPoint}/loader/loader.conf"
          }
        '';

    # `systemManager <system-manager toplevel>`. system-manager has no
    # dry-activate, boot or test, but its pre-activation assertions (such as
    # the profile guard) must refuse in those modes too, so they run there
    # alone. A switch is `bin/activate`, which runs them first itself.
    systemManager =
      base:
      let
        assertionsOnly = mode: ''
          $PROFILE/bin/preActivationAssertions
          echo "system-manager has no ${mode} mode: only its pre-activation assertions ran, nothing was activated."
        '';
      in
      (
        custom
        // {
          dryActivate = assertionsOnly "dry-activate";
          boot = assertionsOnly "boot";
          test = assertionsOnly "test";
        }
      )
        base
        "$PROFILE/bin/activate";
  };
}
