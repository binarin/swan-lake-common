{ self, ... }:
let
  commonSelf = self;
in
{
  # Sonora, a native music streaming client (https://github.com/sonorahq/sonora).
  perSystem =
    { pkgs, ... }:
    {
      packages.sonora = pkgs.callPackage ./_package.nix {
        rustPlatform = pkgs.callPackage ./_rust-platform.nix { };
      };
    };

  flake.overlays.sonora = final: _prev: {
    sonora = final.callPackage ./_package.nix {
      rustPlatform = final.callPackage ./_rust-platform.nix { };
    };
  };

  # programs.sonora, cut down from upstream's packaging/nix home-manager
  # module. The app owns ~/.config/sonora/settings.toml and writes it as the
  # user changes settings, so the keys set here are merged into it, on
  # switch and on every launch, instead of the file being a store link.
  flake.homeModules.sonora =
    {
      config,
      lib,
      pkgs,
      ...
    }:
    let
      cfg = config.programs.sonora;
      toml = pkgs.formats.toml { };
      generated = toml.generate "sonora-settings.toml" cfg.settings;

      apply = pkgs.writeShellApplication {
        name = "sonora-apply-settings";
        runtimeInputs = [
          pkgs.jq
          pkgs.yj
        ];
        text = ''
          generated=$1
          dir="''${XDG_CONFIG_HOME:-$HOME/.config}/sonora"
          dest="$dir/settings.toml"
          mkdir -p "$dir"
          if [[ -f "$dest" ]]; then
            if ! current=$(yj -tj < "$dest" | jq -S .); then
              echo "sonora: $dest is not valid TOML, so the Nix settings were not applied" >&2
              exit 0
            fi
            merged=$(jq -S -s '.[0] * .[1]' <(printf '%s' "$current") <(yj -tj < "$generated"))
            if [[ "$merged" != "$current" ]]; then
              tmp=$(mktemp "$dest.XXXXXX")
              trap 'rm -f "$tmp"' EXIT
              printf '%s' "$merged" | yj -jtn > "$tmp"
              chmod 600 "$tmp"
              mv "$tmp" "$dest"
            fi
          else
            install -m600 "$generated" "$dest"
          fi
        '';
      };
      merge = "${lib.getExe apply} ${generated}";

      # A failed merge must not keep Sonora from starting.
      wrapped = pkgs.symlinkJoin {
        name = "sonora-${cfg.package.version}";
        paths = [ cfg.package ];
        nativeBuildInputs = [ pkgs.makeWrapper ];
        postBuild = ''
          rm -f $out/bin/sonora
          makeWrapper ${lib.getExe cfg.package} $out/bin/sonora \
            --run ${lib.escapeShellArg "${merge} || true"}
        '';
        inherit (cfg.package) meta;
      };
    in
    {
      key = "swan-lake-common.modules.home.sonora";

      options.programs.sonora = {
        enable = lib.mkEnableOption "Sonora, a native music streaming client";

        package = lib.mkOption {
          type = lib.types.package;
          default = commonSelf.packages.${pkgs.stdenv.hostPlatform.system}.sonora;
          defaultText = lib.literalExpression "swan-lake-common's packages.sonora";
          description = "The Sonora package to install.";
        };

        settings = lib.mkOption {
          type = toml.type;
          default = { };
          example = {
            playback.gapless = true;
            appearance.theme = "dark";
          };
          description = ''
            Keys merged into {file}`$XDG_CONFIG_HOME/sonora/settings.toml` on
            switch and on each launch, with the app's tables and key names.
            Keys not set here keep the values the app wrote.
          '';
        };
      };

      config = lib.mkIf cfg.enable {
        home.packages = [ (if cfg.settings == { } then cfg.package else wrapped) ];

        home.activation.sonoraSettings = lib.mkIf (cfg.settings != { }) (
          lib.hm.dag.entryAfter [ "writeBoundary" ] ''
            run ${merge}
          ''
        );
      };
    };
}
