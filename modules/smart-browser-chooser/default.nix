{ self, ... }:
let
  # The chooser uses niri-desk's library (workspace names, protocol) through
  # a path dependency, so its source holds both crates.
  packageFn =
    { lib, rustPlatform }:
    rustPlatform.buildRustPackage {
      pname = "smart-browser-chooser";
      version = "0.1.0";
      src = lib.fileset.toSource {
        root = ../../tools;
        fileset = lib.fileset.unions [
          ../../tools/niri-desk
          ../../tools/smart-browser-chooser
        ];
      };
      cargoRoot = "smart-browser-chooser";
      buildAndTestSubdir = "smart-browser-chooser";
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
          cd smart-browser-chooser
          cargo fmt --check
          cargo clippy --all-targets -- -D warnings
          cd ..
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

  # The default browser: opens each http(s) or file link in the browser that
  # the current niri-desk project's browser setting
  # (services.niri-desk.projects) and the rules pick, in a window of that
  # project, which gets the focus.
  # `smart-browser-chooser --explain URL` shows the choice.
  flake.homeModules.smart-browser-chooser =
    {
      config,
      options,
      lib,
      pkgs,
      ...
    }:
    let
      cfg = config.programs.smart-browser-chooser;
      niriDeskProjects =
        if lib.hasAttrByPath [ "services" "niri-desk" "projects" ] options then
          config.services.niri-desk.projects
        else
          [ ];
      kinds = [
        "files"
        "hosts"
        "hostPaths"
      ];
      configJson = pkgs.writeText "smart-browser-chooser.json" (
        builtins.toJSON {
          browsers = lib.mapAttrs (
            _: b:
            {
              inherit (b)
                command
                realSessionBus
                profileArgs
                newWindowArgs
                ;
            }
            // lib.optionalAttrs (b.appId != null) { inherit (b) appId; }
            // lib.optionalAttrs (b.profileAppId != null) { inherit (b) profileAppId; }
          ) cfg.browsers;
          inherit (cfg) defaultBrowser;
          projects = lib.listToAttrs (
            map (p: lib.nameValuePair p.name p.browser) (lib.filter (p: p.browser != null) niriDeskProjects)
          );
          rules = lib.genAttrs kinds (
            kind:
            lib.concatLists (
              lib.mapAttrsToList (browser: r: map (pattern: { inherit pattern browser; }) r.${kind}) cfg.routes
            )
          );
        }
      );
      # A bad pattern, an unknown browser or a profile of a browser without
      # profileArgs fails the build: at run time a broken config only warns
      # and sends every link to firefox.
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
                profileArgs = mkOption {
                  type = types.listOf types.str;
                  default = [ ];
                  description = "Arguments that select a profile, put after command; {profile} is replaced by the profile's name. Empty: projects cannot name a profile of this browser.";
                };
                appId = mkOption {
                  type = types.nullOr types.str;
                  default = null;
                  description = "Wayland app id of its windows without a profile. A link is opened in the current project's window with this app id, focused first; null: wherever the browser puts it.";
                };
                profileAppId = mkOption {
                  type = types.nullOr types.str;
                  default = null;
                  description = "App id of a profile's windows; {profile} is replaced by the profile's name. Null: appId.";
                };
                newWindowArgs = mkOption {
                  type = types.listOf types.str;
                  default = [ "--new-window" ];
                  description = "Arguments that open the URL in a new window, for a project with no window of this browser yet.";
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
            # Its own app id per profile, so that niri rules can tell
            # profiles' windows apart.
            profileArgs = lib.mkDefault [
              "-P"
              "{profile}"
              "--name"
              "firefox-{profile}"
            ];
            # nixpkgs builds Firefox with its binary's name as the remoting
            # name, which is the app id of windows started without --name.
            appId = lib.mkDefault (
              if config.programs.firefox.enable && config.programs.firefox.package != null then
                config.programs.firefox.package.meta.mainProgram or "firefox"
              else
                "firefox"
            );
            profileAppId = lib.mkDefault "firefox-{profile}";
          };
          chrome = {
            command = lib.mkDefault [ (lib.getExe pkgs.shitty-shit-google-chrome) ];
            profileArgs = lib.mkDefault [ "--profile-directory={profile}" ];
            appId = lib.mkDefault "google-chrome";
          };
        };

        # Firefox would show its profile manager for an unknown -P profile.
        assertions = lib.optionals config.programs.firefox.enable (
          map (p: {
            assertion =
              p.browser.browser != "firefox"
              || p.browser.profile == null
              || config.programs.firefox.profiles ? ${p.browser.profile};
            message = "niri-desk project ${p.name} names Firefox profile ${toString p.browser.profile}, which programs.firefox.profiles does not declare";
          }) (lib.filter (p: p.browser != null) niriDeskProjects)
        );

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
