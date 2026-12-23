{ self, ... }:
let
  # desk-tracker uses niri-desk's library (protocol, socket path) through a
  # path dependency, so its source holds both crates.
  packageFn =
    {
      lib,
      rustPlatform,
      pkg-config,
      sqlite,
    }:
    rustPlatform.buildRustPackage {
      pname = "desk-tracker";
      version = "0.1.0";
      src = lib.fileset.toSource {
        root = ../tools;
        fileset = lib.fileset.unions [
          ../tools/niri-desk
          ../tools/desk-tracker
        ];
      };
      cargoRoot = "desk-tracker";
      buildAndTestSubdir = "desk-tracker";
      cargoLock.lockFile = ../tools/desk-tracker/Cargo.lock;
      nativeBuildInputs = [ pkg-config ];
      buildInputs = [ sqlite ];
      # The build runs the unit tests in src/; tests.desk-tracker runs fmt
      # and clippy.
      cargoTestFlags = [ "--bins" ];
      meta.mainProgram = "desk-tracker";
    };
in
{
  perSystem =
    { pkgs, self', ... }:
    {
      packages.desk-tracker = pkgs.callPackage packageFn { };
      tests.desk-tracker = self'.packages.desk-tracker.overrideAttrs (old: {
        nativeCheckInputs = (old.nativeCheckInputs or [ ]) ++ [
          pkgs.rustfmt
          pkgs.clippy
        ];
        checkPhase = ''
          runHook preCheck
          cd desk-tracker
          cargo fmt --check
          cargo clippy --all-targets -- -D warnings
          cd ..
          runHook postCheck
        '';
      });

      # tools/desk-tracker/.envrc enters it.
      devShells.desk-tracker = pkgs.mkShell {
        inputsFrom = [ self'.packages.desk-tracker ];
        packages = with pkgs; [
          rust-analyzer
          clippy
          rustfmt
        ];
      };
    };

  # Records niri-desk project switches, idle stretches (idle start dated at
  # the last input), screen locks and unlocks, suspends and resumes in
  # ~/.local/share/desk-tracker/events.sqlite; `desk-tracker events` prints
  # them and `desk-tracker report` adds up time per project per day. Idle,
  # lock and sleep come from swayidle's hooks, which run the recording in
  # the background so it never holds up locking or sleep.
  flake.homeModules.desk-tracker =
    {
      config,
      lib,
      options,
      pkgs,
      ...
    }:
    let
      cfg = config.services.desk-tracker;
      exe = lib.getExe cfg.package;
      dataDir = "${lib.removePrefix "${config.home.homeDirectory}/" config.xdg.dataHome}/desk-tracker";
    in
    {
      key = "swan-lake-common.modules.home.desk-tracker";

      imports = [ self.homeModules.swayidle ];

      options.services.desk-tracker = with lib; {
        enable = mkEnableOption "desk-tracker, the desk's attention event log";
        package = mkOption {
          type = types.package;
          default = self.packages.${pkgs.stdenv.hostPlatform.system}.desk-tracker;
        };
        idleThreshold = mkOption {
          type = types.ints.positive;
          default = 60;
          description = "Seconds without input after which an idle stretch is recorded, dated back to the last input. Independent of the dim and lock timeouts.";
        };
        systemdTarget = mkOption {
          type = types.str;
          default = config.wayland.systemd.target;
        };
      };

      config = lib.mkIf cfg.enable (
        lib.mkMerge [
          {
            home.packages = [ cfg.package ];

            services.swayidle.timeouts = [
              {
                timeout = cfg.idleThreshold;
                command = "${exe} event idle-start --idle-for ${toString cfg.idleThreshold} &";
                resumeCommand = "${exe} event idle-end &";
              }
            ];
            services.swayidle.binarin.hooks = {
              lockWatcher = "${exe} watch-lock";
              beforeSleep = [ "${exe} event suspend" ];
              afterResume = [ "${exe} event resume" ];
            };

            systemd.user.services.desk-tracker = {
              Install.WantedBy = [ cfg.systemdTarget ];
              Unit = {
                Description = "Record niri-desk project switches for desk-tracker";
                # niri-desk's socket is named after niri's.
                ConditionEnvironment = "NIRI_SOCKET";
                After = [ cfg.systemdTarget ];
                BindsTo = [ cfg.systemdTarget ];
              };
              Service = {
                Type = "simple";
                Restart = "always";
                RestartSec = 5;
                ExecStart = "${exe} daemon";
              };
            };
          }
          (lib.optionalAttrs (options ? impermanence) {
            impermanence.persist-directories = [ dataDir ];
          })
        ]
      );
    };
}
