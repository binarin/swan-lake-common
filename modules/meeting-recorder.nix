{ self, ... }:
let
  # meeting-recorder uses niri-desk's library (protocol, socket path) through
  # a path dependency, so its source holds both crates.
  packageFn =
    {
      lib,
      rustPlatform,
      makeWrapper,
      pipewire,
      age,
      age-plugin-yubikey,
      libnotify,
      curl,
      ffmpeg-headless,
      systemd,
    }:
    rustPlatform.buildRustPackage {
      pname = "meeting-recorder";
      version = "0.1.0";
      src = lib.fileset.toSource {
        root = ../tools;
        fileset = lib.fileset.unions [
          ../tools/niri-desk
          ../tools/meeting-recorder
        ];
      };
      cargoRoot = "meeting-recorder";
      buildAndTestSubdir = "meeting-recorder";
      cargoLock.lockFile = ../tools/meeting-recorder/Cargo.lock;
      nativeBuildInputs = [ makeWrapper ];
      # The build runs the unit tests in src/; tests.meeting-recorder runs fmt
      # and clippy.
      cargoTestFlags = [ "--bins" ];
      # age-plugin-yubikey only computes the stanza for a YubiKey recipient;
      # encrypting needs no key. systemctl comes last so the session's own
      # one wins.
      postFixup = ''
        wrapProgram $out/bin/meeting-recorder \
          --prefix PATH : ${
            lib.makeBinPath [
              pipewire
              age
              age-plugin-yubikey
              libnotify
              curl
              ffmpeg-headless
            ]
          } \
          --suffix PATH : ${lib.makeBinPath [ systemd ]}
      '';
      meta.mainProgram = "meeting-recorder";
    };
