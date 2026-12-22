{ self, ... }:
let
  # The niri-desk daemon and CLI: per-project workspace routing, screen pins,
  # desk placement and the layout switch binding for niri.
  packageFn =
    { rustPlatform }:
    rustPlatform.buildRustPackage {
      pname = "niri-desk";
      version = "0.1.0";
      src = ../tools/niri-desk;
      cargoLock.lockFile = ../tools/niri-desk/Cargo.lock;
      # The build runs the unit tests in src/ (niri-desk has no library
      # target); tests.niri-desk runs fmt and clippy.
      cargoTestFlags = [ "--bins" ];
      meta.mainProgram = "niri-desk";
    };
in
{
  perSystem =
    { pkgs, self', ... }:
    {
      packages.niri-desk = pkgs.callPackage packageFn { };
      # fmt and clippy; niri-desk has no integration tests (tests/), and its
      # unit tests run in its build.
      tests.niri-desk = self'.packages.niri-desk.overrideAttrs (old: {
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

      # tools/niri-desk/.envrc enters it.
      devShells.niri-desk = pkgs.mkShell {
        packages = with pkgs; [
          cargo
          rustc
          rust-analyzer
          clippy
          rustfmt
        ];
      };
    };

  flake.overlays.niri-desk = final: prev: {
    niri-desk = final.callPackage packageFn { };
  };

  # The niri-desk daemon routes the workspace keys (Mod+1..0 in config.kdl)
  # to the slots PROJECT/n of the current project, switches projects
  # (Mod+F1..F12, the current one shown in waybar), pins screens out of that
  # routing (Mod+Shift+0, shown in waybar), places workspaces when kanshi
  # switches desks, and writes the layout switch binding (Ctrl+Backslash) to
  # dynamic-binds.kdl outside Emacs.
  flake.homeModules.niri-desk =
    {
      config,
      lib,
      pkgs,
      ...
    }:
    let
      cfg = config.services.niri-desk;
      projectName = lib.types.strMatching "[^/[:space:]]+";
      project = lib.types.submodule {
        options = with lib; {
          name = mkOption { type = projectName; };
          browser = mkOption {
            type = types.nullOr (
              types.submodule {
                options = {
                  mode = mkOption {
                    type = types.enum [
                      "force"
                      "default"
                    ];
                    description = "force: every link, local files included, opens in this browser. default: it replaces the default browser, smart-browser-chooser's rules still apply, and a rule to this browser opens it in this profile.";
                  };
                  browser = mkOption {
                    type = types.str;
                    description = "A browser of programs.smart-browser-chooser.browsers.";
                  };
                  profile = mkOption {
                    type = types.nullOr types.str;
                    default = null;
                    description = "Profile name, passed through the browser's profileArgs.";
                  };
                };
              }
            );
            default = null;
            description = "Where smart-browser-chooser opens links while this project is current; null: its rules and default browser.";
          };
        };
      };
      projectNames = map (p: p.name) cfg.projects;
    in
    {
      key = "swan-lake-common.modules.home.niri-desk";
      options.services.niri-desk = with lib; {
        enable = mkOption {
          type = types.bool;
          default = true;
        };
        package = mkOption {
          type = types.package;
          default = self.packages.${pkgs.stdenv.hostPlatform.system}.niri-desk;
        };
        kanshiPackage = mkOption {
          type = types.package;
          default = config.services.kanshi.package;
          description = "kanshi whose kanshictl re-applies the desk after a niri config reload.";
        };
        projects = mkOption {
          type = types.listOf (types.coercedTo projectName (name: { inherit name; }) project);
          default = [ "home" ] ++ genList (i: "proj-${toString (i + 2)}") 11;
          description = "Projects by function key: the first is on Mod+F1 and must be home, the twelfth on Mod+F12. An entry is a name, or an attrset with the name and per-project settings.";
        };
        dynamicBindsFile = mkOption {
          type = types.str;
          default = "${config.xdg.configHome}/niri/dynamic-binds.kdl";
          description = "niri config file, included by config.kdl, that the daemon writes the layout switch binding to.";
        };
        systemdTarget = mkOption {
          type = types.str;
          default = config.wayland.systemd.target;
        };
        logLevel = mkOption {
          type = types.enum [
            "warn"
            "error"
            "info"
            "debug"
            "trace"
          ];
          default = "info";
        };
      };
      config = lib.mkIf cfg.enable {
        assertions = [
          {
            assertion = projectNames != [ ] && lib.head projectNames == "home" && lib.length projectNames <= 12;
            message = "services.niri-desk.projects: home first (Mod+F1), at most 12 projects (F1..F12).";
          }
          {
            assertion = lib.allUnique projectNames;
            message = "services.niri-desk.projects: each project once.";
          }
        ];

        # niri binds and kanshi profiles call it.
        home.packages = [ cfg.package ];

        programs.waybar.settings.mainBar = {
          # The current project, on every bar.
          modules-left = lib.mkBefore [ "custom/niri-desk-project" ];
          "custom/niri-desk-project" = {
            return-type = "json";
            exec = "${lib.getExe cfg.package} project --waybar";
          };
          # A pin on the bar of each pinned output.
          modules-right = lib.mkBefore [ "custom/niri-desk-pin" ];
          "custom/niri-desk-pin" = {
            return-type = "json";
            exec = "${lib.getExe cfg.package} pinned --waybar";
          };
        };

        systemd.user.services.niri-desk = {
          Install.WantedBy = [ cfg.systemdTarget ];
          Unit = {
            Description = "Route niri workspace keys per project, place workspaces per desk and bind the layout switch key";
            ConditionEnvironment = "NIRI_SOCKET";
            After = [ cfg.systemdTarget ];
            BindsTo = [ cfg.systemdTarget ];
          };
          Service = {
            Type = "simple";
            Restart = "always";
            Environment = [ "RUST_LOG=${cfg.logLevel}" ];
            ExecStart = lib.escapeShellArgs (
              [
                (lib.getExe cfg.package)
                "daemon"
                "--kanshictl"
                (lib.getExe' cfg.kanshiPackage "kanshictl")
                "--dynamic-binds-file"
                cfg.dynamicBindsFile
              ]
              ++ lib.concatMap (project: [
                "--project"
                project
              ]) projectNames
            );
          };
        };
      };
    };
}
