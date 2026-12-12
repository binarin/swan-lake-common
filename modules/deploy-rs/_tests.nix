{
  pkgs,
  inputs,
  deployRs,
}:
let
  inherit (pkgs) lib;
  inherit (deployRs pkgs) activate;

  base = pkgs.writeTextDir "share/base" "base\n";
  # Without dryActivate/boot/test, those modes only print the activation script.
  printing = activate.custom base "echo switch";
  dispatching =
    (
      activate.custom
      // {
        dryActivate = "echo dry-activate";
        boot = "echo boot";
        test = "echo test";
      }
    )
      base
      "echo switch";

  # A stand-in for a system-manager toplevel: each script names itself and
  # exits with FAKE_EXIT, so a refusing assertion is FAKE_EXIT=1.
  fakeScript =
    script:
    pkgs.writeShellScriptBin script ''
      echo ${script}
      exit "''${FAKE_EXIT:-0}"
    '';
  systemManager = activate.systemManager (
    pkgs.symlinkJoin {
      name = "system-manager";
      paths = [
        (fakeScript "activate")
        (fakeScript "preActivationAssertions")
      ];
    }
  );

  # What `activate.nixos` puts beside the system. Only evaluated: building it
  # would build the whole system.
  nixosProfile =
    extra:
    let
      system = inputs.nixpkgs.lib.nixosSystem {
        modules = [
          inputs.nixpkgs.nixosModules.readOnlyPkgs
          {
            nixpkgs.pkgs = pkgs;
            system.stateVersion = "26.05";
            fileSystems."/" = {
              device = "none";
              fsType = "tmpfs";
            };
          }
          extra
        ];
      };
      profile = activate.nixos system;
      scripts = lib.listToAttrs (
        map (p: lib.nameValuePair p.destination p.text) (lib.filter (p: p ? destination) profile.paths)
      );
      activateScript = scripts."/deploy-rs-activate";
      has = lib.flip lib.hasInfix activateScript;
    in
    {
      hasToplevel = lib.elem system.config.system.build.toplevel.outPath (
        map (p: p.outPath) profile.paths
      );
      scripts = lib.attrNames scripts;
      activateRs = scripts."/activate-rs";
      modes = {
        dryActivate = has "$PROFILE/bin/switch-to-configuration dry-activate";
        boot = has "$PROFILE/bin/switch-to-configuration boot";
        test = has "$PROFILE/bin/switch-to-configuration test";
        switch = has "$PROFILE/bin/switch-to-configuration switch";
        cdTmp = has "cd /tmp";
      };
      loaderConfFix = has "sed -i '/^default /d' /efi/loader/loader.conf";
    };

  nixosExpected = loaderConfFix: {
    hasToplevel = true;
    scripts = [
      "/activate-rs"
      "/deploy-rs-activate"
    ];
    activateRs = ''
      #!${pkgs.runtimeShell}
      exec ${pkgs.deploy-rs}/bin/activate "$@"
    '';
    modes = {
      dryActivate = true;
      boot = true;
      test = true;
      switch = true;
      cdTmp = true;
    };
    inherit loaderConfFix;
  };

  cases = {
    nixos-systemd-boot = {
      actual = nixosProfile {
        boot.loader.systemd-boot.enable = true;
        boot.loader.efi.efiSysMountPoint = "/efi";
      };
      expected = nixosExpected true;
    };
    nixos-grub = {
      actual = nixosProfile { boot.loader.grub.devices = [ "/dev/vda" ]; };
      expected = nixosExpected false;
    };
  };

  failures = lib.filterAttrs (_: c: c.actual != c.expected) cases;
in
assert lib.assertMsg (failures == { }) ''
  deploy-rs-activate: unexpected evaluation result
  ${builtins.toJSON failures}
'';
pkgs.runCommand "deploy-rs-activate-check" { } ''
  set -euo pipefail
  for profile in ${printing} ${dispatching}; do
    test -x "$profile/deploy-rs-activate"
    test -x "$profile/activate-rs"
    test -f "$profile/share/base"
  done

  test "$(${dispatching}/deploy-rs-activate)" = switch
  test "$(DRY_ACTIVATE=1 ${dispatching}/deploy-rs-activate)" = dry-activate
  test "$(BOOT=1 ${dispatching}/deploy-rs-activate)" = boot
  test "$(TEST=1 ${dispatching}/deploy-rs-activate)" = test

  test "$(${printing}/deploy-rs-activate)" = switch
  for mode in DRY_ACTIVATE BOOT TEST; do
    script=$(env "$mode=1" ${printing}/deploy-rs-activate)
    grep -qx 'echo switch' "$script"
  done

  # deploy-rs runs `deploy-rs-activate` with PROFILE set to the profile link,
  # or to the closure itself on a dry-activate.
  sm() { PROFILE=${systemManager} "$@" ${systemManager}/deploy-rs-activate 2>&1; }
  test -x ${systemManager}/activate-rs
  test "$(sm env)" = activate
  for mode in dry-activate boot test; do
    case $mode in
      dry-activate) var=DRY_ACTIVATE ;;
      boot) var=BOOT ;;
      test) var=TEST ;;
    esac
    test "$(sm env "$var=1")" = "$(
      echo preActivationAssertions
      echo "system-manager has no $mode mode: only its pre-activation assertions ran, nothing was activated."
    )"
  done
  # A refusing assertion fails every mode, before the mode's note.
  for var in DRY_ACTIVATE BOOT TEST; do
    refusal=$(sm env FAKE_EXIT=1 "$var=1") && exit 1
    test "$refusal" = preActivationAssertions
  done
  refusal=$(sm env FAKE_EXIT=1) && exit 1
  test "$refusal" = activate

  # deploy-rs's own activate binary answers through the wrapper.
  ${dispatching}/activate-rs --help | grep -q activate

  touch $out
''
