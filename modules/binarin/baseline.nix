{ self, ... }:
{
  flake.homeModules.binarin-baseline =
    {
      lib,
      pkgs,
      osConfig,
      ...
    }:
    let
      protectedVars = self.lib.systemdEnvProtected;
      protectedArray = "(${builtins.concatStringsSep " " protectedVars})";
    in
    {
      key = "swan-lake-common.modules.home.binarin-baseline";

      imports = [
        self.homeModules.impermanence
        self.homeModules.binarin-zsh
      ];

      programs.btop.enable = true;
      programs.jq.enable = true;
      programs.lsd.enable = true;
      programs.ripgrep.enable = true;

      programs.fzf = {
        enable = true;
        # Ctrl-R belongs to atuin.
        historyWidget.command = "";
        tmux = {
          enableShellIntegration = true;
          shellIntegrationOptions = [ "-d 40%" ];
        };
      };

      programs.tmux = {
        baseIndex = 1;
        clock24 = true;
        enable = true;
        shortcut = "o";
        terminal = "tmux-256color";
        mouse = true;
        focusEvents = true;
        plugins = with pkgs.tmuxPlugins; [
          {
            plugin = extrakto;
          }
          {
            plugin = pain-control;
          }
          {
            plugin = sensible;
          }
        ];

        extraConfig = ''
          # even having sensible last is not enough to do these 2 binds
          bind-key C-o last-window
          bind-key o send-prefix

          set -g word-separators ' "=()[]'
          set -ag word-separators "'"  # '-a' for append, "'" should be quoted differently

          set -g allow-rename off
          set -g update-environment "DISPLAY KRB5CCNAME SSH_ASKPASS SSH_AGENT_PID SSH_CONNECTION WINDOWID XAUTHORITY SSH_AUTH_SOCK WAYLAND_DISPLAY NIRI_SOCKET"

          set-option -s set-clipboard on
          set-option -as terminal-overrides "xterm-256color:Ms=\\E]52;c%p1%.0s;%p2%s\\7" # only for mosh - https://github.com/mobile-shell/mosh/pull/1054

          set-option -s extended-keys on
          set-option -s extended-keys-format csi-u

          set -as terminal-features ",foot*:hyperlinks"
        '';
      };

      programs.zoxide.enable = true;
      programs.bash = {
        enable = true;
        initExtra = ''
          sync-systemd-env() {
            local verbose=0 arg var val current_val changed=0 p
            local -a protected=${protectedArray}
            for arg in "$@"; do
              case "$arg" in
                --verbose|-v) verbose=1 ;;
                *) echo >&2 "Usage: sync-systemd-env [--verbose|-v]"; return 1 ;;
              esac
            done
            while IFS= read -r line; do
              [[ -z "$line" ]] && continue
              [[ "$line" != *=* ]] && continue
              var="''${line%%=*}"
              for p in "''${protected[@]}"; do
                if [[ "$var" == "$p" ]] || { [[ "$p" == *_ && ''${#p} -gt 1 ]] && [[ "$var" == "$p"* ]]; }; then
                  continue 2
                fi
              done
              val="''${line#*=}"
              current_val="''${!var}"
              if [[ "$current_val" != "$val" ]]; then
                export "$var"="$val"
                changed=1
                (( verbose )) && echo >&2 "+ $var=$val"
              fi
            done < <(systemctl show-environment --user 2>/dev/null)
            if (( changed == 0 )) && (( verbose )); then
              echo >&2 "# systemd environment already in sync"
            fi
          }
        '';
      };
      programs.bat.enable = true;

      programs.broot = {
        enable = true;
        enableZshIntegration = true;
        enableBashIntegration = true;
      };

      programs.fd = {
        enable = true;
        ignores = [
          ".git/"
          ".direnv/"
        ];
        hidden = true;
      };

      # this will build share/info/dir, emacs wants it
      programs.info.enable = true;

      programs.atuin = {
        enable = true;
        enableZshIntegration = true;
        enableBashIntegration = true;
        settings = {
          search_mode = "fuzzy";
          sync_address = "https://atuin.binarin.info";
        };
        daemon.enable = true;
      };

      impermanence.persist-directories = [
        ".local/share/atuin"
      ];

      programs.starship = {
        enable = true;
        settings = {
          format = lib.concatStrings [
            "\${env_var.ZMX_SESSION}"
            "$username"
            "$hostname"
            "$shlvl"
            "$directory"
            "$git_branch"
            "$git_state"
            "$git_status"
            "$cmd_duration"
            "$line_break"
            "$character"
          ];
          container.disabled = true; # that one is kinda strange, i.e. showing 'Systemd' on proxmox LXC containers
          username = {
            style_user = "blue bold";
            style_root = "red bold";
            format = "[$user]($style) ";
            disabled = false;
            show_always = true;
          };
          hostname = {
            ssh_only = false;
            ssh_symbol = "🌐 ";
            format = "on [$hostname](bold red) ";
            trim_at = ".local";
            disabled = false;
          };
          shlvl = {
            disabled = false;
            symbol = "↕️";
            repeat = true;
            repeat_offset = 3;
            format = "[$symbol](bold yellow) ";
          };
          env_var.ZMX_SESSION = {
            symbol = " ";
            format = "[$symbol$env_value]($style) ";
            description = "zmx session name";
            style = "bold purple"; # starship has no "magenta"; invalid styles render unstyled
          };
        };
      };
    };
}
