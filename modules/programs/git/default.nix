{ self, inputs, ... }:
{
  flake.homeModules.git =
    {
      pkgs,
      lib,
      config,
      osConfig,
      ...
    }:
    let
      cfg = config.swanLake.git;
    in
    {
      key = "swan-lake-common.modules.home.git";

      options.swanLake.git = {
        preferSsh = lib.mkOption {
          type = lib.types.bool;
          default = false;
          description = ''
            Rewrite https://<forgejoHost>/ and https://github.com/ URLs to SSH
            (git@host:) for fetch and push. Repositories and trackers keep their
            HTTPS spelling; only the transport changes. For desktops with an SSH
            key; agent hosts use HTTPS with a token.
          '';
        };

        forgejoHost = lib.mkOption {
          type = lib.types.nullOr lib.types.str;
          default = null;
          example = "forgejo.example.org";
          description = ''
            Host name of the owner's Forgejo. When set, `fj:` is an alias for its
            `binarin/` repositories over SSH, and `preferSsh` covers it too.
          '';
        };

        remoteIdentities = lib.mkOption {
          type = lib.types.listOf (
            lib.types.submodule {
              options = {
                remoteUrl = lib.mkOption {
                  type = lib.types.str;
                  example = "**/widgets**";
                  description = ''
                    Glob over a repository's remote URLs, as in git's
                    `hasconfig:remote.*.url:` condition (`**/` matches any
                    leading directories).
                  '';
                };
                name = lib.mkOption {
                  type = lib.types.str;
                  description = "user.name in matching repositories.";
                };
                email = lib.mkOption {
                  type = lib.types.str;
                  description = "user.email in matching repositories.";
                };
              };
            }
          );
          default = [ ];
          example = [
            {
              remoteUrl = "**/widgets**";
              name = "Jane Doe";
              email = "jane@example.org";
            }
          ];
          description = ''
            Commit identities by remote: in a repository with a remote whose URL
            matches `remoteUrl`, git uses this name and email instead of the
            default identity. Rendered as `includeIf "hasconfig:remote.*.url:..."`
            sections after the main settings; a later entry wins over an earlier
            one that matches too.
          '';
        };
      };

      config = {
        home.shellAliases = {
          g = "git";
        };
        home.packages = [
          # pkgs.git-filter-tree - not packaged yet
        ];

        programs.delta.enable = true;
        programs.delta.enableGitIntegration = true;

        programs.git = {
          enable = true;
          package = if osConfig.services.graphical-desktop.enable then pkgs.gitFull else pkgs.git;
          includes = map (identity: {
            condition = "hasconfig:remote.*.url:${identity.remoteUrl}";
            contents.user = { inherit (identity) name email; };
          }) cfg.remoteIdentities;
          ignores = [
            "AGENTS.override.md"
            ".envrc.local"
          ];
          settings = {
            column.ui = "auto";
            branch.sort = "-committerdate";
            tag.sort = "version:refname";
            diff.algorithm = "histogram";
            diff.mnemonicPrefix = true;

            fetch.prune = true;
            fetch.pruneTags = true;
            fetch.all = true;
            help.autocorrect = "prompt";

            core = {
              autocrlf = false;
            };
            url = {
              "git@github.com:binarin/" = {
                insteadOf = "gh:";
                pushInsteadOf = "gh:";
              };
            }
            // lib.optionalAttrs (cfg.forgejoHost != null) {
              "git@${cfg.forgejoHost}:binarin/" = {
                insteadOf = "fj:";
                pushInsteadOf = "fj:";
              };
            }
            // lib.optionalAttrs cfg.preferSsh (
              {
                "git@github.com:".insteadOf = "https://github.com/";
              }
              // lib.optionalAttrs (cfg.forgejoHost != null) {
                "git@${cfg.forgejoHost}:".insteadOf = "https://${cfg.forgejoHost}/";
              }
            );
            commit.verbose = true;
            commit.template = "${./git-commit-template.txt}";
            rerere.enabled = true;
            rerere.autoupdate = true;
            merge.conflictstyle = "zdiff3";

            "delta \"decorations\"" = {
              commit-decoration-style = "bold yellow box ul";
              file-style = "bold yellow ul";
              file-decoration-style = "none";
            };
            "diff \"perl\"" = {
              xfuncname = "^((has|sub).*)$";
            };
            init = {
              defaultBranch = "master";
            };
          };
        };
      };
    };

  perSystem =
    { pkgs, ... }:
    {
      ciMatrixSystems = [ "test-git-remote-identities" ];
      tests.git-remote-identities = import ./_tests.nix {
        inherit pkgs inputs;
        module = self.homeModules.git;
      };
    };

  flake.nixosModules.git =
    { ... }:
    {
      key = "swan-lake-common.modules.nixos.git";
      programs.git.enable = true;
    };
}
