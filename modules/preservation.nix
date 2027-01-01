{ self, inputs, ... }:
{
  # State kept across boots of a machine whose root is emptied at every boot
  # (such as disko-template-btrfs-raid1-luks's rollback), through
  # nix-community's preservation: bind mounts or symlinks from the root into
  # one of two tiers, which the machine mounts in the initrd
  # (`neededForBoot`):
  #   /persist  what is backed up;
  #   /local    what is not: caches, logs, state that is cheap to lose.
  # `swanLake.preservation.persist` and `.local` take what
  # `preservation.preserveAt.<path>` takes (directories, files, users, each
  # entry with its attributes), for their tier. Home-manager users declare
  # theirs in the home module's `swanLake.preservation.{persist,local}.
  # {directories,files}`, relative to the home directory.
  #
  # Independent of common's impermanence module: a module that keeps state
  # declares it for impermanence and preservation separately.
  flake.nixosModules.preservation =
    {
      config,
      lib,
      options,
      utils,
      ...
    }:
    let
      cfg = config.swanLake.preservation;
      tiers = [
        "persist"
        "local"
      ];
      hasHomeManager = options ? home-manager.users;
      hmUsers = lib.optionalAttrs hasHomeManager config.home-manager.users;
      userEntries =
        tier:
        lib.mapAttrs (_: h: {
          directories = lib.unique h.swanLake.preservation.${tier}.directories;
          files = lib.unique h.swanLake.preservation.${tier}.files;
        }) hmUsers;
      tierOption =
        tier: what:
        lib.mkOption {
          type = lib.types.deferredModule;
          default = { };
          example = lib.literalExpression ''
            {
              directories = [ "/var/lib/someservice" ];
              files = [ { file = "/etc/some.conf"; mode = "0600"; } ];
              users.alice.directories = [ ".rabbit_hole" ];
            }
          '';
          description = ''
            What is kept on /${tier}, ${what}: a definition of
            `preservation.preserveAt."/${tier}"`.
          '';
        };
      quoteUnitPath = path: ''"${lib.replaceStrings [ "\\" "\"" "%" ] [ "\\\\" "\\\"" "%%" ] path}"'';
    in
    {
      key = "swan-lake-common.modules.nixos.preservation";
      imports = [ inputs.preservation.nixosModules.preservation ];

      options.swanLake.preservation = {
        enable = lib.mkEnableOption "state on /persist and /local, with an emptied root";
        persist = tierOption "persist" "backed up";
        local = tierOption "local" "not backed up";
      };

      config = lib.mkIf cfg.enable (
        lib.mkMerge [
          {
            assertions = map (tier: {
              assertion = config.fileSystems ? "/${tier}" && config.fileSystems."/${tier}".neededForBoot;
              message = "swanLake.preservation needs /${tier} as a file system mounted in the initrd (neededForBoot)";
            }) tiers;

            preservation.enable = true;
            preservation.preserveAt = lib.genAttrs (map (t: "/${t}") tiers) (
              path:
              let
                tier = lib.removePrefix "/" path;
              in
              # A function, as an attribute set would define config only.
              { ... }:
              {
                imports = [ cfg.${tier} ];
                users = userEntries tier;
              }
            );

            swanLake.preservation.persist = {
              directories = [
                {
                  directory = "/var/lib/nixos";
                  inInitrd = true;
                }
              ];
              # A symlink, so that systemd sees the first boot ("uninitialized")
              # and commits the new ID below.
              files = [
                {
                  file = "/etc/machine-id";
                  inInitrd = true;
                  how = "symlink";
                  configureParent = true;
                }
              ];
            };
            swanLake.preservation.local.directories = [
              "/var/log"
              "/var/lib/systemd/coredump"
              "/var/lib/systemd/timers"
            ];

            boot.initrd.systemd.tmpfiles.settings.preservation."/sysroot/persist/etc/machine-id".f = {
              argument = "uninitialized";
            };
            systemd.services.systemd-machine-id-commit = {
              unitConfig.ConditionPathIsMountPoint = [
                ""
                "/persist/etc/machine-id"
              ];
              serviceConfig.ExecStart = [
                ""
                "systemd-machine-id-setup --commit --root /persist"
              ];
            };

            # The users and their passwords come from the configuration alone:
            # /etc is rebuilt at every boot.
            users.mutableUsers = lib.mkDefault false;
          }

          (lib.optionalAttrs hasHomeManager {
            home-manager.sharedModules = [ self.homeModules.preservation ];
          })

          # A switch restarts home-manager-<user>.service, which starts user
          # services, before it starts new mount units; requiring the mounts
          # makes the restart wait for them. systemd splits this setting on
          # whitespace and expands specifiers, hence the quoting.
          (lib.optionalAttrs hasHomeManager {
            systemd.services = lib.mkIf (!config.home-manager.startAsUserService) (
              lib.mapAttrs' (
                u: h:
                lib.nameValuePair "home-manager-${utils.escapeSystemdPath h.home.username}" {
                  unitConfig.RequiresMountsFor = lib.concatMap (
                    tier:
                    map (d: quoteUnitPath d.directory) (
                      lib.filter (
                        d: d.how == "bindmount"
                      ) config.preservation.preserveAt."/${tier}".users.${u}.directories
                    )
                  ) tiers;
                }
              ) config.home-manager.users
            );
          })
        ]
      );
    };

  flake.homeModules.preservation =
    { lib, ... }:
    let
      entries =
        what:
        lib.mkOption {
          type = lib.types.listOf (lib.types.either lib.types.str lib.types.attrs);
          default = [ ];
          description = ''
            ${what} relative to the home directory, as the entries of
            `preservation.preserveAt.<path>.users.<user>.${lib.toLower what}`.
          '';
        };
      tier = {
        directories = entries "Directories";
        files = entries "Files";
      };
    in
    {
      key = "swan-lake-common.modules.home.preservation";
      options.swanLake.preservation = {
        persist = tier;
        local = tier;
      };
    };
}
