{ self, inputs, ... }:
{
  # Four or more disks, each with an ESP and a LUKS partition, and one btrfs
  # over all the LUKS devices with btrfs's own raid10 for data and metadata:
  #
  #   diskN (N from 0): 1G ESP (partition label disk-diskN-ESP) on /boot for
  #                     disk0 and on /bootN for the others,
  #                     LUKS `cryptrootN` (partition label disk-diskN-luks)
  #   btrfs labelled `swanLake.btrfsRaid10.label` over /dev/mapper/cryptroot*,
  #   the subvolumes /root on / and /nix on /nix, both mounted in the initrd
  #   by the label, which every member carries, so that no one disk is
  #   needed to name the filesystem.
  #
  # The machine lists its disks in `swanLake.btrfsRaid10.devices`, stable
  # names such as /dev/disk/by-id paths, sets
  # `swanLake.encryptedRoot.initrdSsh.authorizedKeys`, enables systemd-boot
  # and adds its network cards' drivers to
  # `boot.initrd.availableKernelModules`.
  #
  # btrfs raid10 keeps two copies of every block on two different disks and
  # stripes over the pairs, but it picks the disks of each chunk itself, by
  # free space: which disks mirror each other is not fixed and cannot be
  # chosen, so disks of one model end up mirroring each other too. Any one
  # disk may fail; two may only by luck.
  #
  # The LUKS devices share the passphrase and are unlocked as common's
  # encrypted-root module describes, by the TPM through clevis or by the
  # passphrase typed over the initrd's SSH; systemd-cryptsetup keeps a typed
  # passphrase in the kernel keyring for a while and tries it on the devices
  # still waiting, so it is typed once. Each LUKS device is `nofail`.
  #
  # systemd-boot is installed on disk0's ESP. After every bootloader install
  # (`switch-to-configuration switch` or `boot`) the ESP on /boot is copied to
  # each other disk's ESP, files that /boot no longer has removed, so that any
  # disk boots the same entries, through the firmware's fallback
  # EFI/BOOT/BOOTX64.EFI as well. With `boot.loader.efi.canTouchEfiVariables`
  # the install also adds a UEFI boot entry "Linux Boot Manager (diskN)" for
  # each such ESP that has none, after the previous disk's entry in the boot
  # order; it never removes or reorders other entries. An ESP that is not
  # mounted, a failed copy or UEFI variables that cannot be read or written
  # only warn; without /boot the install fails. When disk0 is the one gone,
  # mount another disk's ESP on /boot and reinstall the bootloader:
  #   mount /dev/disk/by-partlabel/disk-disk1-ESP /boot
  #   NIXOS_INSTALL_BOOTLOADER=1 /run/current-system/bin/switch-to-configuration boot
  #
  # Nothing mounts the btrfs degraded on its own. udev holds a multi-device
  # btrfs back until all its devices are there, and the root waits for it
  # without a timeout, so a boot with a disk missing (or its passphrase not
  # given) stops before the root, with the initrd's SSH up. Mounting degraded
  # is the operator's call, in that SSH session, once the remaining disks are
  # unlocked: mount the subvolumes from any of their LUKS devices, then
  # tell udev, until the next boot, that the filesystem is ready after all
  # (LABEL is the label, root-raid10 by default):
  #   mkdir -p /sysroot
  #   mount -o degraded,subvol=/root /dev/mapper/cryptroot0 /sysroot
  #   mount -o degraded,subvol=/nix /dev/mapper/cryptroot0 /sysroot/nix
  #   mkdir -p /run/udev/rules.d
  #   echo 'ENV{ID_FS_LABEL}=="LABEL", ENV{SYSTEMD_READY}="1"' >/run/udev/rules.d/99-btrfs-degraded.rules
  #   udevadm control --reload
  #   udevadm trigger --action=change --subsystem-match=block
  # and the boot goes on. Mounting first matters: once udev calls the
  # filesystem ready, the initrd mounts it itself, not degraded, which fails.
  # Then replace the missing disk (below) soon: the filesystem has no
  # second copy of what was on it.
  #
  # The state of the filesystem and its error counters:
  #   btrfs filesystem show /
  #   btrfs device stats /
  # A monthly scrub reads everything and repairs a bad copy from the good one
  # (`btrfs scrub status /`).
  #
  # To replace a disk, here disk1 (another N renames the labels and the mount
  # point), with one at least as large:
  #   1. Give it the layout of a surviving disk OTHER, with its own GUIDs and
  #      labels, and an empty ESP:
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
  #      anything written with a single copy while degraded back to raid10:
  #        btrfs replace start -B DEVID /dev/mapper/cryptroot1 /
  #        btrfs balance start -dconvert=raid10,soft -mconvert=raid10,soft /
  #   4. Mount its ESP and reinstall the bootloader, which copies the ESP to it:
  #        systemctl start boot1.mount
  #        NIXOS_INSTALL_BOOTLOADER=1 /run/current-system/bin/switch-to-configuration boot
  #   Set the machine's `swanLake.btrfsRaid10.devices` to the new disk for any
  #   later formatting, and delete a UEFI boot entry left for the old one
  #   (efibootmgr --bootnum NUM --delete-bootnum).
  flake.nixosModules.disko-template-btrfs-raid10-luks =
    {
      config,
      lib,
      pkgs,
      ...
    }:
    let
      cfg = config.swanLake.btrfsRaid10;
      passwordFile = config.swanLake.encryptedRoot.installPassphraseFile;

      disks = lib.imap0 (i: device: {
        name = "disk${toString i}";
        luks = "cryptroot${toString i}";
        boot = if i == 0 then "/boot" else "/boot${toString i}";
        inherit device;
      }) cfg.devices;
      # disko formats the disks in the order of their names, and mkfs.btrfs
      # needs every other LUKS device open: the btrfs goes on the last one.
      lastName = lib.last (lib.sort lib.lessThan (map (d: d.name) disks));
      mirrors = lib.filter (d: d.boot != "/boot") disks;

      btrfs = {
        type = "btrfs";
        extraArgs = [
          "--label"
          cfg.label
          "--data"
          "raid10"
          "--metadata"
          "raid10"
        ]
        ++ map (d: "/dev/mapper/${d.luks}") (lib.filter (d: d.name != lastName) disks);
        subvolumes = {
          "/root" = {
            mountpoint = "/";
            # The initrd's default device timeout would give up on the
            # filesystem while the passphrase is still being typed.
            mountOptions = [
              "compress=zstd"
              "x-systemd.device-timeout=0"
            ];
          };
          "/nix" = {
            mountpoint = "/nix";
            mountOptions = [
              "compress=zstd"
              "noatime"
            ];
          };
        };
      };

      disk = d: {
        type = "disk";
        inherit (d) device;
        content = {
          type = "gpt";
          partitions = {
            ESP = {
              size = "1G";
              type = "EF00";
              content = {
                type = "filesystem";
                format = "vfat";
                mountpoint = d.boot;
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
                name = d.luks;
                inherit passwordFile;
                settings.allowDiscards = true;
              }
              // lib.optionalAttrs (d.name == lastName) { content = btrfs; };
            };
          };
        };
      };

      # Run after every bootloader install, see the comment above.
      copyEsp = pkgs.writeShellApplication {
        name = "copy-esp-to-mirrors";
        runtimeInputs = [
          pkgs.coreutils
          pkgs.util-linux
          pkgs.rsync
          pkgs.gnugrep
          pkgs.gnused
          pkgs.gawk
          pkgs.efibootmgr
        ];
        text = ''
          # Trouble with another disk or the UEFI variables must not stop a
          # deploy.
          warn() {
            echo "warning: $1" >&2
          }
          if ! mountpoint -q /boot; then
            echo "error: /boot is not mounted" >&2
            exit 1
          fi
          esp_dev=$(findmnt -n -o MAJ:MIN /boot)
          copied=()
          while read -r path disk; do
            if ! mountpoint -q "$path"; then
              warn "$path is not mounted: the ESP on /boot is not copied to $disk"
              continue
            fi
            if [ "$(findmnt -n -o MAJ:MIN "$path")" = "$esp_dev" ]; then
              echo "error: /boot and $path are the same partition" >&2
              exit 1
            fi
            if ! rsync --recursive --times --modify-window=1 --checksum --delete /boot/ "$path/"; then
              warn "copying /boot to $path failed: $disk may not boot this generation"
              continue
            fi
            if ! sync --file-system "$path"; then
              warn "syncing $path failed"
              continue
            fi
            copied+=("$path $disk")
          done <<'EOF'
          ${lib.concatMapStrings (d: "${d.boot} ${d.name}\n") mirrors}EOF
        ''
        + lib.optionalString config.boot.loader.efi.canTouchEfiVariables ''

          if ! mountpoint -q /sys/firmware/efi/efivars; then
            echo "No EFI variables (not booted with EFI): no UEFI boot entries for the other disks." >&2
            exit 0
          fi
          # The number of the boot entry for systemd-boot on the partition with
          # this PARTUUID, if any.
          entry_for() {
            grep -i -F -e "$1" <<<"$entries" \
              | grep -i -F -e 'systemd-bootx64.efi' \
              | sed -n 's/^Boot\([0-9A-Fa-f]\{4\}\).*/\1/p' \
              | head -n 1 || true
          }
          # From the partition table itself: lsblk reads udev's database,
          # which a first install inside nixos-enter (a fresh /run) lacks.
          partuuid() {
            blkid -p -s PART_ENTRY_UUID -o value "$1" || true
          }
          if ! entries=$(efibootmgr --verbose); then
            warn "efibootmgr cannot read the UEFI boot entries"
            exit 0
          fi
          previous=""
          esp_partuuid=$(partuuid "$(findmnt -n -o SOURCE /boot)")
          if [ -n "$esp_partuuid" ]; then
            previous=$(entry_for "$esp_partuuid")
          fi
          previous=''${previous^^}
          for copy in "''${copied[@]}"; do
            read -r path disk <<<"$copy"
            partition=$(findmnt -n -o SOURCE "$path")
            copy_partuuid=$(partuuid "$partition")
            if [ -z "$copy_partuuid" ]; then
              warn "no PARTUUID for $partition: no UEFI boot entry for $path"
              continue
            fi
            entry=$(entry_for "$copy_partuuid")
            if [ -z "$entry" ]; then
              partition_name=$(basename "$(realpath "$partition")")
              disk_name=$(basename "$(dirname "$(realpath "/sys/class/block/$partition_name")")")
              if ! efibootmgr --create-only \
                --disk "/dev/$disk_name" \
                --part "$(cat "/sys/class/block/$partition_name/partition")" \
                --label "Linux Boot Manager ($disk)" \
                --loader '\EFI\systemd\systemd-bootx64.efi' >/dev/null; then
                warn "efibootmgr cannot add a UEFI boot entry for $path"
                continue
              fi
              if ! entries=$(efibootmgr --verbose); then
                warn "efibootmgr cannot read the UEFI boot entries"
                exit 0
              fi
              entry=$(entry_for "$copy_partuuid")
              if [ -z "$entry" ]; then
                warn "efibootmgr made no UEFI boot entry for $path"
                continue
              fi
            fi
            entry=''${entry^^}
            boot_order=$(sed -n 's/^BootOrder: *//p' <<<"$entries" | tr '[:lower:]' '[:upper:]')
            if [[ ",$boot_order," != *",$entry,"* ]]; then
              new_order=$(
                tr , '\n' <<<"$boot_order" \
                  | awk -v after="$previous" -v entry="$entry" '
                      $0 != "" { print }
                      after != "" && $0 == after { print entry; added = 1 }
                      END { if (!added) print entry }
                    ' \
                  | paste -s -d ,
              )
              if ! efibootmgr --bootorder "$new_order" >/dev/null; then
                warn "efibootmgr cannot put the UEFI boot entry for $path in the boot order"
              elif ! entries=$(efibootmgr --verbose); then
                warn "efibootmgr cannot read the UEFI boot entries"
                exit 0
              fi
            fi
            previous=$entry
          done
        '';
      };
    in
    {
      key = "swan-lake-common.modules.nixos.disko-template-btrfs-raid10-luks";
      imports = [ self.nixosModules.encrypted-root ];

      options.swanLake.btrfsRaid10.label = lib.mkOption {
        type = lib.types.strMatching "[A-Za-z0-9_-]+";
        default = "root-raid10";
        description = ''
          The btrfs label, by which the system mounts it: no other
          filesystem on the machine may have it. Changing it takes
          `btrfs filesystem label / NEW` before the deploy.
        '';
      };

      options.swanLake.btrfsRaid10.devices = lib.mkOption {
        type = lib.types.listOf lib.types.str;
        example = [
          "/dev/disk/by-id/ata-DISK0"
          "/dev/disk/by-id/ata-DISK1"
          "/dev/disk/by-id/ata-DISK2"
          "/dev/disk/by-id/ata-DISK3"
        ];
        description = ''
          The disks, at least four, in order: the first is disk0, whose ESP is
          /boot. Formatting wipes them; booting finds the partitions by label.
        '';
      };

      config = {
        assertions = [
          {
            assertion = lib.length cfg.devices >= 4;
            message = "disko-template-btrfs-raid10-luks needs at least four disks in swanLake.btrfsRaid10.devices, has ${toString (lib.length cfg.devices)}";
          }
          {
            assertion = lib.allUnique cfg.devices;
            message = "swanLake.btrfsRaid10.devices names a disk twice";
          }
          {
            assertion = config.boot.loader.systemd-boot.enable;
            message = "disko-template-btrfs-raid10-luks copies the ESP to the other disks on systemd-boot installs only: enable boot.loader.systemd-boot";
          }
        ];

        swanLake.encryptedRoot.luksDevices = map (d: d.luks) disks;
        disko.devices.disk = lib.listToAttrs (map (d: lib.nameValuePair d.name (disk d)) disks);
        # disko would mount the one disk it ran mkfs on; mount by the label,
        # which every member carries.
        fileSystems = lib.genAttrs [ "/" "/nix" ] (_: {
          device = lib.mkForce "/dev/disk/by-label/${cfg.label}";
        });

        boot.initrd.luks.devices = lib.genAttrs config.swanLake.encryptedRoot.luksDevices (_: {
          crypttabExtraOpts = [ "nofail" ];
        });

        services.btrfs.autoScrub = {
          enable = true;
          fileSystems = [ "/" ];
        };

        boot.loader.systemd-boot.extraInstallCommands = lib.getExe copyEsp;
        # To copy the ESP again by hand.
        environment.systemPackages = [ copyEsp ];
      };
    };

  perSystem =
    { pkgs, lib, ... }:
    let
      devices = map (i: "/dev/disk/by-id/test-disk${toString i}") (lib.range 0 3);
      evalWith =
        extraModules:
        (inputs.nixpkgs.lib.nixosSystem {
          modules = [
            inputs.nixpkgs.nixosModules.readOnlyPkgs
            self.nixosModules.disko-template-btrfs-raid10-luks
            {
              nixpkgs.pkgs = pkgs;
              system.stateVersion = "26.05";
              swanLake.btrfsRaid10.devices = devices;
              swanLake.encryptedRoot.initrdSsh.authorizedKeys = [ "ssh-ed25519 AAAA test" ];
              boot.loader.systemd-boot.enable = true;
              boot.loader.efi.canTouchEfiVariables = true;
            }
          ]
          ++ extraModules;
        }).config;
      failedAssertions = config: map (a: a.message) (lib.filter (a: !a.assertion) config.assertions);

      config = evalWith [ ];
      names = map (i: "disk${toString i}") (lib.range 0 3);
      esp = partLabel: {
        device = "/dev/disk/by-partlabel/${partLabel}";
        fsType = "vfat";
        options = [
          "umask=0077"
          "nofail"
        ];
      };
      actual = {
        fileSystems = lib.mapAttrs (_: fs: { inherit (fs) device fsType options; }) (
          lib.filterAttrs (n: _: n != "/nix/store") config.fileSystems
        );
        luksDevices = lib.mapAttrs (_: d: {
          inherit (d) device allowDiscards crypttabExtraOpts;
        }) config.boot.initrd.luks.devices;
        devices = lib.mapAttrs (_: d: d.device) config.disko.devices.disk;
        btrfsOn = lib.attrNames (
          lib.filterAttrs (
            _: d: d.content.partitions.luks.content.content or null != null
          ) config.disko.devices.disk
        );
        btrfsArgs = config.disko.devices.disk.disk3.content.partitions.luks.content.content.extraArgs;
        scrub = config.services.btrfs.autoScrub.fileSystems;
        extraInstallCommands =
          builtins.match "${builtins.storeDir}/[0-9a-z]{32}-copy-esp-to-mirrors/bin/copy-esp-to-mirrors" config.boot.loader.systemd-boot.extraInstallCommands
          != null;
      };
      expected = {
        fileSystems = {
          "/" = {
            device = "/dev/disk/by-label/root-raid10";
            fsType = "btrfs";
            options = [
              "x-initrd.mount"
              "compress=zstd"
              "x-systemd.device-timeout=0"
              "subvol=/root"
            ];
          };
          "/nix" = {
            device = "/dev/disk/by-label/root-raid10";
            fsType = "btrfs";
            options = [
              "x-initrd.mount"
              "compress=zstd"
              "noatime"
              "subvol=/nix"
            ];
          };
          "/boot" = esp "disk-disk0-ESP";
          "/boot1" = esp "disk-disk1-ESP";
          "/boot2" = esp "disk-disk2-ESP";
          "/boot3" = esp "disk-disk3-ESP";
        };
        luksDevices = lib.listToAttrs (
          lib.imap0 (
            i: name:
            lib.nameValuePair "cryptroot${toString i}" {
              device = "/dev/disk/by-partlabel/disk-${name}-luks";
              allowDiscards = true;
              crypttabExtraOpts = [
                "nofail"
                "tries=0"
              ];
            }
          ) names
        );
        devices = lib.listToAttrs (lib.zipListsWith lib.nameValuePair names devices);
        btrfsOn = [ "disk3" ];
        btrfsArgs = [
          "--label"
          "root-raid10"
          "--data"
          "raid10"
          "--metadata"
          "raid10"
          "/dev/mapper/cryptroot0"
          "/dev/mapper/cryptroot1"
          "/dev/mapper/cryptroot2"
        ];
        scrub = [ "/" ];
        extraInstallCommands = true;
      };
      sorted = lib.mapAttrs (
        _: v:
        if v ? crypttabExtraOpts then
          v // { crypttabExtraOpts = lib.sort lib.lessThan v.crypttabExtraOpts; }
        else
          v
      );
      actualSorted = actual // {
        luksDevices = sorted actual.luksDevices;
      };
      threeDisks = failedAssertions (evalWith [
        { swanLake.btrfsRaid10.devices = lib.mkForce (lib.take 3 devices); }
      ]);
      withoutSystemdBoot = failedAssertions (evalWith [
        { boot.loader.systemd-boot.enable = lib.mkForce false; }
      ]);
    in
    {
      ciMatrixSystems = [
        "test-disko-template-btrfs-raid10-luks"
        "heavy-disko-template-btrfs-raid10-luks-vm-test"
      ];
      tests.disko-template-btrfs-raid10-luks =
        assert lib.assertMsg (actualSorted == expected) ''
          disko-template-btrfs-raid10-luks: unexpected evaluation result
          ${builtins.toJSON actualSorted}
        '';
        assert lib.assertMsg (failedAssertions config == [ ] && config.warnings == [ ])
          "disko-template-btrfs-raid10-luks: ${
            builtins.toJSON [
              (failedAssertions config)
              config.warnings
            ]
          }";
        assert lib.assertMsg (lib.any (lib.hasInfix "at least four disks") threeDisks)
          "disko-template-btrfs-raid10-luks: three disks are not rejected";
        assert lib.assertMsg (lib.any (lib.hasInfix "enable boot.loader.systemd-boot") withoutSystemdBoot)
          "disko-template-btrfs-raid10-luks: a machine without systemd-boot is not rejected";
        pkgs.writeText "disko-template-btrfs-raid10-luks-check.json" (builtins.toJSON actualSorted);

      # A heavy test (modules/ci-matrix.nix); run it with
      # `nix build -L .#legacyPackages.x86_64-linux.heavy.disko-template-btrfs-raid10-luks-vm-test`.
      # Each degraded boot mounts the root by hand over the initrd's SSH, as
      # the template's comment says.
      heavy.disko-template-btrfs-raid10-luks-vm-test = import ../encrypted-root/_vm-test.nix {
        inherit pkgs inputs;
        name = "disko-template-btrfs-raid10-luks";
        module = self.nixosModules.disko-template-btrfs-raid10-luks;
        disks = names;
        installedModule =
          let
            vmDisks = map (l: "/dev/vd${l}") [
              "b"
              "c"
              "d"
              "e"
            ];
          in
          {
            swanLake.btrfsRaid10.devices = vmDisks;
            # The test's disko disks get the same devices; disko's `device`
            # is a plain str, hence mkForce.
            disko.devices.disk = lib.listToAttrs (
              lib.zipListsWith (
                name: device: lib.nameValuePair name { device = lib.mkForce device; }
              ) names vmDisks
            );
            boot.loader.efi.canTouchEfiVariables = true;
          };
        rootChecks = [
          "findmnt -n -o FSTYPE / | grep -Fx btrfs"
          "btrfs filesystem show / | grep -F 'Total devices 4'"
          "btrfs filesystem df / | grep -F 'Data, RAID10'"
          "btrfs filesystem df / | grep -F 'Metadata, RAID10'"
          "findmnt /boot && findmnt /boot1 && findmnt /boot2 && findmnt /boot3"
          "findmnt -n -o OPTIONS / | grep -v degraded"
        ];
        installChecks = [
          "diff -r /boot /boot1 && diff -r /boot /boot2 && diff -r /boot /boot3"
          # One entry for systemd-boot on each ESP, in disk order.
          ''
            set -e
            PATH=${lib.makeBinPath [ pkgs.efibootmgr ]}:$PATH
            entry_for() {
              partuuid=$(blkid -s PARTUUID -o value "/dev/disk/by-partlabel/disk-$1-ESP")
              efibootmgr --verbose | grep -i -F "$partuuid" | grep -i -F 'systemd-bootx64.efi' \
                | sed -n 's/^Boot\([0-9A-F]\{4\}\).*/\1/p'
            }
            entries=""
            for disk in disk0 disk1 disk2 disk3; do
              entry=$(entry_for $disk)
              test "$(echo "$entry" | wc -w)" = 1
              entries="$entries,$entry"
            done
            efibootmgr | grep -F "Linux Boot Manager (disk3)"
            order=$(efibootmgr | sed -n 's/^BootOrder: //p')
            case ",$order," in *"$entries,"*) ;; *) echo "BootOrder $order, entries $entries" >&2; false ;; esac
          ''
        ];
        degradedInitrdCommands = [
          "set -e; for d in /dev/mapper/cryptroot*; do test -b $d && dev=$d; done; mkdir -p /sysroot; mount -o degraded,subvol=/root $dev /sysroot; mount -o degraded,subvol=/nix $dev /sysroot/nix"
          "set -e; mkdir -p /run/udev/rules.d; echo 'ENV{ID_FS_LABEL}==\"root-raid10\", ENV{SYSTEMD_READY}=\"1\"' >/run/udev/rules.d/99-btrfs-degraded.rules; udevadm control --reload; udevadm trigger --action=change --subsystem-match=block"
        ];
        degradedChecks = [
          "findmnt -n -o OPTIONS / | grep -F degraded"
          "btrfs filesystem show / | grep -i missing"
          "systemctl is-system-running --wait | grep -E 'running|degraded'"
          # Without its ESP, a bootloader install leaves the missing disk
          # with a warning.
          "if mountpoint -q /boot; then copy-esp-to-mirrors 2>&1 | grep -F 'is not mounted: the ESP on /boot is not copied to'; fi"
        ];
      };
    };
}
