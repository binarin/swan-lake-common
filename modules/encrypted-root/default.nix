{ inputs, ... }:
{
  # Unlocking the LUKS devices of an encrypted root in a systemd initrd: by
  # the TPM 2.0 through clevis, or by the passphrase typed over SSH in the
  # initrd as a fallback. The disk templates disko-template-single-btrfs-luks
  # and disko-template-mdraid1-btrfs-luks import it, and set `luksDevices` to
  # the LUKS devices of their layout, all formatted with the one passphrase.
  # A machine imports a template, not this module.
  #
  # Installing (swan-lake's `provision`, through nixos-anywhere): the passphrase
  # goes to `installPassphraseFile` on the installer (`--disk-encryption-keys`),
  # which only formatting reads, and the initrd SSH host key to
  # `initrdSsh.hostKey` on the new root (`--extra-files`). The bootloader
  # install appends that key to the initrd on the ESP, so it never enters the
  # Nix store, and it is read again from the root on every rebuild.
  # `initrdSsh.hostKeySource` reads it from another file on the machine
  # instead (such as a decrypted secret), still placed at `initrdSsh.hostKey`
  # inside the initrd. That source must be the key file itself, not a
  # symlink: append-initrd-secrets copies with `cp -a`.
  #
  # The initrd brings every physical Ethernet port up with DHCP (unless
  # `initrdDhcpOnAllEthernet` is off and the machine brings up its own
  # interfaces) and runs sshd for root on `initrdSsh.port`, which keeps its
  # host key apart from the system's port 22 in known_hosts. With
  # `initrdSsh.hostCertificate` it also presents that certificate of its key,
  # which clients trusting the host CAs (ssh-host-trust) accept for
  # `[HOST]:2222` without a known_hosts entry of its own. To unlock by hand:
  #   ssh -t -p 2222 root@HOST systemd-tty-ask-password-agent --query
  # It asks once for each LUKS device still waiting, and asks again after a
  # wrong passphrase (tries=0). If an unlock is stuck anyway, restart it with
  #   ssh -p 2222 root@HOST systemctl restart systemd-cryptsetup@DEVICE.service
  # The passphrase stays what disko formatted with: changing it later takes
  # `cryptsetup luksChangeKey` on every device and a new JWE.
  #
  # TPM unlock stays off while `clevisSecretFile` is null: every boot asks for
  # the passphrase. Enrol from a workstation once the machine runs, with the
  # passphrase on stdin and the JWE written locally:
  #   PASSPHRASE | ssh HOST "sudo clevis encrypt tpm2 '{\"pcr_bank\":\"sha256\",\"pcr_ids\":\"7\"}'" > HOST.jwe
  # Check that the TPM gives the passphrase back, for each LUKS partition of
  # the template (its comment names them):
  #   ssh HOST 'sudo sh -c "clevis decrypt | cryptsetup open --test-passphrase --key-file - /dev/disk/by-partlabel/PARTLABEL"' < HOST.jwe
  # then set `clevisSecretFile` to the JWE and deploy. One JWE opens every
  # device, as they share the passphrase. It is sealed to this TPM and
  # useless elsewhere; it sits unencrypted on the ESP anyway.
  #
  # PCR 7 (the Secure Boot state and key databases) survives kernel, initrd
  # and bootloader updates. A firmware update that changes those databases,
  # or turning Secure Boot on or off, makes clevis fail: the boot asks for the
  # passphrase and the JWE must be made again. With Secure Boot off PCR 7 does
  # not bind what boots, so another OS booted on the same machine can unseal
  # the passphrase: this guards the disks away from their machine, not the
  # machine itself. clevis seals with `noda`, so failed unseals never count
  # towards the TPM's dictionary-attack lockout.
  flake.nixosModules.encrypted-root =
    {
      config,
      lib,
      pkgs,
      ...
    }:
    let
      cfg = config.swanLake.encryptedRoot;
      inherit (lib) mkOption types;
    in
    {
      key = "swan-lake-common.modules.nixos.encrypted-root";
      imports = [ inputs.disko.nixosModules.default ];

      options.swanLake.encryptedRoot = {
        luksDevices = mkOption {
          type = types.listOf types.str;
          internal = true;
          description = ''
            Names of the LUKS devices that the initrd opens for the root, set
            by the disk template.
          '';
        };
        initrdDhcpOnAllEthernet = mkOption {
          type = types.bool;
          default = true;
          description = ''
            Whether the initrd brings every physical Ethernet port up with
            DHCP, through its `10-initrd-ethernet` networkd unit. Turn it off
            to give the initrd the machine's own units in
            `boot.initrd.systemd.network.networks` instead; the initrd gets
            the system's `systemd.network.links` (interface renames) in any
            case.
          '';
        };
        installPassphraseFile = mkOption {
          type = types.str;
          default = "/tmp/disk-main-luks.key";
          description = ''
            Path on the installer of the file holding the LUKS passphrase,
            without a trailing newline, that disko formats every LUKS device
            with. Booting never reads it.
          '';
        };
        clevisSecretFile = mkOption {
          type = types.nullOr types.path;
          default = null;
          description = ''
            Clevis JWE, sealed to this machine's TPM 2.0, that holds the LUKS
            passphrase. A Nix path is copied into the system closure for remote
            deployment; an absolute string names a file already on the target.
            When null, TPM unlock is off and every boot asks for the passphrase.
          '';
        };
        initrdSsh = {
          port = mkOption {
            type = types.port;
            default = 2222;
            description = "Port of the initrd sshd.";
          };
          hostKey = mkOption {
            type = types.str;
            default = "/etc/secrets/initrd/ssh_host_ed25519_key";
            description = ''
              Path inside the initrd of the initrd sshd's ed25519 host key, a
              key of its own: the initrd on the unencrypted ESP holds it in
              plain text. By default it is also the file on the machine's
              root that the key is copied from (see `hostKeySource`).
            '';
          };
          hostKeySource = mkOption {
            type = types.str;
            default = cfg.initrdSsh.hostKey;
            defaultText = lib.literalExpression "config.swanLake.encryptedRoot.initrdSsh.hostKey";
            description = ''
              Path on the machine of the file that the bootloader install
              copies into the initrd as `hostKey`. append-initrd-secrets
              copies it with `cp -a`, which keeps a symlink a symlink, dangling
              in the initrd: this must be the key file itself, not a symlink
              to it.
            '';
          };
          authorizedKeys = mkOption {
            type = types.listOf types.str;
            description = "authorized_keys lines that may log in to the initrd as root.";
          };
          hostCertificate = mkOption {
            type = types.nullOr types.path;
            default = null;
            description = ''
              OpenSSH host certificate of `hostKey`, such as `ssh-ca sign
              --host` issues. It is public: the file goes into the initrd
              image in the Nix store as `hostKey` + `-cert.pub`, and the
              initrd sshd presents it (`HostCertificate`). It must be a file
              in the flake or the store, not a path on the target. When null,
              the initrd sshd offers its plain host key only.
            '';
          };
        };
      };

      config = lib.mkMerge [
        {
          assertions = [
            {
              assertion =
                lib.hasPrefix "/" cfg.initrdSsh.hostKey && !lib.hasPrefix builtins.storeDir cfg.initrdSsh.hostKey;
              message = "swanLake.encryptedRoot.initrdSsh.hostKey must be an absolute path outside the Nix store";
            }
            {
              assertion =
                lib.hasPrefix "/" cfg.initrdSsh.hostKeySource
                && !lib.hasPrefix builtins.storeDir cfg.initrdSsh.hostKeySource;
              message = "swanLake.encryptedRoot.initrdSsh.hostKeySource must be an absolute path outside the Nix store";
            }
            {
              assertion =
                cfg.initrdSsh.hostCertificate == null
                || builtins.isPath cfg.initrdSsh.hostCertificate
                || lib.hasPrefix builtins.storeDir (toString cfg.initrdSsh.hostCertificate);
              message = "swanLake.encryptedRoot.initrdSsh.hostCertificate must be a Nix path or a store path, not a file on the target";
            }
            {
              # Without a network the initrd's SSH cannot unlock the disks.
              assertion = cfg.initrdDhcpOnAllEthernet || config.boot.initrd.systemd.network.networks != { };
              message = "swanLake.encryptedRoot.initrdDhcpOnAllEthernet is off, but boot.initrd.systemd.network.networks has no units";
            }
          ];

          # systemd-cryptsetup allows 3 tries by default, and a failed clevis
          # key file uses one up: typos over SSH must not end the boot.
          boot.initrd.luks.devices = lib.genAttrs cfg.luksDevices (_: {
            crypttabExtraOpts = [ "tries=0" ];
          });

          # Only these settings: boot.initrd.network.enable would add the
          # stage 2 networking.* interfaces to the initrd.
          boot.initrd.systemd.network = {
            enable = true;
            networks = lib.mkIf cfg.initrdDhcpOnAllEthernet {
              "10-initrd-ethernet" = {
                matchConfig = {
                  Type = "ether";
                  Kind = "!*";
                };
                networkConfig.DHCP = "yes";
                # The initrd's machine-id, and so its DUID, is new on every boot;
                # the MAC as client id keeps one lease per port.
                dhcpV4Config.ClientIdentifier = "mac";
              };
            };
          };
          boot.initrd.network.ssh = {
            enable = true;
            inherit (cfg.initrdSsh) port authorizedKeys;
            hostKeys = [ cfg.initrdSsh.hostKey ];
          };
          # initrd-ssh copies each of its host keys from the same path at
          # normal priority; the source given here takes precedence over that.
          boot.initrd.secrets.${cfg.initrdSsh.hostKey} = lib.mkOverride 99 cfg.initrdSsh.hostKeySource;

          # Once the TPM unlocks, an edited kernel command line such as
          # init=/bin/sh would be a root shell for anyone at the console.
          boot.loader.systemd-boot.editor = lib.mkDefault false;

          # For enrolment: clevis encrypt tpm2 on the running system.
          environment.systemPackages = [ config.boot.initrd.clevis.package ];
        }
        (lib.mkIf (cfg.initrdSsh.hostCertificate != null) {
          # The certificate is public, so the initrd image in the store holds
          # it, beside where the host key is copied to.
          boot.initrd.systemd.contents."${cfg.initrdSsh.hostKey}-cert.pub".source =
            cfg.initrdSsh.hostCertificate;
          boot.initrd.network.ssh.extraConfig = "HostCertificate ${cfg.initrdSsh.hostKey}-cert.pub";
        })
        (lib.mkIf (cfg.clevisSecretFile != null) {
          # clevis 24 unseals through a PCR policy session, with two tpm2-tools
          # commands that nixpkgs' clevis module leaves out of the systemd
          # initrd: without them every TPM unlock fails.
          boot.initrd.systemd.storePaths = [
            "${pkgs.tpm2-tools}/bin/tpm2_startauthsession"
            "${pkgs.tpm2-tools}/bin/tpm2_policypcr"
          ];
          boot.initrd.clevis = {
            enable = true;
            # Interpolation imports a Nix path and retains its store context;
            # toString alone leaves it inside the flake source, outside the closure.
            devices = lib.genAttrs cfg.luksDevices (_: {
              secretFile = "${cfg.clevisSecretFile}";
            });
          };
        })
      ];
    };
}
