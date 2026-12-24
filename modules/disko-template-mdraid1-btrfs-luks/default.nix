{ self, inputs, ... }:
{
  # Two disks mirrored by md RAID1, under one btrfs with the subvolumes of
  # disko-template-single-btrfs. Each disk holds what it boots from and a
  # LUKS partition; the two LUKS devices are the members of the md array
  # `root`. `swanLake.mdraid1.boot` chooses the boot:
  #
  #   "uefi" (the default), systemd-boot:
  #     disk0: 1G ESP on /boot  (partition label disk-disk0-ESP),
  #            LUKS `cryptroot0` (partition label disk-disk0-luks)
  #     disk1: 1G ESP on /boot1 (partition label disk-disk1-ESP),
  #            LUKS `cryptroot1` (partition label disk-disk1-luks)
  #   "bios", GRUB from a legacy BIOS:
  #     disk0: 1M BIOS boot partition (disk-disk0-bios),
  #            1G vfat on /boot (disk-disk0-boot),
  #            LUKS `cryptroot0` (disk-disk0-luks)
  #     disk1: the same as disk-disk1-bios, disk-disk1-boot on /boot1 and
  #            LUKS `cryptroot1` (disk-disk1-luks)
  #   md RAID1 /dev/md/root over /dev/mapper/cryptroot0 and cryptroot1, with
  #   a write-intent bitmap; btrfs on /dev/md/root.
  #
  # The LUKS devices share the passphrase and the JWE and are unlocked as
  # common's encrypted-root module describes: by the TPM 2.0 through clevis,
  # or by the passphrase typed over SSH in the initrd as a fallback.
  # systemd-cryptsetup keeps a typed passphrase in the kernel keyring for a
  # while and tries it on the devices still waiting, so one that opens them
  # all is typed once.
  #
  # A machine may add LUKS devices of its own on other disks, such as a data
  # pool's, to `swanLake.encryptedRoot.luksDevices`, formatted with the same
  # passphrase (`swanLake.encryptedRoot.installPassphraseFile`). The initrd
  # opens them with the root's, by the same JWE or typed passphrase, and they
  # are `nofail` too: the root waits for none of them, and a missing one only
  # stays closed.
  #
  # A machine imports this module and sets `disko.devices.disk.disk0.device`,
  # `disko.devices.disk.disk1.device` and
  # `swanLake.encryptedRoot.initrdSsh.authorizedKeys`; it adds the drivers of
  # its network cards to `boot.initrd.availableKernelModules`. In "uefi" mode
  # it enables systemd-boot; in "bios" mode the template enables GRUB, and
  # the devices must be stable names such as /dev/disk/by-id paths, as GRUB
  # is installed on them.
  #
  # "uefi": systemd-boot is installed on disk0's ESP. After every bootloader
  # install (`switch-to-configuration switch` or `boot`) the ESP on /boot is
  # copied to the one on /boot1, files that /boot no longer has removed, so
  # that disk1 boots the same entries, through the firmware's fallback
  # EFI/BOOT/BOOTX64.EFI as well. With `boot.loader.efi.canTouchEfiVariables`
  # the install also adds a UEFI boot entry "Linux Boot Manager (disk1)" for
  # systemd-boot on disk1's ESP when there is none, right after disk0's entry
  # in the boot order (or last); it never removes or reorders other entries.
  # When /boot1 is not mounted, the copy fails or the UEFI variables cannot be
  # read or written, the install warns and goes on; without /boot it fails.
  #
  # "bios": every bootloader install writes GRUB's menu, kernels and initrds
  # to both /boot and /boot1 (`boot.loader.grub.mirroredBoots`), each menu
  # finding its own filesystem, and then installs GRUB on each disk whose
  # boot filesystem is mounted, into its BIOS boot partition with that
  # filesystem as GRUB's directory: on a first install
  # (NIXOS_INSTALL_BOOTLOADER=1), and later only when the GRUB package or the
  # disk's device changed (recorded in grub/installed-on there). So the BIOS
  # boots either disk alone; put both in its boot order. A disk whose boot
  # filesystem is not mounted or whose device is missing is skipped with a
  # warning, as is a failed GRUB install on one; the install fails only when
  # neither disk has GRUB. What is written for a boot filesystem that is not
  # mounted lands in its empty mount point on the root, hidden once the disk
  # is back. To install GRUB on both again by hand:
  #   NIXOS_INSTALL_BOOTLOADER=1 install-grub-on-disks
  # GRUB's menu lets anyone at the console edit the kernel command line,
  # which "uefi" mode keeps systemd-boot's editor from: once clevis unlocks
  # unattended, adding init=/bin/sh there gives them a root shell.
  #
  # Either disk may be missing at boot. Both LUKS devices are `nofail` in the
  # initrd's crypttab, so the boot waits for neither. udev assembles the array
  # as its members appear and holds it back while one is missing; mdadm's
  # last-resort timer starts it degraded 30 seconds after the first member
  # appeared. The root's device waits without a timeout, for a passphrase
  # typed over SSH as late as it comes. /boot and /boot1 are `nofail` with a
  # 10 second device timeout. A member that appears only after the array
  # started degraded, such as a second passphrase typed more than 30 seconds
  # after the first, stays out of the array (mdadm's incremental assembly does
  # not add it to a running array) until it is added back, which resyncs what
  # the write-intent bitmap marks as changed since:
  #   mdadm /dev/md/root --re-add /dev/mapper/cryptroot1
  #
  # mdadm --monitor (mdmonitor.service) watches the array and logs each md
  # event to the journal, failures and degraded arrays at priority err:
  #   journalctl -t md-event
  # The array's state: cat /proc/mdstat, mdadm --detail /dev/md/root.
  #
  # To replace a dead disk, here disk1 (for disk0 swap the names), with one
  # at least as large:
  #   0. If the disk failed while the machine ran, its LUKS device is still
  #      open and in the array as faulty; take it out:
  #        mdadm /dev/md/root --fail /dev/mapper/cryptroot1 --remove /dev/mapper/cryptroot1
  #        cryptsetup close cryptroot1
  #   1. Copy the partition table of the surviving disk OTHER to it, give it
  #      its own GUIDs and labels, and make its ESP ("uefi"):
  #        sgdisk --replicate=/dev/NEW /dev/OTHER
  #        sgdisk --randomize-guids /dev/NEW
  #        sgdisk --change-name=1:disk-disk1-ESP --change-name=2:disk-disk1-luks /dev/NEW
  #        udevadm settle
  #        mkfs.vfat /dev/disk/by-partlabel/disk-disk1-ESP
  #      or its boot filesystem ("bios"):
  #        sgdisk --replicate=/dev/NEW /dev/OTHER
  #        sgdisk --randomize-guids /dev/NEW
  #        sgdisk --change-name=1:disk-disk1-bios --change-name=2:disk-disk1-boot --change-name=3:disk-disk1-luks /dev/NEW
  #        udevadm settle
  #        mkfs.vfat /dev/disk/by-partlabel/disk-disk1-boot
  #   2. Format its LUKS partition with the machine's passphrase, open it and
  #      add it to the array, which then rebuilds (see /proc/mdstat):
  #        cryptsetup luksFormat /dev/disk/by-partlabel/disk-disk1-luks
  #        cryptsetup open --allow-discards /dev/disk/by-partlabel/disk-disk1-luks cryptroot1
  #        mdadm /dev/md/root --add /dev/mapper/cryptroot1
  #   3. "uefi": mount its ESP (boot.mount for disk0) and reinstall the
  #      bootloader, which copies the ESP again (and, for disk0, puts
  #      systemd-boot back on it):
  #        systemctl start boot1.mount
  #        NIXOS_INSTALL_BOOTLOADER=1 /run/current-system/bin/switch-to-configuration boot
  #      "bios": set the machine's disko.devices.disk.disk1.device to the new
  #      disk's /dev/disk/by-id path, mount its boot filesystem (boot.mount
  #      for disk0) and deploy: the install writes the menu to it and puts
  #      GRUB on the new device.
  #        systemctl start boot1.mount
  #   The JWE stays valid, as the passphrase is the same. A UEFI boot entry
  #   left for the dead disk goes by hand (efibootmgr --bootnum NUM
  #   --delete-bootnum). The machine's disko.devices.disk.disk1.device names
  #   the new disk for any later formatting.
  flake.nixosModules.disko-template-mdraid1-btrfs-luks =
    {
      config,
      lib,
      pkgs,
      ...
    }:
    let
      bootMode = config.swanLake.mdraid1.boot;
      bios = bootMode == "bios";
      passwordFile = config.swanLake.encryptedRoot.installPassphraseFile;
      bootMountOptions = [
        "umask=0077"
        "nofail"
        "x-systemd.device-timeout=10s"
      ];
      bootFilesystem = mountpoint: {
        type = "filesystem";
        format = "vfat";
        inherit mountpoint;
        mountOptions = bootMountOptions;
      };
      bootPartitions =
        mountpoint:
        if bios then
          {
            bios = {
              size = "1M";
              type = "EF02";
            };
            boot = {
              size = "1G";
              content = bootFilesystem mountpoint;
            };
          }
        else
          {
            ESP = {
              size = "1G";
              type = "EF00";
              content = bootFilesystem mountpoint;
            };
          };
      disk = luksName: bootMountpoint: {
        type = "disk";
        content = {
          type = "gpt";
          partitions = bootPartitions bootMountpoint // {
            luks = {
              size = "100%";
              content = {
                type = "luks";
                name = luksName;
                inherit passwordFile;
                settings.allowDiscards = true;
                content = {
                  type = "mdraid";
                  name = "root";
                };
              };
            };
          };
        };
      };

      # mdadm --monitor runs it with the event, the md device and, for some
      # events, the member device.
      logMdEvent = pkgs.writeShellApplication {
        name = "log-md-event";
        runtimeInputs = [ pkgs.util-linux ];
        text = ''
          case "$1" in
            Fail | FailSpare | DegradedArray | DeviceDisappeared | SparesMissing) priority=err ;;
            *) priority=notice ;;
          esac
          logger --tag md-event --priority "daemon.$priority" -- "$*"
        '';
      };

      # "bios": run after GRUB's menus are written, see the comment above.
      grubTargets = [
        {
          path = "/boot";
          inherit (config.disko.devices.disk.disk0) device;
        }
        {
          path = "/boot1";
          inherit (config.disko.devices.disk.disk1) device;
        }
      ];
      installGrubOnDisks = pkgs.writeShellApplication {
        name = "install-grub-on-disks";
        runtimeInputs = [
          pkgs.coreutils
          pkgs.util-linux
        ];
        text = ''
          grub=${config.system.build.grub}
          installed=0
          if [ "$(findmnt -n -o MAJ:MIN /boot || true)" = "$(findmnt -n -o MAJ:MIN /boot1 || echo none)" ]; then
            echo "error: /boot and /boot1 are the same partition" >&2
            exit 1
          fi
          while read -r path device; do
            if ! mountpoint -q "$path"; then
              echo "warning: $path is not mounted: GRUB on $device is not updated" >&2
              continue
            fi
            if [ ! -b "$device" ]; then
              echo "warning: no disk $device: GRUB is not installed on it" >&2
              continue
            fi
            want="$grub $device"
            if [ "''${NIXOS_INSTALL_BOOTLOADER:-}" = 1 ] || [ "$(cat "$path/grub/installed-on" 2>/dev/null || true)" != "$want" ]; then
              echo "installing GRUB on $device for $path..." >&2
              if ! "$grub/bin/grub-install" --target=i386-pc --boot-directory="$path" "$device"; then
                echo "warning: installing GRUB on $device failed: it may not boot this generation" >&2
                continue
              fi
              printf '%s\n' "$want" >"$path/grub/installed-on"
              sync --file-system "$path"
            fi
            installed=$((installed + 1))
          done <<'EOF'
          ${lib.concatMapStrings (t: "${t.path} ${t.device}\n") grubTargets}EOF
          if [ "$installed" = 0 ]; then
            echo "error: GRUB is on neither disk" >&2
            exit 1
          fi
        '';
      };

      # "uefi": run after every bootloader install, see the comment above.
      copyEspToBoot1 = pkgs.writeShellApplication {
        name = "copy-esp-to-boot1";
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
          # Trouble with disk1 or the UEFI variables must not stop a deploy.
          give_up() {
            echo "warning: $1" >&2
            exit 0
          }
          if ! mountpoint -q /boot; then
            echo "error: /boot is not mounted" >&2
            exit 1
          fi
          mountpoint -q /boot1 || give_up "/boot1 is not mounted: the ESP on /boot is not copied to disk1"
          if [ "$(findmnt -n -o MAJ:MIN /boot)" = "$(findmnt -n -o MAJ:MIN /boot1)" ]; then
            echo "error: /boot and /boot1 are the same partition" >&2
            exit 1
          fi
          esp_partition=$(findmnt -n -o SOURCE /boot)
          copy_partition=$(findmnt -n -o SOURCE /boot1)
          rsync --recursive --times --modify-window=1 --checksum --delete /boot/ /boot1/ \
            || give_up "copying /boot to /boot1 failed: disk1 may not boot this generation"
          sync --file-system /boot1 || give_up "syncing /boot1 failed"
        ''
        + lib.optionalString config.boot.loader.efi.canTouchEfiVariables ''

          if ! mountpoint -q /sys/firmware/efi/efivars; then
            echo "No EFI variables (not booted with EFI): no UEFI boot entry for /boot1." >&2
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
          entries=$(efibootmgr --verbose) || give_up "efibootmgr cannot read the UEFI boot entries"
          copy_partuuid=$(partuuid "$copy_partition")
          [ -n "$copy_partuuid" ] || give_up "no PARTUUID for $copy_partition: no UEFI boot entry for /boot1"
          copy_entry=$(entry_for "$copy_partuuid")
          if [ -z "$copy_entry" ]; then
            partition_name=$(basename "$(realpath "$copy_partition")")
            disk_name=$(basename "$(dirname "$(realpath "/sys/class/block/$partition_name")")")
            efibootmgr --create-only \
              --disk "/dev/$disk_name" \
              --part "$(cat "/sys/class/block/$partition_name/partition")" \
              --label 'Linux Boot Manager (disk1)' \
              --loader '\EFI\systemd\systemd-bootx64.efi' >/dev/null \
              || give_up "efibootmgr cannot add a UEFI boot entry for /boot1"
            entries=$(efibootmgr --verbose) || give_up "efibootmgr cannot read the UEFI boot entries"
            copy_entry=$(entry_for "$copy_partuuid")
            [ -n "$copy_entry" ] || give_up "efibootmgr made no UEFI boot entry for /boot1"
          fi
          boot_order=$(sed -n 's/^BootOrder: *//p' <<<"$entries" | tr '[:lower:]' '[:upper:]')
          copy_entry=''${copy_entry^^}
          if [[ ",$boot_order," != *",$copy_entry,"* ]]; then
            esp_partuuid=$(partuuid "$esp_partition")
            esp_entry=""
            if [ -n "$esp_partuuid" ]; then
              esp_entry=$(entry_for "$esp_partuuid")
            fi
            new_order=$(
              tr , '\n' <<<"$boot_order" \
                | awk -v after="''${esp_entry^^}" -v entry="$copy_entry" '
                    $0 != "" { print }
                    after != "" && $0 == after { print entry; added = 1 }
                    END { if (!added) print entry }
                  ' \
                | paste -s -d ,
            )
            efibootmgr --bootorder "$new_order" >/dev/null \
              || give_up "efibootmgr cannot put the UEFI boot entry for /boot1 in the boot order"
          fi
        '';
      };
    in
    {
      key = "swan-lake-common.modules.nixos.disko-template-mdraid1-btrfs-luks";
      imports = [ self.nixosModules.encrypted-root ];

      options.swanLake.mdraid1.boot = lib.mkOption {
        type = lib.types.enum [
          "uefi"
          "bios"
        ];
        default = "uefi";
        description = ''
          How the machine boots: "uefi", systemd-boot on an ESP per disk,
          which the machine enables; or "bios", GRUB from a legacy BIOS, a
          BIOS boot partition and a boot filesystem per disk, which the
          template enables.
        '';
      };

      config = lib.mkMerge [
        {
          swanLake.encryptedRoot.luksDevices = [
            "cryptroot0"
            "cryptroot1"
          ];

          disko.devices.disk.disk0 = disk "cryptroot0" "/boot";
          disko.devices.disk.disk1 = disk "cryptroot1" "/boot1";

          disko.devices.mdadm.root = {
            type = "mdadm";
            level = 1;
            # mdadm --create asks whether to add one otherwise.
            extraArgs = [ "--bitmap=internal" ];
            content = {
              type = "btrfs";
              # The subvolumes of disko-template-single-btrfs.
              subvolumes = {
                "/root" = {
                  mountpoint = "/";
                  # The initrd's default device timeout would give up on the
                  # array while the passphrase is still being typed.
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
                "/var/lib/docker" = {
                  mountpoint = "/var/lib/docker";
                  mountOptions = [ "compress=zstd" ];
                };
              };
            };
          };

          boot.initrd.luks.devices = lib.genAttrs config.swanLake.encryptedRoot.luksDevices (_: {
            crypttabExtraOpts = [ "nofail" ];
          });

          boot.swraid.mdadmConf = "PROGRAM ${lib.getExe logMdEvent}";
        }

        (lib.mkIf (!bios) {
          assertions = [
            {
              assertion = config.boot.loader.systemd-boot.enable;
              message = "disko-template-mdraid1-btrfs-luks copies the ESP to /boot1 on systemd-boot installs only: enable boot.loader.systemd-boot";
            }
          ];

          boot.loader.systemd-boot.extraInstallCommands = lib.getExe copyEspToBoot1;
          # To copy the ESP again by hand.
          environment.systemPackages = [ copyEspToBoot1 ];
        })

        (lib.mkIf bios {
          assertions = [
            {
              assertion = !config.boot.loader.systemd-boot.enable;
              message = "disko-template-mdraid1-btrfs-luks boots with GRUB in swanLake.mdraid1.boot = \"bios\": disable boot.loader.systemd-boot";
            }
          ];

          boot.loader.grub = {
            enable = true;
            # disko names each disk with a BIOS boot partition here, which
            # would make one boot path of both.
            devices = lib.mkForce [ ];
            # The menus only: install-grub-on-disks installs GRUB itself.
            mirroredBoots = map (t: {
              inherit (t) path;
              devices = [ "nodev" ];
            }) grubTargets;
            extraInstallCommands = lib.getExe installGrubOnDisks;
          };
          environment.systemPackages = [ installGrubOnDisks ];
        })
      ];
    };

  perSystem =
    { pkgs, lib, ... }:
    let
      disk0Device = "/dev/disk/by-id/test-disk0";
      disk1Device = "/dev/disk/by-id/test-disk1";
      jwe = ../disko-template-single-btrfs-luks/_test.jwe;
      storeJwe = "${jwe}";
      evalWith =
        extraModules:
        (inputs.nixpkgs.lib.nixosSystem {
          modules = [
            inputs.nixpkgs.nixosModules.readOnlyPkgs
            self.nixosModules.disko-template-mdraid1-btrfs-luks
            {
              nixpkgs.pkgs = pkgs;
              system.stateVersion = "26.05";
              disko.devices.disk.disk0.device = disk0Device;
              disko.devices.disk.disk1.device = disk1Device;
              swanLake.encryptedRoot.initrdSsh.authorizedKeys = [ "ssh-ed25519 AAAA test" ];
              boot.loader.systemd-boot.enable = true;
            }
          ]
          ++ extraModules;
        }).config;

      storePathOf = name: "${builtins.storeDir}/[0-9a-z]{32}-${name}/bin/${name}";

      summarize = config: {
        fileSystems =
          lib.mapAttrs
            (_: fs: {
              inherit (fs) device fsType options;
            })
            (
              lib.filterAttrs (
                n: _:
                lib.elem n [
                  "/"
                  "/nix"
                  "/var/lib/docker"
                  "/boot"
                  "/boot1"
                ]
              ) config.fileSystems
            );
        mountpoints = lib.sort lib.lessThan (lib.attrNames config.fileSystems);
        luksDevices = lib.mapAttrs (_: d: {
          inherit (d)
            device
            allowDiscards
            keyFile
            crypttabExtraOpts
            ;
        }) config.boot.initrd.luks.devices;
        clevis = {
          inherit (config.boot.initrd.clevis) enable;
          devices = lib.mapAttrs (_: d: toString d.secretFile) config.boot.initrd.clevis.devices;
        };
        grubDevices = config.boot.loader.grub.devices;
        partitions = lib.mapAttrs (
          _: d:
          lib.mapAttrs (_: p: {
            inherit (p) size type label;
          }) d.content.partitions
        ) config.disko.devices.disk;
        mdMembers = lib.mapAttrs (
          _: d: d.content.partitions.luks.content.content.name
        ) config.disko.devices.disk;
        mdArray = {
          inherit (config.disko.devices.mdadm.root)
            level
            metadata
            extraArgs
            ;
          contentType = config.disko.devices.mdadm.root.content.type;
        };
        swraid = config.boot.swraid.enable;
        # The PROGRAM is a store path: matched, not compared.
        mdadmConf =
          builtins.match "PROGRAM ${storePathOf "log-md-event"}\n*" config.environment.etc."mdadm.conf".text
          != null;
        initrdMdadmConf =
          config.boot.initrd.systemd.contents."/etc/mdadm.conf".text
          == config.environment.etc."mdadm.conf".text;
        extraInstallCommands =
          builtins.match (storePathOf "copy-esp-to-boot1") config.boot.loader.systemd-boot.extraInstallCommands
          != null;
        passwordFiles = lib.mapAttrs (
          _: d: d.content.partitions.luks.content.passwordFile
        ) config.disko.devices.disk;
        bootEntryEditor = config.boot.loader.systemd-boot.editor;
      };

      expectedWith =
        clevis:
        let
          btrfs = "/dev/md/root";
          luks = name: partLabel: {
            device = "/dev/disk/by-partlabel/${partLabel}";
            allowDiscards = true;
            keyFile = if clevis then "/clevis-${name}/decrypted" else null;
            crypttabExtraOpts = [
              "nofail"
              "tries=0"
            ];
          };
          esp = partLabel: {
            device = "/dev/disk/by-partlabel/${partLabel}";
            fsType = "vfat";
            options = [
              "umask=0077"
              "nofail"
              "x-systemd.device-timeout=10s"
            ];
          };
          partitions = disk: {
            ESP = {
              size = "1G";
              type = "EF00";
              label = "disk-${disk}-ESP";
            };
            luks = {
              size = "100%";
              type = "8300";
              label = "disk-${disk}-luks";
            };
          };
        in
        {
          fileSystems = {
            "/" = {
              device = btrfs;
              fsType = "btrfs";
              options = [
                "x-initrd.mount"
                "compress=zstd"
                "x-systemd.device-timeout=0"
                "subvol=/root"
              ];
            };
            "/nix" = {
              device = btrfs;
              fsType = "btrfs";
              options = [
                "x-initrd.mount"
                "compress=zstd"
                "noatime"
                "subvol=/nix"
              ];
            };
            "/var/lib/docker" = {
              device = btrfs;
              fsType = "btrfs";
              options = [
                "compress=zstd"
                "subvol=/var/lib/docker"
              ];
            };
            "/boot" = esp "disk-disk0-ESP";
            "/boot1" = esp "disk-disk1-ESP";
          };
          mountpoints = [
            "/"
            "/boot"
            "/boot1"
            "/nix"
            "/var/lib/docker"
          ];
          luksDevices = {
            cryptroot0 = luks "cryptroot0" "disk-disk0-luks";
            cryptroot1 = luks "cryptroot1" "disk-disk1-luks";
          };
          clevis = {
            enable = clevis;
            devices = lib.optionalAttrs clevis {
              cryptroot0 = storeJwe;
              cryptroot1 = storeJwe;
            };
          };
          grubDevices = [ ];
          partitions = {
            disk0 = partitions "disk0";
            disk1 = partitions "disk1";
          };
          mdMembers = {
            disk0 = "root";
            disk1 = "root";
          };
          mdArray = {
            level = 1;
            metadata = "default";
            extraArgs = [ "--bitmap=internal" ];
            contentType = "btrfs";
          };
          swraid = true;
          mdadmConf = true;
          initrdMdadmConf = true;
          extraInstallCommands = true;
          passwordFiles = {
            disk0 = "/tmp/disk-main-luks.key";
            disk1 = "/tmp/disk-main-luks.key";
          };
          bootEntryEditor = false;
        };

      cases = {
        template-only = {
          actual = summarize (evalWith [ ]);
          expected = expectedWith false;
        };
        with-clevis = {
          actual = summarize (evalWith [ { swanLake.encryptedRoot.clevisSecretFile = jwe; } ]);
          expected = expectedWith true;
        };
        bios = {
          actual = summarizeBios (evalWith [ biosModule ]);
          expected = expectedBiosWith false;
        };
        bios-with-clevis = {
          actual = summarizeBios (evalWith [
            biosModule
            { swanLake.encryptedRoot.clevisSecretFile = jwe; }
          ]);
          expected = expectedBiosWith true;
        };
      };

      biosModule = {
        swanLake.mdraid1.boot = "bios";
        boot.loader.systemd-boot.enable = lib.mkForce false;
      };
      summarizeBios =
        config:
        summarize config
        // {
          grub = {
            inherit (config.boot.loader.grub) enable;
            mirroredBoots = map (b: { inherit (b) path devices; }) config.boot.loader.grub.mirroredBoots;
            extraInstallCommands =
              builtins.match (storePathOf "install-grub-on-disks") config.boot.loader.grub.extraInstallCommands
              != null;
          };
        };
      expectedBiosWith =
        clevis:
        let
          uefi = expectedWith clevis;
          boot = partLabel: uefi.fileSystems."/boot" // { device = "/dev/disk/by-partlabel/${partLabel}"; };
          partitions = disk: {
            bios = {
              size = "1M";
              type = "EF02";
              label = "disk-${disk}-bios";
            };
            boot = {
              size = "1G";
              type = "8300";
              label = "disk-${disk}-boot";
            };
            inherit (uefi.partitions.${disk}) luks;
          };
        in
        uefi
        // {
          fileSystems = uefi.fileSystems // {
            "/boot" = boot "disk-disk0-boot";
            "/boot1" = boot "disk-disk1-boot";
          };
          partitions = {
            disk0 = partitions "disk0";
            disk1 = partitions "disk1";
          };
          extraInstallCommands = false;
          grub = {
            enable = true;
            mirroredBoots = [
              {
                path = "/boot";
                devices = [ "nodev" ];
              }
              {
                path = "/boot1";
                devices = [ "nodev" ];
              }
            ];
            extraInstallCommands = true;
          };
        };
      biosConfig = evalWith [ biosModule ];
      biosFailedAssertions = failedAssertions biosConfig;
      biosWithSystemdBootRejected = lib.any (lib.hasInfix "disable boot.loader.systemd-boot") (
        failedAssertions (evalWith [ { swanLake.mdraid1.boot = "bios"; } ])
      );
      # A machine's own LUKS device beside the root's, as for a data pool.
      extraDevice =
        (evalWith [
          {
            swanLake.encryptedRoot.luksDevices = [ "cryptdata0" ];
            boot.initrd.luks.devices.cryptdata0.device = "/dev/disk/by-partlabel/disk-data0-luks";
          }
        ]).boot.initrd.luks.devices.cryptdata0.crypttabExtraOpts;

      failures = lib.filterAttrs (_: c: c.actual != c.expected) cases;
      failedAssertions = config: map (a: a.message) (lib.filter (a: !a.assertion) config.assertions);
      baseConfig = evalWith [ { boot.loader.efi.canTouchEfiVariables = true; } ];
      baseFailedAssertions = failedAssertions baseConfig;

      # The numbers of the boot entries for systemd-boot on disk0's and
      # disk1's ESP (empty for a disk that is missing).
      bootEntries = ''
        PATH=${lib.makeBinPath [ pkgs.efibootmgr ]}:$PATH
        entry_for() {
          partuuid=$(blkid -s PARTUUID -o value "/dev/disk/by-partlabel/disk-$1-ESP" || true)
          test -z "$partuuid" || efibootmgr --verbose | grep -i -F "$partuuid" \
            | grep -i -F 'systemd-bootx64.efi' | sed -n 's/^Boot\([0-9A-F]\{4\}\).*/\1/p'
        }
        entry0=$(entry_for disk0)
        entry1=$(entry_for disk1)
        test "$(echo "$entry1" | wc -w)" -le 1
      '';
      waitForMdEvent =
        priority: event:
        "timeout 60 sh -c 'until journalctl -b -t md-event -p ${priority} | grep -F \"${event}\"; do sleep 1; done'";
      withoutSystemdBootRejected = lib.any (lib.hasInfix "enable boot.loader.systemd-boot") (
        failedAssertions (evalWith [ { boot.loader.systemd-boot.enable = lib.mkForce false; } ])
      );
    in
    {
      ciMatrixSystems = [
        "test-disko-template-mdraid1-btrfs-luks"
        "heavy-disko-template-mdraid1-btrfs-luks-vm-test"
      ];
      tests.disko-template-mdraid1-btrfs-luks =
        assert lib.assertMsg (failures == { }) ''
          disko-template-mdraid1-btrfs-luks: unexpected evaluation result
          ${builtins.toJSON failures}
        '';
        assert lib.assertMsg (
          baseFailedAssertions == [ ]
        ) "disko-template-mdraid1-btrfs-luks: failing assertions: ${builtins.toJSON baseFailedAssertions}";
        assert lib.assertMsg (
          baseConfig.warnings == [ ]
        ) "disko-template-mdraid1-btrfs-luks: warnings: ${builtins.toJSON baseConfig.warnings}";
        assert lib.assertMsg withoutSystemdBootRejected
          "disko-template-mdraid1-btrfs-luks: a machine without systemd-boot is not rejected";
        assert lib.assertMsg (biosFailedAssertions == [ ] && biosConfig.warnings == [ ])
          "disko-template-mdraid1-btrfs-luks: bios: ${
            builtins.toJSON [
              biosFailedAssertions
              biosConfig.warnings
            ]
          }";
        assert lib.assertMsg biosWithSystemdBootRejected
          "disko-template-mdraid1-btrfs-luks: bios with systemd-boot is not rejected";
        assert lib.assertMsg (
          lib.sort lib.lessThan extraDevice == [
            "nofail"
            "tries=0"
          ]
        ) "disko-template-mdraid1-btrfs-luks: a machine's own LUKS device: ${builtins.toJSON extraDevice}";
        pkgs.writeText "disko-template-mdraid1-btrfs-luks-check.json" (
          builtins.toJSON (lib.mapAttrs (_: c: c.actual) cases)
        );

      # A heavy test (modules/ci-matrix.nix); run it with
      # `nix build -L .#legacyPackages.x86_64-linux.heavy.disko-template-mdraid1-btrfs-luks-vm-test`.
      heavy.disko-template-mdraid1-btrfs-luks-vm-test = import ../encrypted-root/_vm-test.nix {
        inherit pkgs inputs;
        name = "disko-template-mdraid1-btrfs-luks";
        module = self.nixosModules.disko-template-mdraid1-btrfs-luks;
        disks = [
          "disk0"
          "disk1"
        ];
        rootChecks = [
          "findmnt -n -o FSTYPE / | grep -Fx btrfs"
          "test \"$(findmnt -n -o SOURCE /)\" = \"$(realpath /dev/md/root)[/root]\""
          # The initial resync over, before any boot without a disk.
          "mdadm --wait /dev/md/root || true"
          "mdadm --detail /dev/md/root | grep -F 'Raid Level : raid1'"
          "mdadm --detail /dev/md/root | grep -F 'Active Devices : 2'"
          "mdadm --detail /dev/md/root | grep -F 'Intent Bitmap : Internal'"
          "mdadm --detail /dev/md/root | grep -E '^ *State : (clean|active) *$'"
          "findmnt /boot && findmnt /boot1"
          "systemctl is-active mdmonitor.service"
          "mdadm --monitor --scan --oneshot --test && ${waitForMdEvent "notice" "TestMessage /dev/md"}"
        ];
        installedModule.boot.loader.efi.canTouchEfiVariables = true;
        installChecks = [
          "diff -r /boot /boot1"
          # One entry for systemd-boot on each ESP, disk1's right after disk0's
          # in the boot order.
          ''
            set -e
            ${bootEntries}
            test -n "$entry0" && test -n "$entry1"
            efibootmgr | grep -F "Boot$entry1* Linux Boot Manager (disk1)"
            order=$(efibootmgr | sed -n 's/^BootOrder: //p')
            case ",$order," in *",$entry0,$entry1,"*) ;; *) echo "BootOrder $order" >&2; false ;; esac
          ''
        ];
        degradedChecks = [
          "test \"$(findmnt -n -o SOURCE /)\" = \"$(realpath /dev/md/root)[/root]\""
          "mdadm --detail /dev/md/root | grep -F 'Raid Level : raid1'"
          "mdadm --detail /dev/md/root | grep -E '^ *State : .*degraded'"
          "mdadm --detail /dev/md/root | grep -F 'Active Devices : 1'"
          (waitForMdEvent "err" "DegradedArray /dev/md")
          # The remaining disk's ESP only.
          "test \"$(mountpoint -q /boot && echo boot)$(mountpoint -q /boot1 && echo boot1)\" != bootboot1"
          "test -n \"$(mountpoint -q /boot && echo boot)$(mountpoint -q /boot1 && echo boot1)\""
          # The firmware started the boot entry for the remaining ESP.
          ''
            set -e
            ${bootEntries}
            current=$(efibootmgr | sed -n 's/^BootCurrent: //p')
            if mountpoint -q /boot1; then test "$current" = "$entry1"; else test "$current" = "$entry0"; fi
          ''
          # Without disk1, a bootloader install leaves /boot1 with a warning.
          "if mountpoint -q /boot; then copy-esp-to-boot1 2>&1 | grep -F 'warning: /boot1 is not mounted'; fi"
        ];
        # The returning member stays out of the running array until re-added.
        reattachChecks = [
          "udevadm settle"
          "test -z \"$(ls \"/sys/class/block/$(basename \"$(realpath \"$reattached\")\")/holders\")\""
          "mdadm --detail /dev/md/root | grep -F 'Active Devices : 1'"
          "mdadm /dev/md/root --re-add \"$reattached\""
          "mdadm --wait /dev/md/root || true"
          "mdadm --detail /dev/md/root | grep -F 'Active Devices : 2'"
          "mdadm --detail /dev/md/root | grep -E '^ *State : (clean|active) *$'"
        ];
      };
    };
}