in
{
  perSystem =
    { pkgs, self', ... }:
    {
      packages.meeting-recorder = pkgs.callPackage packageFn { };
      tests.meeting-recorder = self'.packages.meeting-recorder.overrideAttrs (old: {
        nativeCheckInputs = (old.nativeCheckInputs or [ ]) ++ [
          pkgs.rustfmt
          pkgs.clippy
        ];
        checkPhase = ''
          runHook preCheck
          cd meeting-recorder
          cargo fmt --check
          cargo clippy --all-targets -- -D warnings
          cd ..
          runHook postCheck
        '';
      });

      # tools/meeting-recorder/.envrc enters it.
      devShells.meeting-recorder = pkgs.mkShell {
        inputsFrom = [ self'.packages.meeting-recorder ];
        packages = with pkgs; [
          rust-analyzer
          clippy
          rustfmt
        ];
      };
    };

  # Records a meeting on a hotkey: the mic and the remote side as one
  # two-channel file on tmpfs, tagged with niri-desk's project, waiting for
  # transcription; kept audio is also encrypted into storeDir. The waybar
  # module shows the recording and toggles its keep flag on click. The
  # transcriber unit sends the queue to whisper and writes transcripts into
  # transcriber.transcriptDir.
  # tools/meeting-recorder/README.md has the details and both queues' formats.
  #
  # niri's config.kdl includes meeting-recorder.kdl, so this module writes
  # it whether enabled or not.
  flake.homeModules.meeting-recorder =
    {
      config,
      lib,
      options,
      pkgs,
      ...
    }:
    let
      cfg = config.services.meeting-recorder;
      exe = lib.getExe cfg.package;
      bind =
        key: title: args:
        lib.optionalString (key != null) ''
          ${key} hotkey-overlay-title="${title}" { spawn ${
            lib.concatMapStringsSep " " builtins.toJSON ([ exe ] ++ args)
          }; }
        '';
      binds =
        bind cfg.keys.toggle "Meeting recording: start/stop" [ "toggle" ]
        + bind cfg.keys.keep "Meeting recording: keep/discard audio" [
          "keep"
          "toggle"
        ];
      homePrefix = "${config.home.homeDirectory}/";
    in
    {
      key = "swan-lake-common.modules.home.meeting-recorder";

      options.services.meeting-recorder = with lib; {
        enable = mkEnableOption "meeting-recorder, hotkey recording of meetings";
        package = mkOption {
          type = types.package;
          default = self.packages.${pkgs.stdenv.hostPlatform.system}.meeting-recorder;
        };
        keep = mkOption {
          type = types.bool;
          default = true;
          description = "Keep flag of a new recording; it can be changed until the recording leaves the queue.";
        };
        ageRecipients = mkOption {
          type = types.listOf types.str;
          default = [ ];
          description = "age recipients (public keys) that kept audio is encrypted to.";
        };
        echoCancel = mkOption {
          type = types.enum [
            "auto"
            "on"
            "off"
          ];
          default = "auto";
          description = "Echo cancellation of the recorded mic. auto: on unless the default output is a headset or headphones.";
        };
        sampleRate = mkOption {
          type = types.ints.positive;
          default = 48000;
        };
        storeDir = mkOption {
          type = types.str;
          default = "${config.xdg.dataHome}/meeting-recorder";
          description = "Where kept audio goes, encrypted, with plaintext metadata beside it.";
        };
        keys = {
          toggle = mkOption {
            type = types.nullOr types.str;
            default = "Mod+Shift+M";
            description = "niri key that starts or stops a recording; null for none.";
          };
          keep = mkOption {
            type = types.nullOr types.str;
            default = "Mod+Ctrl+M";
            description = "niri key that toggles the keep flag of the current or latest recording; null for none.";
          };
        };
        systemdTarget = mkOption {
          type = types.str;
          default = config.wayland.systemd.target;
        };
        transcriber = {
          enable = mkOption {
            type = types.bool;
            default = true;
            description = "Transcribe the recordings; without it they wait on tmpfs until logout.";
          };
          url = mkOption {
            type = types.str;
            default = "https://llm-runner.lynx-lizard.ts.net";
            description = "Base URL of the OpenAI-compatible whisper server that meeting audio is sent to.";
          };
          model = mkOption {
            type = types.str;
            default = "whisper-large-v3-turbo";
          };
          languages = mkOption {
            type = types.listOf types.str;
            default = [ "en" ];
            description = "Meeting languages of a project not in projectLanguages. One is passed to whisper; with several, whisper detects the language.";
          };
          projectLanguages = mkOption {
            type = types.attrsOf (types.listOf types.str);
            default = { };
            example = {
              work = [ "en" ];
            };
            description = "Meeting languages by niri-desk project.";
          };
          transcriptDir = mkOption {
            type = types.str;
            default = "${config.xdg.dataHome}/meeting-transcripts";
            description = "The transcript queue: a directory per recording.";
          };
          chunkSeconds = mkOption {
            type = types.ints.between 60 1800;
            default = 600;
            description = "Audio goes to whisper in pieces of about this length, cut at a pause, as 16 kHz mono WAV: 32 kB per second, plus 30 seconds' slack, must fit the server's upload limit.";
          };
          graceSeconds = mkOption {
            type = types.ints.unsigned;
            default = 300;
            description = "A stopped recording waits this long before it is transcribed, so its keep flag can still be changed; waybar counts it down.";
          };
        };
      };

      config = lib.mkMerge [
        {
          xdg.configFile."niri/meeting-recorder.kdl".text =
            if cfg.enable then "binds {\n${binds}}\n" else "// services.meeting-recorder is disabled.\n";
        }
        (lib.mkIf cfg.enable (
          lib.mkMerge [
            {
              assertions = [
                {
                  assertion = cfg.ageRecipients != [ ];
                  message = "services.meeting-recorder.ageRecipients: kept audio needs a recipient to be encrypted to.";
                }
              ];

              home.packages = [ cfg.package ];

              xdg.configFile."meeting-recorder/config.json".text = builtins.toJSON {
                inherit (cfg) keep;
                recipients = cfg.ageRecipients;
                echo_cancel = cfg.echoCancel;
                sample_rate = cfg.sampleRate;
                store_dir = cfg.storeDir;
                unit = "meeting-recorder";
                transcriber = {
                  inherit (cfg.transcriber) url model languages;
                  project_languages = cfg.transcriber.projectLanguages;
                  transcript_dir = cfg.transcriber.transcriptDir;
                  chunk_secs = cfg.transcriber.chunkSeconds;
                  grace_secs = cfg.transcriber.graceSeconds;
                };
              };

              # One instance per recording, named by its id; stopping it ends
              # the recording. KillMode=mixed lets the main process stop
              # pw-record cleanly and then encrypt kept audio.
              systemd.user.services."meeting-recorder@" = {
                Unit = {
                  Description = "Meeting recording %i";
                  PartOf = [ cfg.systemdTarget ];
                };
                Service = {
                  Type = "simple";
                  ExecStart = "${exe} capture %i";
                  KillMode = "mixed";
                  TimeoutStopSec = "5min";
                };
              };

              systemd.user.services.meeting-transcriber = lib.mkIf cfg.transcriber.enable {
                Unit = {
                  Description = "Transcribe recorded meetings";
                  PartOf = [ cfg.systemdTarget ];
                  After = [ cfg.systemdTarget ];
                };
                Service = {
                  Type = "simple";
                  ExecStart = "${exe} transcribe";
                  Restart = "on-failure";
                  RestartSec = "30s";
                };
                Install.WantedBy = [ cfg.systemdTarget ];
              };

              programs.waybar.settings.mainBar = {
                modules-right = lib.mkBefore [ "custom/meeting-recorder" ];
                "custom/meeting-recorder" = {
                  return-type = "json";
                  exec = "${exe} waybar";
                  on-click = "${exe} keep toggle";
                };
              };
            }
            (lib.optionalAttrs (options ? impermanence) {
              impermanence.persist-directories = map (lib.removePrefix homePrefix) (
                lib.filter (lib.hasPrefix homePrefix) (
                  [ cfg.storeDir ] ++ lib.optional cfg.transcriber.enable cfg.transcriber.transcriptDir
                )
              );
            })
          ]
        ))
      ];
    };
}
