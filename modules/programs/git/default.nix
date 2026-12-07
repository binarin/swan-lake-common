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

  flake.nixosModules.git =
    { ... }:
    {
      key = "swan-lake-common.modules.nixos.git";
      programs.git.enable = true;
    };
}
