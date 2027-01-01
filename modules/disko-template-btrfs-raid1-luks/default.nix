{ self, inputs, ... }:
{
  # Two disks, each with an ESP and a LUKS partition, and one btrfs over both
  # LUKS devices with btrfs's own raid1 for data and metadata, so that a
  # scrub or a read repairs a block that fails its checksum from the other
  # copy:
  #
  #   disk0: 1G ESP on /boot  (partition label disk-disk0-ESP),
  #          LUKS `cryptroot0` (partition label disk-disk0-luks)
  #   disk1: 1G ESP on /boot1 (partition label disk-disk1-ESP),
  #          LUKS `cryptroot1` (partition label disk-disk1-luks)
  #   btrfs labelled `swanLake.btrfsRaid1.label` over both, mounted by the
  #   label, which both members carry; the subvolumes /root on /, /nix,
  #   /persist and /local (mounted in the initrd, for common's preservation
  #   module) and /var/lib/docker.
  #
  # A machine imports this module and sets `disko.devices.disk.disk0.device`,
  # `disko.devices.disk.disk1.device` and
  # `swanLake.encryptedRoot.initrdSsh.authorizedKeys`; it enables systemd-boot
  # or common's secure-boot, and adds its network cards' drivers to
  # `boot.initrd.availableKernelModules`. The LUKS devices share the
  # passphrase and are unlocked as common's encrypted-root module describes;
  # both are `nofail`.
  #
  # After every bootloader install the ESP on /boot is copied to /boot1, with
  # a UEFI boot entry for it, as disko-template-mdraid1-btrfs-luks does (its
  # comment has the details), so that either disk boots alone.
  #
  # With `rootRollback.enable`, the initrd moves the subvolume /root to
  # /old_roots/<rotation time, UTC> at every boot, before mounting it, and
  # creates an empty one: `/` starts empty, and what is to be kept goes to
  # /persist or /local (common's preservation module). Old roots are deleted,
  # nested subvolumes included, `rootRollback.keepDays` after they were
  # rotated out. To look at an old root:
  #   mount -o subvolid=5 /dev/disk/by-label/LABEL /mnt; ls /mnt/old_roots
  #
  # Nothing mounts the btrfs degraded on its own: udev holds a btrfs back
  # until all its devices are there, and everything in the initrd that needs
  # it (the root, the other subvolumes of the initrd, the rollback) waits
  # without a timeout. So with a disk missing, or its passphrase not given,
  # the boot waits before the root, with the initrd's SSH up, and never
  # falls to emergency mode. Mounting degraded is the operator's call, in
  # that SSH session, once the remaining disk is unlocked:
  #   btrfs-boot-degraded
  # adds `degraded` to those mounts (runtime drop-ins, until the next boot),
  # tells udev that the filesystem is ready after all, and the boot goes on,
  # rollback included. Then replace the missing disk (below) soon: while
  # degraded, new writes have a single copy.
  #
  # The state of the filesystem and its error counters:
  #   btrfs filesystem show /
  #   btrfs device stats /
  # A monthly scrub reads everything and repairs a bad copy from the good one
  # (`btrfs scrub status /`).
  #
  # To replace a disk, here disk1 (for disk0 swap the names), with one at
  # least as large:
  #   1. Give it the layout of the surviving disk OTHER, with its own GUIDs
  #      and labels, and an empty ESP:
  #        sgdisk --replicate=/dev/NEW /dev/OTHER
  #        sgdisk --randomize-guids /dev/NEW
  #        sgdisk --change-name=1:disk-disk1-ESP --change-name=2:disk-disk1-luks /dev/NEW
  #        udevadm settle
  #        mkfs.vfat /dev/disk/by-partlabel/disk-disk1-ESP
  #   2. Format its LUKS partition with the machine's passphrase and open it:
  #        cryptsetup luksFormat /dev/disk/by-partlabel/disk-disk1-luks
  #        cryptsetup open --allow-discards /dev/disk/by-partlabel/disk-disk1-luks cryptroot1
  #   3. Replace the old device by it, DEVID being the old one's in `btrfs
  #      filesystem show /` (marked missing when it is gone), then turn
  #      what was written with a single copy while degraded back to raid1:
  #        btrfs replace start -B DEVID /dev/mapper/cryptroot1 /
  #        btrfs balance start -dconvert=raid1,soft -mconvert=raid1,soft /
  #   4. Mount its ESP and reinstall the bootloader, which copies the ESP to it
  #      (for disk0, start boot.mount instead: the install puts the bootloader back):
  #        systemctl start boot1.mount
  #        NIXOS_INSTALL_BOOTLOADER=1 /run/current-system/bin/switch-to-configuration boot
  #   A clevis JWE (encrypted-root) stays valid: the passphrase is unchanged. Set the machine's
  #   disko.devices.disk.disk1.device to the new disk for any later
  #   formatting, and delete a UEFI boot entry left for the old one
  #   (efibootmgr --bootnum NUM --delete-bootnum).
  flake.nixosModules.disko-template-btrfs-raid1-luks =
    {
      config,
      lib,
      pkgs,
      utils,
      ...
    }:
    let
      cfg = config.swanLake.btrfsRaid1;
      passwordFile = config.swanLake.encryptedRoot.installPassphraseFile;
      device = "/dev/disk/by-label/${cfg.label}";
      deviceUnit = "${utils.escapeSystemdPath device}.device";

      # The initrd's default device timeout would give up on the filesystem
      # while a passphrase is still being typed, and would end a degraded
      # boot in emergency mode.
      subvolume = mountpoint: options: {
        inherit mountpoint;
        mountOptions = [
          "compress=zstd"
          "x-systemd.device-timeout=0"
        ]
        ++ options;
      };
      btrfs = {
        type = "btrfs";
        extraArgs = [
          "--label"
          cfg.label
          "--data"
          "raid1"
          "--metadata"
          "raid1"
          "/dev/mapper/cryptroot0"
        ];
        subvolumes = {
          "/root" = subvolume "/" [ ];
          "/nix" = subvolume "/nix" [ "noatime" ];
          "/persist" = subvolume "/persist" [ ];
          "/local" = subvolume "/local" [ ];
          "/var/lib/docker" = subvolume "/var/lib/docker" [ ];
        };
      };
      mountpoints = lib.mapAttrsToList (_: s: s.mountpoint) btrfs.subvolumes;

      disk = luksName: bootMountpoint: isLast: {
        type = "disk";
        content = {
          type = "gpt";
          partitions = {
            ESP = {
              size = "1G";
              type = "EF00";
              content = {
                type = "filesystem";
                format = "vfat";
                mountpoint = bootMountpoint;
                # The boot waits for no ESP; one whose disk is not there
                # within systemd's default device timeout stays unmounted.
                mountOptions = [
                  "umask=0077"
                  "nofail"
                ];
              };
            };
            luks = {
              size = "100%";
              content = {
                type = "luks";
                name = luksName;
                inherit passwordFile;
                settings.allowDiscards = true;
              }
              # disko formats disk0 first; mkfs.btrfs needs both LUKS devices
              # open.
              // lib.optionalAttrs isLast { content = btrfs; };
            };
          };
        };
      };

      # The initrd's mounts of the btrfs, as units.
      initrdMountUnits = lib.mapAttrsToList (
        _: fs: "${utils.escapeSystemdPath (lib.removeSuffix "/" "/sysroot${fs.mountPoint}")}.mount"
      ) (lib.filterAttrs (_: fs: fs.device == device && utils.fsNeededForBoot fs) config.fileSystems);

      degradedFlag = "/run/btrfs-boot-degraded/${cfg.label}";

      # Run over the initrd's SSH, see the comment above.
      bootDegraded = pkgs.writeShellScriptBin "btrfs-boot-degraded" ''
        set -eu
        if [ ! -e /etc/initrd-release ]; then
          echo "btrfs-boot-degraded: only in the initrd" >&2
          exit 1
        fi
        if [ ! -e ${device} ]; then
          echo "btrfs-boot-degraded: no device of the btrfs ${cfg.label} is open: unlock the remaining disk first (systemd-tty-ask-password-agent --query)" >&2
          exit 1
        fi
        mkdir -p "$(dirname ${degradedFlag})"
        touch ${degradedFlag}
        # The drop-ins first: once udev calls the filesystem ready, the mounts
        # start, and without `degraded` they fail.
        for unit in ${lib.escapeShellArgs initrdMountUnits}; do
          options=$(systemctl show --property=Options --value "$unit")
          case ",$options," in
            *,degraded,*) continue ;;
          esac
          mkdir -p "/run/systemd/system/$unit.d"
          printf '[Mount]\nOptions=%s,degraded\n' "$options" >"/run/systemd/system/$unit.d/degraded.conf"
        done
        systemctl daemon-reload
        mkdir -p /run/udev/rules.d
        echo 'SUBSYSTEM=="block", ENV{ID_FS_TYPE}=="btrfs", ENV{ID_FS_LABEL}=="${cfg.label}", ENV{SYSTEMD_READY}="1"' \
          >/run/udev/rules.d/99-btrfs-boot-degraded.rules
        udevadm control --reload
        udevadm trigger --action=change --subsystem-match=block --property-match=ID_FS_LABEL=${cfg.label}
        echo "btrfs-boot-degraded: mounting ${cfg.label} degraded; the boot goes on"
      '';

      copyEspToBoot1 = import ../disko-template-mdraid1-btrfs-luks/_copy-esp-to-boot1.nix {
        inherit pkgs lib;
        inherit (config.boot.loader.efi) canTouchEfiVariables;
      };
    in
    {
      key = "swan-lake-common.modules.nixos.disko-template-btrfs-raid1-luks";
      imports = [
        self.nixosModules.encrypted-root
        self.nixosModules.secure-boot
      ];

      options.swanLake.btrfsRaid1 = {
        label = lib.mkOption {
          type = lib.types.strMatching "[A-Za-z0-9_-]+";
          default = "root-raid1";
          description = ''
            The btrfs label, by which the system mounts it: no other
            filesystem on the machine may have it. Changing it takes
            `btrfs filesystem label / NEW` before the deploy.
          '';
        };
        rootRollback = {
          enable = lib.mkEnableOption "an empty subvolume /root at every boot, the old one kept for a while";
          keepDays = lib.mkOption {
            type = lib.types.ints.positive;
            default = 30;
            description = "Days that an old root is kept after it was rotated out.";
          };
        };
      };

      config = lib.mkMerge [
        {
          assertions = [
            {
              assertion = config.boot.loader.systemd-boot.enable || config.swanLake.secureBoot.enable;
              message = "disko-template-btrfs-raid1-luks copies the ESP to /boot1 on systemd-boot or lanzaboote installs only: enable boot.loader.systemd-boot or swanLake.secureBoot";
            }
          ];

          swanLake.encryptedRoot.luksDevices = [
            "cryptroot0"
            "cryptroot1"
          ];
          disko.devices.disk.disk0 = disk "cryptroot0" "/boot" false;
          disko.devices.disk.disk1 = disk "cryptroot1" "/boot1" true;
          # disko would mount the one device it ran mkfs on.
          fileSystems =
            lib.genAttrs mountpoints (_: {
              device = lib.mkForce device;
            })
            // lib.genAttrs [ "/persist" "/local" ] (_: {
              device = lib.mkForce device;
              neededForBoot = true;
            });

          boot.initrd.luks.devices = lib.genAttrs config.swanLake.encryptedRoot.luksDevices (_: {
            crypttabExtraOpts = [ "nofail" ];
          });
          boot.initrd.systemd.extraBin.btrfs-boot-degraded = lib.getExe bootDegraded;

          services.btrfs.autoScrub = {
            enable = true;
            fileSystems = [ "/" ];
          };

          boot.loader.systemd-boot.extraInstallCommands = lib.getExe copyEspToBoot1;
          swanLake.secureBoot.extraInstallCommands = lib.getExe copyEspToBoot1;
          # To copy the ESP again by hand.
          environment.systemPackages = [ copyEspToBoot1 ];
        }

        (lib.mkIf cfg.rootRollback.enable {
          boot.initrd.systemd.services.btrfs-root-rollback = {
            description = "Empty subvolume /root, keeping the old one";
            wantedBy = [ "initrd.target" ];
            requires = [ deviceUnit ];
            after = [ deviceUnit ];
            before = [
              "sysroot.mount"
              "create-needed-for-boot-dirs.service"
            ];
            unitConfig.DefaultDependencies = false;
            serviceConfig.Type = "oneshot";
            path = [
              pkgs.btrfs-progs
              pkgs.coreutils
              pkgs.util-linux
            ];
            script = ''
              set -euo pipefail
              options=subvolid=5
              # Set by btrfs-boot-degraded.
              if [ -e ${degradedFlag} ]; then
                options=$options,degraded
              fi
              top=/run/btrfs-root-rollback
              mkdir -p "$top"
              mount -t btrfs -o "$options" ${device} "$top"
              trap 'umount "$top"' EXIT

              if [ -e "$top/root" ]; then
                mkdir -p "$top/old_roots"
                # Named by the time it is rotated out, which ages it: a
                # subvolume's own times are those of its last use.
                while
                  name=$(date -u +%Y-%m-%dT%H:%M:%SZ)
                  [ -e "$top/old_roots/$name" ]
                do
                  sleep 1
                done
                mv "$top/root" "$top/old_roots/$name"
                echo "Rotated the root out to /old_roots/$name"
              fi

              # A clock behind the names (a reset RTC) deletes nothing.
              now=$(date -u +%s)
              for old in "$top"/old_roots/*; do
                [ -d "$old" ] || continue
                rotated=$(date -u -d "$(basename "$old")" +%s 2>/dev/null) || continue
                if [ $((now - rotated)) -gt $((${toString cfg.rootRollback.keepDays} * 86400)) ]; then
                  echo "Deleting the old root $(basename "$old")"
                  btrfs subvolume delete --recursive "$old" || echo "Deleting $old failed" >&2
                fi
              done

              btrfs subvolume create "$top/root"
              # systemd-tmpfiles would create these as subvolumes, nested in
              # the root.
              mkdir -p "$top/root/var/lib/machines" "$top/root/var/lib/portables"
            '';
          };
        })
      ];
    };

  perSystem =
    { pkgs, lib, ... }:
    let
      evalWith =
        extraModules:
        (inputs.nixpkgs.lib.nixosSystem {
          modules = [
            inputs.nixpkgs.nixosModules.readOnlyPkgs
            self.nixosModules.disko-template-btrfs-raid1-luks
            {
              nixpkgs.pkgs = pkgs;
              system.stateVersion = "26.05";
              disko.devices.disk.disk0.device = "/dev/disk/by-id/test-disk0";
              disko.devices.disk.disk1.device = "/dev/disk/by-id/test-disk1";
              swanLake.encryptedRoot.initrdSsh.authorizedKeys = [ "ssh-ed25519 AAAA test" ];
              boot.loader.systemd-boot.enable = true;
              boot.loader.efi.canTouchEfiVariables = true;
            }
          ]
          ++ extraModules;
        }).config;
      failedAssertions = config: map (a: a.message) (lib.filter (a: !a.assertion) config.assertions);

      config = evalWith [ { swanLake.btrfsRaid1.rootRollback.enable = true; } ];
      withoutBootloader = failedAssertions (evalWith [
        { boot.loader.systemd-boot.enable = lib.mkForce false; }
      ]);
      btrfsOptions =
        extra:
        [
          "compress=zstd"
          "x-systemd.device-timeout=0"
        ]
        ++ extra;
      fs = options: neededForBoot: {
        device = "/dev/disk/by-label/root-raid1";
        fsType = "btrfs";
        options = lib.optional neededForBoot "x-initrd.mount" ++ options;
      };
      esp = partLabel: {
        device = "/dev/disk/by-partlabel/${partLabel}";
        fsType = "vfat";
        options = [
          "umask=0077"
          "nofail"
        ];
      };
      actual = {
        fileSystems = lib.mapAttrs (_: f: { inherit (f) device fsType options; }) config.fileSystems;
        luksDevices = lib.mapAttrs (_: d: {
          inherit (d) device allowDiscards;
          crypttabExtraOpts = lib.sort lib.lessThan d.crypttabExtraOpts;
        }) config.boot.initrd.luks.devices;
        btrfsArgs = config.disko.devices.disk.disk1.content.partitions.luks.content.content.extraArgs;
        btrfsOnDisk0 = config.disko.devices.disk.disk0.content.partitions.luks.content.content != null;
        rollback = lib.elem "sysroot.mount" config.boot.initrd.systemd.services.btrfs-root-rollback.before;
        helper = config.boot.initrd.systemd.extraBin ? btrfs-boot-degraded;
        scrub = config.services.btrfs.autoScrub.fileSystems;
      };
      expected = {
        fileSystems = {
          "/" = fs (btrfsOptions [ "subvol=/root" ]) true;
          "/nix" = fs (btrfsOptions [
            "noatime"
            "subvol=/nix"
          ]) true;
          "/persist" = fs (btrfsOptions [ "subvol=/persist" ]) true;
          "/local" = fs (btrfsOptions [ "subvol=/local" ]) true;
          "/var/lib/docker" = fs (btrfsOptions [ "subvol=/var/lib/docker" ]) false;
          "/boot" = esp "disk-disk0-ESP";
          "/boot1" = esp "disk-disk1-ESP";
        };
        luksDevices = lib.genAttrs [ "cryptroot0" "cryptroot1" ] (name: {
          device = "/dev/disk/by-partlabel/disk-disk${lib.removePrefix "cryptroot" name}-luks";
          allowDiscards = true;
          crypttabExtraOpts = [
            "nofail"
            "tries=0"
          ];
        });
        btrfsArgs = [
          "--label"
          "root-raid1"
          "--data"
          "raid1"
          "--metadata"
          "raid1"
          "/dev/mapper/cryptroot0"
        ];
        btrfsOnDisk0 = false;
        rollback = true;
        helper = true;
        scrub = [ "/" ];
      };
    in
    {
      ciMatrixSystems = [
        "test-disko-template-btrfs-raid1-luks"
        "heavy-disko-template-btrfs-raid1-luks-vm-test"
      ];
      tests.disko-template-btrfs-raid1-luks =
        assert lib.assertMsg (actual == expected) ''
          disko-template-btrfs-raid1-luks: unexpected evaluation result
          ${builtins.toJSON actual}
        '';
        assert lib.assertMsg (failedAssertions config == [ ] && config.warnings == [ ])
          "disko-template-btrfs-raid1-luks: ${
            builtins.toJSON [
              (failedAssertions config)
              config.warnings
            ]
          }";
        assert lib.assertMsg
          (lib.any (lib.hasInfix "enable boot.loader.systemd-boot or swanLake.secureBoot") withoutBootloader)
          "disko-template-btrfs-raid1-luks: a machine without a bootloader is not rejected";
        pkgs.writeText "disko-template-btrfs-raid1-luks-check.json" (builtins.toJSON actual);

      # A heavy test (modules/ci-matrix.nix); run it with
      # `nix build -L .#legacyPackages.x86_64-linux.heavy.disko-template-btrfs-raid1-luks-vm-test`.
      heavy.disko-template-btrfs-raid1-luks-vm-test = import ./_vm-test.nix {
        inherit pkgs inputs self;
      };
    };
}
