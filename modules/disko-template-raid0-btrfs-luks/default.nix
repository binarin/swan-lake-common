{ self, inputs, ... }:
{
  # Two disks, each with its own LUKS device, and one btrfs across both:
  # data striped (raid0), metadata mirrored (raid1), with the subvolumes of
  # disko-template-single-btrfs. The capacity is the two disks together, and
  # losing either disk loses everything. The LUKS devices are unlocked as
  # common's encrypted-root module describes: by the TPM 2.0 through clevis,
  # or by the passphrase typed over SSH in the initrd as a fallback. They share
  # the passphrase and the JWE; over SSH the agent asks once for each.
  #
  #   disk main:   BIOS boot, 1G ESP on /boot, LUKS `cryptroot0`
  #                (partition label disk-main-luks)
  #   disk second: LUKS `cryptroot1` (partition label disk-second-luks)
  #
  # A machine imports this module and sets `disko.devices.disk.main.device`,
  # `disko.devices.disk.second.device` and
  # `swanLake.encryptedRoot.initrdSsh.authorizedKeys`; it adds the drivers of
  # its network cards to `boot.initrd.availableKernelModules`.
  #
  # disko formats the disks in the order of their names, and mkfs.btrfs on
  # `second` needs `cryptroot0` open already: hence `main` holds the empty
  # LUKS device and `second` the btrfs, and the names must keep that order.
  # The root is mounted as /dev/mapper/cryptroot1; udev's btrfs rule holds the
  # mount back until both devices are open.
  flake.nixosModules.disko-template-raid0-btrfs-luks =
    { config, ... }:
    let
      passwordFile = config.swanLake.encryptedRoot.installPassphraseFile;
    in
    {
      key = "swan-lake-common.modules.nixos.disko-template-raid0-btrfs-luks";
      imports = [ self.nixosModules.encrypted-root ];

      swanLake.encryptedRoot.luksDevices = [
        "cryptroot0"
        "cryptroot1"
      ];

      disko.devices.disk.main = {
        type = "disk";
        content = {
          type = "gpt";
          partitions = {
            boot = {
              size = "1M";
              type = "EF02";
            };
            ESP = {
              size = "1G";
              type = "EF00";
              content = {
                type = "filesystem";
                format = "vfat";
                mountpoint = "/boot";
                mountOptions = [ "umask=0077" ];
              };
            };
            luks = {
              size = "100%";
              content = {
                type = "luks";
                name = "cryptroot0";
                inherit passwordFile;
                settings.allowDiscards = true;
              };
            };
          };
        };
      };

      disko.devices.disk.second = {
        type = "disk";
        content = {
          type = "gpt";
          partitions.luks = {
            size = "100%";
            content = {
              type = "luks";
              name = "cryptroot1";
              inherit passwordFile;
              settings.allowDiscards = true;
              content = {
                type = "btrfs";
                extraArgs = [
                  "--data"
                  "raid0"
                  "--metadata"
                  "raid1"
                  "/dev/mapper/cryptroot0"
                ];
                # The subvolumes of disko-template-single-btrfs.
                subvolumes = {
                  "/root" = {
                    mountpoint = "/";
                    mountOptions = [ "compress=zstd" ];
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
          };
        };
      };
    };

  perSystem =
    { pkgs, lib, ... }:
    let
      mainDevice = "/dev/disk/by-id/test-disk-main";
      secondDevice = "/dev/disk/by-id/test-disk-second";
      jwe = ../disko-template-single-btrfs-luks/_test.jwe;
      storeJwe = "${jwe}";
      evalWith =
        extraModules:
        (inputs.nixpkgs.lib.nixosSystem {
          modules = [
            self.nixosModules.disko-template-raid0-btrfs-luks
            {
              nixpkgs.hostPlatform = pkgs.stdenv.hostPlatform.system;
              system.stateVersion = "26.05";
              disko.devices.disk.main.device = mainDevice;
              disko.devices.disk.second.device = secondDevice;
              swanLake.encryptedRoot.initrdSsh.authorizedKeys = [ "ssh-ed25519 AAAA test" ];
            }
          ]
          ++ extraModules;
        }).config;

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
                ]
              ) config.fileSystems
            );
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
        mkfsArgs = config.disko.devices.disk.second.content.partitions.luks.content.content.extraArgs;
        passwordFiles = map (d: d.content.partitions.luks.content.passwordFile) [
          config.disko.devices.disk.main
          config.disko.devices.disk.second
        ];
      };

      expectedWith =
        clevis:
        let
          btrfs = "/dev/mapper/cryptroot1";
          luks = name: partLabel: {
            device = "/dev/disk/by-partlabel/${partLabel}";
            allowDiscards = true;
            keyFile = if clevis then "/clevis-${name}/decrypted" else null;
            crypttabExtraOpts = [ "tries=0" ];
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
            "/boot" = {
              device = "/dev/disk/by-partlabel/disk-main-ESP";
              fsType = "vfat";
              options = [ "umask=0077" ];
            };
          };
          luksDevices = {
            cryptroot0 = luks "cryptroot0" "disk-main-luks";
            cryptroot1 = luks "cryptroot1" "disk-second-luks";
          };
          clevis = {
            enable = clevis;
            devices = lib.optionalAttrs clevis {
              cryptroot0 = storeJwe;
              cryptroot1 = storeJwe;
            };
          };
          mkfsArgs = [
            "--data"
            "raid0"
            "--metadata"
            "raid1"
            "/dev/mapper/cryptroot0"
          ];
          passwordFiles = [
            "/tmp/disk-main-luks.key"
            "/tmp/disk-main-luks.key"
          ];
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
      };

      failures = lib.filterAttrs (_: c: c.actual != c.expected) cases;
      failedAssertions = lib.filter (a: !a.assertion) (evalWith [ ]).assertions;
    in
    {
      checks.disko-template-raid0-btrfs-luks =
        assert lib.assertMsg (failures == { }) ''
          disko-template-raid0-btrfs-luks: unexpected evaluation result
          ${builtins.toJSON failures}
        '';
        assert lib.assertMsg (failedAssertions == [ ])
          "disko-template-raid0-btrfs-luks: failing assertions: ${builtins.toJSON (map (a: a.message) failedAssertions)}";
        pkgs.writeText "disko-template-raid0-btrfs-luks-check.json" (
          builtins.toJSON (lib.mapAttrs (_: c: c.actual) cases)
        );

      # Not a flake check (CI runners lack kvm); run it with
      # `nix build -L .#legacyPackages.x86_64-linux.disko-template-raid0-btrfs-luks-vm-test`.
      legacyPackages.disko-template-raid0-btrfs-luks-vm-test = import ../encrypted-root/_vm-test.nix {
        inherit pkgs inputs;
        name = "disko-template-raid0-btrfs-luks";
        module = self.nixosModules.disko-template-raid0-btrfs-luks;
        disks = [
          "main"
          "second"
        ];
        rootChecks = [
          "findmnt -n -o FSTYPE / | grep -Fx btrfs"
          "btrfs filesystem show / | grep -F 'Total devices 2'"
          "btrfs filesystem show / | grep -F /dev/mapper/cryptroot0"
          "btrfs filesystem show / | grep -F /dev/mapper/cryptroot1"
          "btrfs filesystem df / | grep -F 'Data, RAID0'"
          "btrfs filesystem df / | grep -F 'Metadata, RAID1'"
        ];
      };
    };
}
