{ self, inputs, ... }:
{
  # The layout of disko-template-single-btrfs with the btrfs partition inside
  # LUKS (`cryptroot`, partition label `disk-main-luks`), unlocked as common's
  # encrypted-root module describes: by the TPM 2.0 through clevis, or by its
  # passphrase typed over SSH in the initrd as a fallback.
  # A machine imports this module and sets `disko.devices.disk.main.device`
  # and `swanLake.encryptedRoot.initrdSsh.authorizedKeys`; it adds the drivers
  # of its network cards to `boot.initrd.availableKernelModules`.
  flake.nixosModules.disko-template-single-btrfs-luks =
    { config, ... }:
    {
      key = "swan-lake-common.modules.nixos.disko-template-single-btrfs-luks";
      imports = [ self.nixosModules.encrypted-root ];

      swanLake.encryptedRoot.luksDevices = [ "cryptroot" ];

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
                name = "cryptroot";
                passwordFile = config.swanLake.encryptedRoot.installPassphraseFile;
                settings.allowDiscards = true;
                content = {
                  type = "btrfs";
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
    };

  perSystem =
    { pkgs, lib, ... }:
    let
      device = "/dev/disk/by-id/test-disk";
      authorizedKey = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIDPQXmEVMVLmeFRyafKMVWgPDkv8/uRBTwmcEDatZzMD test";
      jwe = ./_test.jwe;
      storeJwe = "${jwe}";
      clevisConfig = evalWith [ { swanLake.encryptedRoot.clevisSecretFile = jwe; } ];
      evalWith =
        extraModules:
        (inputs.nixpkgs.lib.nixosSystem {
          modules = [
            inputs.nixpkgs.nixosModules.readOnlyPkgs
            self.nixosModules.disko-template-single-btrfs-luks
            {
              nixpkgs.pkgs = pkgs;
              system.stateVersion = "26.05";
              disko.devices.disk.main.device = device;
              swanLake.encryptedRoot.initrdSsh.authorizedKeys = [ authorizedKey ];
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
        mountpoints = lib.sort lib.lessThan (lib.attrNames config.fileSystems);
        luksDevices = lib.mapAttrs (_: d: {
          inherit (d)
            device
            allowDiscards
            keyFile
            crypttabExtraOpts
            ;
        }) config.boot.initrd.luks.devices;
        grubDevices = config.boot.loader.grub.devices;
        diskDevice = config.disko.devices.disk.main.device;
        initrdNetworks = lib.mapAttrs (_: n: {
          inherit (n) matchConfig networkConfig dhcpV4Config;
        }) config.boot.initrd.systemd.network.networks;
        initrdSsh = {
          inherit (config.boot.initrd.network.ssh)
            enable
            port
            hostKeys
            authorizedKeys
            extraConfig
            ;
        };
        # Sources as strings: a path in the store would be a store path here.
        initrdSecrets = lib.mapAttrs (_: toString) config.boot.initrd.secrets;
        clevis = {
          inherit (config.boot.initrd.clevis) enable useTang;
          devices = lib.mapAttrs (_: d: toString d.secretFile) config.boot.initrd.clevis.devices;
        };
        bootEntryEditor = config.boot.loader.systemd-boot.editor;
        clevisInstalled = lib.elem config.boot.initrd.clevis.package config.environment.systemPackages;
        installPassphraseFile = config.disko.devices.disk.main.content.partitions.luks.content.passwordFile;
      };

      expectedWith =
        clevis:
        let
          btrfs = "/dev/mapper/cryptroot";
          hostKey = "/etc/secrets/initrd/ssh_host_ed25519_key";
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
          mountpoints = [
            "/"
            "/boot"
            "/nix"
            "/var/lib/docker"
          ];
          luksDevices.cryptroot = {
            device = "/dev/disk/by-partlabel/disk-main-luks";
            allowDiscards = true;
            keyFile = if clevis then "/clevis-cryptroot/decrypted" else null;
            crypttabExtraOpts = [ "tries=0" ];
          };
          grubDevices = [ device ];
          diskDevice = device;
          initrdNetworks."10-initrd-ethernet" = {
            matchConfig = {
              Type = "ether";
              Kind = "!*";
            };
            networkConfig.DHCP = "yes";
            dhcpV4Config.ClientIdentifier = "mac";
          };
          initrdSsh = {
            enable = true;
            port = 2222;
            hostKeys = [ hostKey ];
            authorizedKeys = [ authorizedKey ];
            extraConfig = "";
          };
          initrdSecrets = {
            ${hostKey} = hostKey;
          }
          // lib.optionalAttrs clevis { "/etc/clevis/cryptroot.jwe" = storeJwe; };
          clevis = {
            enable = clevis;
            useTang = false;
            devices = lib.optionalAttrs clevis { cryptroot = storeJwe; };
          };
          bootEntryEditor = false;
          clevisInstalled = true;
          installPassphraseFile = "/tmp/disk-main-luks.key";
        };

      cases = {
        template-only = {
          actual = summarize (evalWith [ ]);
          expected = expectedWith false;
        };
        # Consumers that already import disko themselves.
        with-direct-disko-import = {
          actual = summarize (evalWith [ inputs.disko.nixosModules.default ]);
          expected = expectedWith false;
        };
        with-clevis = {
          actual = summarize clevisConfig;
          expected = expectedWith true;
        };
        with-target-local-clevis = {
          actual = summarize (evalWith [
            { swanLake.encryptedRoot.clevisSecretFile = "/etc/secrets/initrd/cryptroot.jwe"; }
          ]);
          expected = lib.recursiveUpdate (expectedWith true) {
            initrdSecrets."/etc/clevis/cryptroot.jwe" = "/etc/secrets/initrd/cryptroot.jwe";
            clevis.devices.cryptroot = "/etc/secrets/initrd/cryptroot.jwe";
          };
        };
        # The source follows a moved key unless set itself.
        with-host-key =
          let
            expected = expectedWith false;
            hostKey = "/etc/secrets/initrd/custom_host_key";
          in
          {
            actual = summarize (evalWith [ { swanLake.encryptedRoot.initrdSsh.hostKey = hostKey; } ]);
            expected = expected // {
              initrdSsh = expected.initrdSsh // {
                hostKeys = [ hostKey ];
              };
              initrdSecrets.${hostKey} = hostKey;
            };
          };
        # The key read from elsewhere on the machine, at its usual place inside
        # the initrd.
        with-host-key-source = {
          actual = summarize (evalWith [
            { swanLake.encryptedRoot.initrdSsh.hostKeySource = "/run/secrets/initrd-ssh-host-ed25519"; }
          ]);
          expected = lib.recursiveUpdate (expectedWith false) {
            initrdSecrets."/etc/secrets/initrd/ssh_host_ed25519_key" = "/run/secrets/initrd-ssh-host-ed25519";
          };
        };
        # The certificate beside the host key in the initrd image, and
        # HostCertificate added to the initrd sshd's configuration.
        with-host-certificate = {
          actual = summarize certConfig // {
            addedContents = lib.attrNames (
              removeAttrs (initrdContents certConfig) (lib.attrNames (initrdContents (evalWith [ ])))
            );
            certificateSource = toString (initrdContents certConfig).${certPath}.source;
            sshdConfig = sshdConfig certConfig;
          };
          expected = lib.recursiveUpdate (expectedWith false) {
            initrdSsh.extraConfig = "HostCertificate ${certPath}";
            addedContents = [ certPath ];
            certificateSource = toString hostCertificate;
            # The last line of the generated sshd_config is extraConfig's.
            sshdConfig = lib.removeSuffix "\n" (sshdConfig (evalWith [ ])) + "HostCertificate ${certPath}\n";
          };
        };
        # The machine's own units replace the DHCP on every port.
        with-own-initrd-networks = {
          actual = summarize (evalWith [
            {
              swanLake.encryptedRoot.initrdDhcpOnAllEthernet = false;
              boot.initrd.systemd.network.networks."10-lan0" = ownInitrdNetwork;
            }
          ]);
          expected = (expectedWith false) // {
            initrdNetworks."10-lan0" = ownInitrdNetwork;
          };
        };
      };
      initrdContents = config: config.boot.initrd.systemd.contents;
      sshdConfig = config: (initrdContents config)."/etc/ssh/sshd_config".text;
      hostCertificate = ../encrypted-root/_test-initrd-host-cert.pub;
      certConfig = evalWith [ { swanLake.encryptedRoot.initrdSsh.hostCertificate = hostCertificate; } ];
      certPath = "/etc/secrets/initrd/ssh_host_ed25519_key-cert.pub";

      ownInitrdNetwork = {
        matchConfig.Name = "lan0";
        networkConfig = { };
        dhcpV4Config = { };
      };

      failures = lib.filterAttrs (_: c: c.actual != c.expected) cases;

      failedAssertions = config: map (a: a.message) (lib.filter (a: !a.assertion) config.assertions);
      baseFailedAssertions = failedAssertions (evalWith [ ]);
      # A host key in the store would be world-readable there.
      storeHostKeyRejected = lib.any (lib.hasInfix "initrdSsh.hostKey must be") (
        failedAssertions (evalWith [
          { swanLake.encryptedRoot.initrdSsh.hostKey = "${pkgs.writeText "key" ""}"; }
        ])
      );
      hostKeySourceRejected =
        source:
        lib.any (lib.hasInfix "initrdSsh.hostKeySource must be") (
          failedAssertions (evalWith [ { swanLake.encryptedRoot.initrdSsh.hostKeySource = source; } ])
        );
      hostCertificateRejected =
        certificate:
        lib.any (lib.hasInfix "initrdSsh.hostCertificate must be") (
          failedAssertions (evalWith [ { swanLake.encryptedRoot.initrdSsh.hostCertificate = certificate; } ])
        );
      # Neither the DHCP on every port nor units of the machine's own.
      noInitrdNetworkRejected = lib.any (lib.hasInfix "initrdDhcpOnAllEthernet is off") (
        failedAssertions (evalWith [ { swanLake.encryptedRoot.initrdDhcpOnAllEthernet = false; } ])
      );
    in
    {
      ciMatrixSystems = [
        "test-disko-template-single-btrfs-luks"
        "heavy-disko-template-single-btrfs-luks-vm-test"
      ];
      tests.disko-template-single-btrfs-luks =
        assert lib.assertMsg (failures == { }) ''
          disko-template-single-btrfs-luks: unexpected evaluation result
          ${builtins.toJSON failures}
        '';
        assert lib.assertMsg (
          baseFailedAssertions == [ ]
        ) "disko-template-single-btrfs-luks: failing assertions: ${builtins.toJSON baseFailedAssertions}";
        assert lib.assertMsg storeHostKeyRejected
          "disko-template-single-btrfs-luks: a host key in the store is not rejected";
        assert lib.assertMsg (hostKeySourceRejected "${pkgs.writeText "key" ""}")
          "disko-template-single-btrfs-luks: a host key source in the store is not rejected";
        assert lib.assertMsg (hostKeySourceRejected "secrets/ssh_host_ed25519_key")
          "disko-template-single-btrfs-luks: a relative host key source is not rejected";
        assert lib.assertMsg (hostCertificateRejected "/etc/secrets/initrd/ssh_host_ed25519_key-cert.pub")
          "disko-template-single-btrfs-luks: a host certificate on the target is not rejected";
        assert lib.assertMsg (
          failedAssertions certConfig == [ ] && !hostCertificateRejected "${pkgs.writeText "cert" ""}"
        ) "disko-template-single-btrfs-luks: a host certificate in the flake or the store is rejected";
        assert lib.assertMsg noInitrdNetworkRejected
          "disko-template-single-btrfs-luks: an initrd without network units is not rejected";
        assert lib.assertMsg (builtins.hasContext
          clevisConfig.boot.initrd.secrets."/etc/clevis/cryptroot.jwe"
        ) "disko-template-single-btrfs-luks: the JWE must retain its store dependency";
        pkgs.writeText "disko-template-single-btrfs-luks-check.json" (
          builtins.toJSON (lib.mapAttrs (_: c: c.actual) cases)
        );

      # A heavy test (modules/ci-matrix.nix); run it with
      # `nix build -L .#legacyPackages.x86_64-linux.heavy.disko-template-single-btrfs-luks-vm-test`.
      heavy.disko-template-single-btrfs-luks-vm-test = import ../encrypted-root/_vm-test.nix {
        inherit pkgs inputs;
        name = "disko-template-single-btrfs-luks";
        module = self.nixosModules.disko-template-single-btrfs-luks;
        disks = [ "main" ];
        rootChecks = [ "findmnt -n -o SOURCE / | grep -F '/dev/mapper/cryptroot[/root]'" ];
      };
    };
}
