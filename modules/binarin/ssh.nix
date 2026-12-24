{
  flake.homeModules.binarin-ssh =
    {
      lib,
      config,
      osConfig,
      ...
    }:
    let
      cfg = config.swanLake.ssh;
    in
    {
      key = "swan-lake-common.modules.home.binarin-ssh";

      options.swanLake.ssh.desktopHosts = lib.mkOption {
        type = lib.types.attrsOf (
          lib.types.submodule {
            options = {
              remoteShell = lib.mkOption {
                type = lib.types.str;
                default = "ssh -t";
                description = "Command that logs in to the host, given the host name.";
              };
              overrides = lib.mkOption {
                type = lib.types.attrsOf lib.types.str;
                default = { };
                example = {
                  "colors-dark.background" = "001800";
                };
                description = "foot settings for this host's window, passed as --override.";
              };
            };
          }
        );
        default = { };
        description = ''
          Hosts that get a desktop entry (on a graphical desktop) opening a foot
          window with a tmux session on the host. The entries run
          `foot-unique-window`, which common's `homeModules.foot` installs: a
          configuration that sets this option imports that module too.
        '';
      };

      config = {
        xdg.dataFile = lib.mkIf osConfig.services.graphical-desktop.enable (
          with lib;
          (flip mapAttrs') cfg.desktopHosts (
            host: opts:
            let
              overridesStr = pipe opts.overrides [
                (mapAttrsToList (k: v: "--override=${escapeShellArg k}=${escapeShellArg v}"))
                (concatStringsSep " ")
              ];
            in
            nameValuePair "applications/ssh-${host}.desktop" {
              text = ''
                [Desktop Entry]
                Name=ssh to ${host}
                Exec=foot-unique-window "SSH|${host}" ${overridesStr} -e ${opts.remoteShell} ${host} -- tmux -u new-session -A -D -s binarin
                Type=Application
                Terminal=false
                Categories=System;
                Icon=foot
              '';
            }
          )
        );

        programs.ssh = {
          enable = true;
          enableDefaultConfig = false;

          # ad-hoc, unmanaged; first wins in ssh_config, so this overrides the rest
          includes = lib.mkBefore [ "~/.ssh/local-config.d/*.conf" ];

          settings = {
            "*" = {
              # "*" is automatically sorted at the end
              ForwardAgent = false;
              AddKeysToAgent = "no";
              Compression = false;
              ServerAliveInterval = 0;
              ServerAliveCountMax = 3;
              HashKnownHosts = false;
              UserKnownHostsFile = "~/.ssh/known_hosts";
              ControlMaster = "no";
              ControlPath = "~/.ssh/master-%r@%k:%p";
              ControlPersist = "no";
            };
          };
        };
      };
    };
}
