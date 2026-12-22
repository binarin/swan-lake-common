{ self, ... }:
let
  packageFn =
    { rustPlatform }:
    rustPlatform.buildRustPackage {
      pname = "smart-browser-chooser";
      version = "0.1.0";
      src = ../../tools/smart-browser-chooser;
      cargoLock.lockFile = ../../tools/smart-browser-chooser/Cargo.lock;
      # The build runs the unit tests in src/; tests.smart-browser-chooser
      # runs fmt and clippy.
      cargoTestFlags = [ "--bins" ];
      meta.mainProgram = "smart-browser-chooser";
    };
in
{
  perSystem =
    { pkgs, self', ... }:
    {
      packages.smart-browser-chooser = pkgs.callPackage packageFn { };
      tests.smart-browser-chooser = self'.packages.smart-browser-chooser.overrideAttrs (old: {
        nativeCheckInputs = (old.nativeCheckInputs or [ ]) ++ [
          pkgs.rustfmt
          pkgs.clippy
        ];
        checkPhase = ''
          runHook preCheck
          cargo fmt --check
          cargo clippy --all-targets -- -D warnings
          runHook postCheck
        '';
      });

      # tools/smart-browser-chooser/.envrc enters it.
      devShells.smart-browser-chooser = pkgs.mkShell {
        packages = with pkgs; [
          cargo
          rustc
          rust-analyzer
          clippy
          rustfmt
        ];
      };
    };

  # The default browser: opens each http(s) or file link in the browser its
  # rules pick. `smart-browser-chooser --explain URL` shows the choice.
  flake.homeModules.smart-browser-chooser =
    {
      config,
      lib,
      pkgs,
      ...
    }:
    let
      cfg = config.programs.smart-browser-chooser;
      kinds = [
        "files"
        "hosts"
        "hostPaths"
      ];
      configJson = pkgs.writeText "smart-browser-chooser.json" (
        builtins.toJSON {
          browsers = lib.mapAttrs (_: b: { inherit (b) command realSessionBus; }) cfg.browsers;
          inherit (cfg) defaultBrowser;
          rules = lib.genAttrs kinds (
            kind:
            lib.concatLists (
              lib.mapAttrsToList (browser: r: map (pattern: { inherit pattern browser; }) r.${kind}) cfg.routes
            )
          );
        }
      );
      # A bad pattern or an unknown browser fails the build: at run time a
      # broken config only warns and sends every link to firefox.
      checkedConfig = pkgs.runCommand "smart-browser-chooser-config.json" { } ''
        ${lib.getExe cfg.package} --config ${configJson} --check
        cp ${configJson} $out
      '';
      patterns =
        description:
        lib.mkOption {
          type = with lib.types; listOf str;
          default = [ ];
          inherit description;
        };
    in
    {
      key = "swan-lake-common.modules.home.smart-browser-chooser";
      options.programs.smart-browser-chooser = with lib; {
        enable = mkOption {
          type = types.bool;
          default = true;
        };
        package = mkOption {
          type = types.package;
          default = self.packages.${pkgs.stdenv.hostPlatform.system}.smart-browser-chooser;
        };
        browsers = mkOption {
          type = types.attrsOf (
            types.submodule {
              options = {
                command = mkOption {
                  type = types.nonEmptyListOf types.str;
                  description = "Program and leading arguments; the URL is appended.";
                };
                realSessionBus = mkOption {
                  type = types.bool;
                  default = false;
                  description = "Start it on $XDG_RUNTIME_DIR/bus rather than the caller's DBUS_SESSION_BUS_ADDRESS, which inside the shitty-shit slice is a filtered proxy.";
                };
              };
            }
          );
          description = "Browsers that routes and defaultBrowser name.";
        };
        defaultBrowser = mkOption {
          type = types.str;
          default = "firefox";
          description = "Browser for local files and for URLs no route matches.";
        };
        routes = mkOption {
          type = types.attrsOf (
            types.submodule {
              options = {
                files = patterns "Regexes on the file:// URL (a bare path gets file:// prepended).";
                hosts = patterns "Regexes on the host, without port.";
                hostPaths = patterns "Regexes on host + path, query included, without port.";
              };
            }
          );
          default = { };
          description = "Per browser: the URLs it opens. Files patterns are tried first, then hosts, then hostPaths.";
        };
      };

      config = lib.mkIf cfg.enable {
        programs.smart-browser-chooser.browsers = {
          # Found on PATH: the firefox module puts a firefox there.
          firefox = {
            command = lib.mkDefault [ "firefox" ];
            realSessionBus = lib.mkDefault true;
          };
          chrome.command = lib.mkDefault [ (lib.getExe pkgs.shitty-shit-google-chrome) ];
        };

        home.packages = [ cfg.package ];
        xdg.configFile."smart-browser-chooser/config.json".source = checkedConfig;
        xdg.dataFile."applications/smart-browser-chooser.desktop".source = ./smart-browser-chooser.desktop;
        xdg.mimeApps.defaultApplications = lib.genAttrs [
          "x-scheme-handler/http"
          "x-scheme-handler/https"
          "x-scheme-handler/file"
          "text/html"
        ] (_: "smart-browser-chooser.desktop");
      };
    };
}
