{ ... }:
{
  # foot that passes file:// URLs of localhost to the opener whole, instead of
  # stripping them to a bare path: the terminal of the home module below. A
  # package beside nixpkgs' foot, whose terminfo the systems keep.
  flake.overlays.foot-no-strip-file-url = _final: prev: {
    foot-no-strip-file-url = prev.foot.overrideAttrs (old: {
      patches = (old.patches or [ ]) ++ [ ./foot-no-strip-file-url.patch ];
    });
  };

  # foot as the terminal, with two launchers that niri binds and desktop
  # entries run: zmx-niri-foot (a foot attached to the project's next free zmx
  # session) and foot-unique-window TITLE ARGS... (focuses the window titled
  # TITLE, else starts foot with that title; binarin-ssh's desktopHosts
  # entries use it).
  flake.homeModules.foot =
    {
      config,
      lib,
      osConfig,
      pkgs,
      ...
    }:
    {
      key = "swan-lake-common.modules.home.foot";

      config = lib.mkIf osConfig.services.graphical-desktop.enable {
        xdg.configFile."xdg-terminals.list".text = ''
          foot.desktop
          /execarg_default:org.codeberg.dnkl.foot.desktop:--
        '';

        home.packages = [
          (pkgs.writeShellApplication {
            name = "zmx-niri-foot";
            runtimeInputs = with pkgs; [
            ];
            text = builtins.readFile ./zmx-niri-foot;
          })
          pkgs.bleeding.zmx
          (pkgs.writeShellApplication {
            name = "foot-unique-window";
            runtimeInputs = with pkgs; [
              niri-patched
              jq
              gnugrep
              foot-no-strip-file-url
            ];
            text = ''
              title="$1"

              find-and-focus-window() {
                  local title
                  title="$1"

                  if niri msg --json windows | jq -r '.[].title' | grep -q -F "$title"; then
                      local window_id
                      window_id="$(niri msg --json windows | jq -r ".[] | select(.title == \"$title\") | .id")"
                      niri msg action focus-window --id "$window_id"
                      return 0
                  else
                      return 1
                  fi
              }

              switch-or-run-foot() {
                  local title
                  title="''${1:?}"; shift

                  if find-and-focus-window "$title"; then
                      exit 0
                  else
                      if [[ -n "''${_UWSM_WRAPPED:-}" ]]; then
                          exec foot --title "$title" "$@"
                      else
                          exec uwsm app -a "sshmenu-$title" -- foot --title "$title" "$@"
                      fi
                  fi
              }

              switch-or-run-foot "$@"
            '';
          })
        ];

        programs.foot = {
          enable = true;
          package = pkgs.foot-no-strip-file-url;
          settings = {
            main = {
              font = with config.stylix.fonts; "${monospace.name}:size=${toString sizes.terminal}";
              locked-title = true;
              selection-target = "both";
            };
            url = {
              osc8-underline = "always";
            };
            colors-dark = {
              background = "000000";
              regular0 = "000000";
              regular1 = "cd0000";
              regular2 = "00cd00";
              regular3 = "cdcd00";
              regular4 = "366080";
              regular5 = "cd00cd";
              regular6 = "00cdcd";
              regular7 = "faebd7";
              bright0 = "404040";
              bright1 = "ff0000";
              bright2 = "00ff00";
              bright3 = "ffff00";
              bright4 = "0000ff";
              bright5 = "ff00ff";
              bright6 = "00ffff";
              bright7 = "ffffff";
            };
          };
        };
      };
    };
}
