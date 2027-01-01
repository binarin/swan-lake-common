{ inputs, ... }:
{
  # UEFI Secure Boot with the machine's own keys, through lanzaboote, in place
  # of the systemd-boot module: every bootloader install signs systemd-boot
  # and one unified kernel image per generation with the db key of
  # `pkiBundle` (sbctl's layout: keys/{PK,KEK,db}/{PK,KEK,db}.{key,pem} and
  # GUID). The keys must be there before the first install, so that the first
  # boot is already signed; a machine typically decrypts them from sops there
  # before the bootloader install (swan-lake's initrd-sops).
  #
  # Enrolment is systemd-boot's, from setup mode: once the system runs,
  # prepare-sb-auto-enroll.service writes the keys as signed EFI variables to
  # /boot/loader/keys/auto, with Microsoft's keys kept (option ROMs of GPUs
  # and firmware updates are signed by them), and the next boot enrolls them,
  # if the firmware is in setup mode, and reboots with Secure Boot on. To put
  # the firmware in setup mode, clear its keys in its setup ("Reset to Setup
  # Mode", "Clear Secure Boot keys"). The state:
  #   bootctl status   (Secure Boot: enabled (user))
  #   sbctl status
  #
  # lzbt appends `boot.initrd.secrets` (such as encrypted-root's initrd SSH
  # host key and clevis JWE) to the initrd before hashing it into the signed
  # image, but installs a generation only once: a changed secret reaches the
  # ESP with the next generation, or after deleting that generation's
  # EFI/Linux/nixos-generation-N-*.efi and reinstalling the bootloader.
  #
  # `extraInstallCommands` run after every install, as systemd-boot's do,
  # such as the two-disk templates' copy of the ESP to /boot1.
  flake.nixosModules.secure-boot =
    {
      config,
      lib,
      pkgs,
      ...
    }:
    let
      cfg = config.swanLake.secureBoot;
      lzbt = config.boot.lanzaboote;
      # lanzaboote's own install hook, rebuilt from its public installCommand
      # with the extra commands added: the hook itself is internal to it.
      hook = lib.getExe (
        pkgs.writeShellScriptBin "lzbt-install" ''
          set -e
          PATH=${config.systemd.package}/lib/systemd:$PATH
          ${lzbt.installCommand} ${
            lib.escapeShellArgs (
              [
                "--public-key=${toString lzbt.publicKeyFile}"
                "--private-key=${toString lzbt.privateKeyFile}"
              ]
              ++ lib.optional (
                lzbt ? protectedSystem && lzbt.protectedSystem != null
              ) "--protected-system=${lzbt.protectedSystem}"
              ++ [ config.boot.loader.efi.efiSysMountPoint ]
            )
          } /nix/var/nix/profiles/system-*-link
          ${cfg.extraInstallCommands}
        ''
      );
    in
    {
      key = "swan-lake-common.modules.nixos.secure-boot";
      imports = [ inputs.lanzaboote.nixosModules.lanzaboote ];

      options.swanLake.secureBoot = {
        enable = lib.mkEnableOption "Secure Boot with the machine's own keys, through lanzaboote";
        pkiBundle = lib.mkOption {
          type = lib.types.str;
          default = "/var/lib/sbctl";
          description = ''
            Directory with the Secure Boot keys in sbctl's layout
            (keys/{PK,KEK,db}/{PK,KEK,db}.{key,pem}, GUID). sbctl finds
            them here by default.
          '';
        };
        extraInstallCommands = lib.mkOption {
          type = lib.types.lines;
          default = "";
          description = "Shell commands run after every bootloader install.";
        };
      };

      config = lib.mkIf cfg.enable {
        assertions = [
          {
            assertion = !lzbt.measuredBoot.enable;
            message = "swanLake.secureBoot installs through its own hook, which leaves out lanzaboote's measured boot";
          }
        ];

        boot.loader.systemd-boot.enable = lib.mkForce false;
        boot.lanzaboote = {
          enable = true;
          inherit (cfg) pkiBundle;
          autoEnrollKeys.enable = true;
          # The ESP holds a kernel and initrd per distinct generation.
          configurationLimit = lib.mkDefault 10;
        };
        boot.loader.external.installHook = lib.mkForce hook;
        systemd.services.prepare-sb-auto-enroll = {
          # Its own install skips the extra commands: copy the key files too.
          postStart = cfg.extraInstallCommands;
          # Else it may write to the ESP's empty mount point, with a nofail
          # ESP not mounted yet.
          unitConfig.RequiresMountsFor = [ config.boot.loader.efi.efiSysMountPoint ];
        };

        environment.systemPackages = [ pkgs.sbctl ];
      };
    };
}
