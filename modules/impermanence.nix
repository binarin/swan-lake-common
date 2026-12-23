{
  self,
  inputs,
  ...
}:
{
  flake.nixosModules.impermanence =
    {
      pkgs,
      lib,
      config,
      utils,
      ...
    }:
    let
      # The entries sorted by path, duplicates dropped. List options merge in
      # import order, and impermanence writes its activation scripts in list
      # order, so without this moving a module that adds an entry changes the
      # drvPath. A parent sorts before its children.
      sortedUniqueEntries =
        pathAttr: entries:
        let
          path = entry: if lib.isString entry then entry else entry.${pathAttr};
        in
        lib.sort (a: b: path a < path b) (lib.unique entries);
      quoteUnitPath = path: ''"${lib.replaceStrings [ "\\" "\"" "%" ] [ "\\\\" "\\\"" "%%" ] path}"'';
    in
    {
      key = "swan-lake-common.modules.nixos.impermanence";
      # The configuration must also import home-manager's NixOS module: every
      # home-manager user gets homeModules.impermanence, and its persisted paths.
      imports = [
        inputs.impermanence.nixosModules.impermanence
      ];

      # impermanence is too eager to apply checks, even to `environment.persistence.XXX` which are not enabled.
      # Let's introduce a level of indirection here so that `environment.persistence.XXX` is really defined when we
      # enable impermanence, yet persistence rules can be defined throughout the configuration. As a side benefit, no
      # typo will be possible in "/local" and "/persist" names.
      options = {
        impermanence = {
          enable = lib.mkEnableOption "Enable impermanence";
          persist = {
            directories = lib.mkOption {
              description = "Directories to be persisted on /persist mount (to be backed up)";
              type = with lib.types; listOf (either str (lazyAttrsOf raw));
              default = [ ];
            };
            files = lib.mkOption {
              description = "Files to be persisted on /persist mount (to be backed up)";
              type = with lib.types; listOf (either str (lazyAttrsOf raw));
              default = [ ];
            };
          };
          local = {
            directories = lib.mkOption {
              description = "Directories to be persisted on /local mount (not backed up, mostly for big expensive caches)";
              type = with lib.types; listOf (either str (lazyAttrsOf raw));
              default = [ ];
            };
            files = lib.mkOption {
              description = "Files to be persisted on /local mount (not backed up, mostly for big expensive caches)";
              type = with lib.types; listOf (either str (lazyAttrsOf raw));
              default = [ ];
            };
          };
        };
      };

      config = lib.mkIf config.impermanence.enable (
        lib.mkMerge [
          {
            home-manager.sharedModules = [
              self.homeModules.impermanence
            ];

            boot.initrd.systemd.emergencyAccess = true;
            boot.initrd.systemd.initrdBin = with pkgs; [
              rsync
            ];
            boot.supportedFilesystems = [
              "ext4"
              "vfat"
              "exfat"
            ];

            users.mutableUsers = false;

            programs.fuse.userAllowOther = true;

            system.activationScripts = {
              "manual-impermanence-create-dirs" = {
                deps = [
                  "users"
                  "groups"
                ];
                text = ''
                  mkdir -p /local/var/lib/tailscale/
                '';
              };
            };

            systemd.services.tailscaled.serviceConfig.BindPaths = [
              "/local/var/lib/tailscale:/var/lib/tailscale"
            ];
            systemd.services.tailscaled-autoconnect.serviceConfig.BindPaths = [
              "/local/var/lib/tailscale:/var/lib/tailscale"
            ];

            environment.persistence."/persist" = {
              enable = true;
              hideMounts = true;
              directories = sortedUniqueEntries "directory" (
                [
                  "/var/lib/nixos"
                  "/root/.ssh"
                  "/etc/NetworkManager/system-connections"
                ]
                ++ config.impermanence.persist.directories
              );
              files = [
                "/etc/machine-id"
              ];
              users =
                with lib;
                flip mapAttrs config.home-manager.users (
                  _u: h: {
                    files = sortedUniqueEntries "file" h.impermanence.persist-files;
                    directories = sortedUniqueEntries "directory" h.impermanence.persist-directories;
                  }
                );
            };

            environment.persistence."/local" = {
              enable = true;
              hideMounts = true;
              directories = [
                "/var/lib/systemd/coredump"
                "/var/lib/systemd/timers"
              ]
              ++ lib.optionals config.boot.isContainer [
                "/var/log" # XXX only do it when there is no actual mount yet. But without infinite recursion.
              ];
              users =
                with lib;
                flip mapAttrs config.home-manager.users (
                  _u: h: {
                    files = sortedUniqueEntries "file" h.impermanence.local-files;
                    directories = sortedUniqueEntries "directory" h.impermanence.local-directories;
                  }
                );
            };
          }

          # A switch restarts home-manager-<user>.service, which starts user
          # services, before it starts new mount units; requiring the mounts
          # makes the restart wait for them. Files need none: activation links
          # them before any restart. systemd splits this setting on whitespace
          # and expands specifiers, hence the quoting.
          (lib.mkIf (!config.home-manager.startAsUserService) {
            systemd.services = lib.mapAttrs' (
              u: h:
              lib.nameValuePair "home-manager-${utils.escapeSystemdPath h.home.username}" {
                unitConfig.RequiresMountsFor =
                  lib.concatMap
                    (
                      root: map (d: quoteUnitPath d.dirPath) config.environment.persistence.${root}.users.${u}.directories
                    )
                    [
                      "/persist"
                      "/local"
                    ];
              }
            ) config.home-manager.users;
          })

          (lib.mkIf
            (
              config.fileSystems ? "/" && config.fileSystems."/".fsType == "zfs" && config.fileSystems."/".enable
            )
            {
              boot.initrd.systemd.services.impermanence-reset = {
                description = "reset root filesystem";
                wantedBy = [ "initrd.target" ];
                after = [ "zfs-import-rpool.service" ];
                before = [
                  "sysroot.mount"
                  "create-needed-for-boot-dirs.service" # it also mounts sysroot into tmp-location
                ];
                path = with pkgs; [ zfs ];
                unitConfig.DefaultDependencies = "no";
                serviceConfig.Type = "oneshot";
                script = ''
                  echo Rolling back "${config.fileSystems."/".device}"
                  zfs rollback -r ${config.fileSystems."/".device}@blank
                '';
              };
            }
          )

          (lib.mkIf
            (
              config.fileSystems ? "/"
              && config.fileSystems."/".fsType == "btrfs"
              && config.fileSystems."/".enable
            )
            {
              boot.initrd.systemd.services.impermanence-root-rollback = {
                description = "Rollback root btrfs subvolume to a pristine state";
                wantedBy = [
                  "initrd.target"
                ];
                after = [
                  "dev-main-all.device"
                ];
                before = [
                  "sysroot.mount"
                ];
                path = with pkgs; [
                  btrfs-progs
                  findutils
                  # core-utils / util-linux "mount" are already in /bin
                ];
                unitConfig.DefaultDependencies = "no";
                serviceConfig.Type = "oneshot";
                script = ''
                  export PATH="$PATH:/bin"
                  mkdir /btrfs_tmp
                  mount /dev/main/all /btrfs_tmp
                  if [[ -e /btrfs_tmp/root ]]; then
                      mkdir -p /btrfs_tmp/old_roots
                      timestamp=$(date --date="@$(stat -c %Y /btrfs_tmp/root)" "+%Y-%m-%-d_%H:%M:%S")
                      mv /btrfs_tmp/root "/btrfs_tmp/old_roots/$timestamp"
                  fi

                  delete_subvolume_recursively() {
                      IFS=$'\n'
                      for i in $(btrfs subvolume list -o "$1" | cut -f 9- -d ' '); do
                          delete_subvolume_recursively "/btrfs_tmp/$i"
                      done
                      btrfs subvolume delete "$1"
                  }

                  for i in $(find /btrfs_tmp/old_roots/ -maxdepth 1 -mtime +30); do
                      delete_subvolume_recursively "$i"
                  done

                  btrfs subvolume create /btrfs_tmp/root

                  # They are created with 'Q' by tmpfiles, let's prevent creating those subvolumes
                  mkdir -p /btrfs_tmp/root/var/lib/{machines,portables}

                  umount /btrfs_tmp
                '';
              };
            }
          )

          (lib.mkIf config.services.homebox.enable {
            environment.persistence."/persist" = {
              directories = [
                "/var/lib/homebox"
              ];
            };
          })

          (lib.mkIf config.services.caddy.enable {
            services.caddy.dataDir = "/local/var/lib/caddy";
            systemd.tmpfiles.rules = [
              "d /local/var/lib/caddy 0700 ${config.services.caddy.user} ${config.services.caddy.group} - -"
            ];
          })

          (lib.mkIf config.virtualisation.docker.enable {
            assertions = [
              {
                assertion =
                  (config.fileSystems ? "/var/lib/docker")
                  || (lib.any (
                    de: de.directory == "/var/lib/docker"
                  ) config.environment.persistence."/persist".directories);
                message = "Docker's /var/lib/docker should be persisted, either by impermanence or explicitely separately mounted";
              }
            ];
          })

          (lib.mkIf config.virtualisation.libvirtd.enable {
            assertions = [
              {
                assertion =
                  (config.fileSystems ? "/var/lib/libvirt")
                  || (lib.any (
                    de: de.directory == "/var/lib/libvirt"
                  ) config.environment.persistence."/persist".directories);
                message = "/var/lib/libvirt should be persisted, either by impermanence or explicitely separately mounted";
              }
            ];
          })
        ]
      );
    };

  flake.homeModules.impermanence =
    {
      lib,
      config,
      osConfig,
      ...
    }:
    let
      homeDir = config.home.homeDirectory;
      localDir = "/local${homeDir}";
      localCache = "${localDir}/.cache";
      garbageDir = "${config.home.homeDirectory}/.garbage";
    in
    {
      key = "swan-lake-common.modules.home.impermanence";

      options.impermanence = {
        persist-files = lib.mkOption {
          type = with lib.types; listOf (either str (lazyAttrsOf raw));
          default = [ ];
        };
        persist-directories = lib.mkOption {
          type = with lib.types; listOf (either str (lazyAttrsOf raw));
          default = [ ];
        };
        local-files = lib.mkOption {
          type = with lib.types; listOf (either str (lazyAttrsOf raw));
          default = [ ];
        };
        local-directories = lib.mkOption {
          type = with lib.types; listOf (either str (lazyAttrsOf raw));
          default = [
            ".config/autostart"
          ];
        };
      };

      config = lib.mkIf osConfig.impermanence.enable (
        lib.mkMerge [
          {
            home.sessionVariables = {
              IMPERMANENCE_LOCAL_CACHE = "${localCache}";
            };

            programs.zsh.dotDir = "${config.xdg.configHome}/zsh";
            programs.zsh.history.path = "${localCache}/zsh_history";

            xdg = {
              enable = true;
            };

            impermanence.persist-directories = [
              "Desktop"
              "Documents"
              "Downloads"
              "Music"
              "Pictures"
              "Videos"
            ];

            xdg.userDirs = {
              enable = true;
              desktop = "${homeDir}/Desktop";
              documents = "${homeDir}/Documents";
              download = "${homeDir}/Downloads";
              music = "${homeDir}/Music";
              pictures = "${homeDir}/Pictures";
              videos = "${homeDir}/Videos";
            };

            # XXX ~/.config permission issues, https://github.com/nix-community/impermanence/issues/74
            # impermanence.persist-files = [
            #   ".config/sops/age/keys.txt"
            # ];
          }

          (lib.mkIf config.programs.starship.enable {
            home.sessionVariables = {
              STARSHIP_CACHE = "${garbageDir}/starship";
            };
          })

          (lib.mkIf config.programs.zoxide.enable {
            home.sessionVariables = {
              _ZO_DATA_DIR = "${localCache}/zoxide";
            };
          })

          (lib.mkIf osConfig.security.pam.services.login.kwallet.enable {
            impermanence.local-directories = [ ".local/share/kwallet" ];
          })

          (lib.mkIf osConfig.services.gnome.gnome-keyring.enable {
            impermanence.local-directories = [ ".local/share/keyrings" ];
          })
        ]
      );
    };

  perSystem =
    { pkgs, lib, ... }:
    let
      evalWith =
        entryModules:
        (inputs.nixpkgs.lib.nixosSystem {
          modules = [
            inputs.nixpkgs.nixosModules.readOnlyPkgs
            inputs.home-manager.nixosModules.home-manager
            self.nixosModules.impermanence
            {
              nixpkgs.pkgs = pkgs;
              system.stateVersion = "26.05";
              boot.loader.grub.enable = false;
              fileSystems =
                lib.genAttrs
                  [
                    "/persist"
                    "/local"
                  ]
                  (mountPoint: {
                    device = "/dev/disk/by-label/${lib.removePrefix "/" mountPoint}";
                    fsType = "ext4";
                    neededForBoot = true;
                  })
                // {
                  "/" = {
                    device = "none";
                    fsType = "tmpfs";
                  };
                };
              impermanence.enable = true;
              users.allowNoPasswordLogin = true;
              users.users.tester = {
                isNormalUser = true;
                uid = 1000;
                hashedPassword = "!";
              };
              home-manager.users.tester.home.stateVersion = "26.05";
            }
          ]
          ++ entryModules;
        }).config;

      # Two modules adding entries, as e.g. gnupg and a workstation module do.
      gnupgEntries = {
        impermanence.persist.directories = [ "/var/lib/gnupg-test" ];
        home-manager.users.tester.impermanence = {
          persist-directories = [
            {
              directory = ".gnupg";
              mode = "0700";
            }
          ];
          persist-files = [ ".gnupg-test-file" ];
        };
      };
      workstationEntries = {
        impermanence.persist.directories = [ "/var/lib/workstation-test" ];
        home-manager.users.tester.impermanence = {
          persist-directories = [
            "Projects/notes"
            "Projects"
            "Saved Games"
          ];
          persist-files = [ ".workstation-test-file" ];
          local-directories = [ ".cache/workstation-test" ];
        };
      };

      inOrder = evalWith [
        gnupgEntries
        workstationEntries
      ];
      # The other import order, each module's entries twice.
      reorderedTwice = evalWith [
        workstationEntries
        gnupgEntries
        workstationEntries
        gnupgEntries
      ];
    in
    {
      ciMatrixSystems = [
        "test-impermanence-sorted-entries"
        "test-impermanence-hm-requires-mounts"
      ];
      # Duplicates would fail impermanence's assertions, which the toplevel's
      # evaluation checks.
      tests.impermanence-sorted-entries =
        assert lib.assertMsg (
          inOrder.system.build.toplevel.drvPath == reorderedTwice.system.build.toplevel.drvPath
        ) "impermanence: the toplevel's drvPath depends on the order of the persisted entries";
        pkgs.runCommand "impermanence-sorted-entries-check" { } ''
          script=${reorderedTwice.system.activationScripts.createPersistentStorageDirs.text}
          count() { grep -c -- "$1" "$script" || true; }
          [ "$(count ' /persist /home/tester/.gnupg tester users 0700 ')" = 1 ]
          [ "$(count ' /persist /var/lib/workstation-test ')" = 1 ]
          [ "$(count ' /local /home/tester/.cache/workstation-test ')" = 1 ]
          touch $out
        '';
      tests.impermanence-hm-requires-mounts =
        pkgs.runCommand "impermanence-hm-requires-mounts-check"
          {
            unit = inOrder.systemd.units."home-manager-tester.service".unit;
          }
          ''
            unit=$unit/home-manager-tester.service
            # home-manager's own entry is the home directory, unquoted.
            for value in /home/tester '"/home/tester/.gnupg"' '"/home/tester/Projects"' \
              '"/home/tester/Projects/notes"' '"/home/tester/Saved Games"' \
              '"/home/tester/Documents"' '"/home/tester/.cache/workstation-test"'; do
              grep -qxF "RequiresMountsFor=$value" "$unit" || {
                echo "$unit lacks RequiresMountsFor=$value" >&2
                exit 1
              }
            done
            if grep -F 'RequiresMountsFor=' "$unit" | grep -q test-file; then
              echo "$unit requires mounts for persisted files" >&2
              exit 1
            fi
            touch $out
          '';
    };
}
