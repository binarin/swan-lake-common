{ ... }:
{
  # llama-swap (services.llama-swap, on its loopback port) in front of
  # llama.cpp's llama-server for the LLMs and whisper.cpp's whisper-server
  # for speech to text. The LLMs, `configurations`, run one at a time and
  # swap on demand. The whisper models, `whisper`, form a persistent group
  # beside them: loading an LLM does not unload them, and a transcription
  # does not unload the LLM.
  #
  # The model files are in `dir`, never in the Nix store. A model with a
  # `url` is fetched by llama-models-download while its file is missing; a
  # failed download fails nothing and leaves the file missing. A model
  # without one is put there by hand. A missing file fails only the model
  # that needs it, when it is asked for.
  flake.nixosModules.llama-swap =
    {
      config,
      lib,
      pkgs,
      ...
    }:
    let
      cfg = config.swanLake.llamaSwap;
      inherit (lib) mkOption types;

      llama-server = lib.getExe' cfg.llamaCpp "llama-server";
      whisper-server = lib.getExe' cfg.whisperCpp "whisper-server";
      modelPath = model: lib.escapeShellArg cfg.models.${model}.path;
      # llama-server's flags from settings: none for null or false, a bare
      # flag for true.
      flags =
        settings:
        lib.concatStringsSep " " (
          lib.mapAttrsToList (
            flag: value:
            if value == true then "--${flag}" else "--${flag} ${lib.escapeShellArg (toString value)}"
          ) (lib.filterAttrs (_: value: value != null && value != false) settings)
        );
      downloads = lib.filterAttrs (_: model: model.url != null) cfg.models;
    in
    {
      key = "swan-lake-common.modules.nixos.llama-swap";

      options.swanLake.llamaSwap = {
        enable = lib.mkEnableOption "llama-swap with llama-server and whisper-server models";
        dir = mkOption {
          type = types.str;
          default = "/var/lib/llama-models";
          description = "The directory of the model files.";
        };
        llamaCpp = mkOption {
          type = types.package;
          default = pkgs.bleeding-cuda.llama-cpp;
          defaultText = lib.literalExpression "pkgs.bleeding-cuda.llama-cpp";
          description = "llama.cpp, whose llama-server runs the LLMs.";
        };
        whisperCpp = mkOption {
          type = types.package;
          default = pkgs.bleeding-cuda.whisper-cpp;
          defaultText = lib.literalExpression "pkgs.bleeding-cuda.whisper-cpp";
          description = "whisper.cpp, whose whisper-server runs the whisper models.";
        };
        models = mkOption {
          default = { };
          description = "The model files, by name.";
          type = types.attrsOf (
            types.submodule (
              { config, ... }:
              {
                options = {
                  url = mkOption {
                    type = types.nullOr types.str;
                    default = null;
                    description = "Where llama-models-download fetches the file from; null for a file put there by hand.";
                  };
                  filename = mkOption {
                    type = types.str;
                    description = "The file's name in dir; the URL's last component by default.";
                  };
                  path = mkOption {
                    type = types.str;
                    readOnly = true;
                    default = "${cfg.dir}/${config.filename}";
                    defaultText = lib.literalExpression ''"''${dir}/''${filename}"'';
                    description = "The file.";
                  };
                };
                config.filename = lib.mkIf (config.url != null) (lib.mkDefault (baseNameOf config.url));
              }
            )
          );
        };
        configurations = mkOption {
          default = { };
          description = "The LLMs, by llama-swap's model ID: a model file and llama-server's flags.";
          type = types.attrsOf (
            types.submodule (
              { name, ... }:
              {
                options = {
                  model = mkOption {
                    type = types.str;
                    default = name;
                    description = "The name of its file in models.";
                  };
                  settings = mkOption {
                    default = { };
                    description = ''
                      llama-server's flags without their dashes, such as
                      ctx-size or cache-type-k; true for a flag without a
                      value, null or false for none.
                    '';
                    type = types.submodule {
                      freeformType = types.attrsOf (
                        types.nullOr (
                          types.oneOf [
                            types.bool
                            types.int
                            types.float
                            types.str
                          ]
                        )
                      );
                      options = {
                        ctx-size = mkOption {
                          type = types.int;
                          default = 4096;
                        };
                        temp = mkOption {
                          type = types.either types.number types.str;
                          default = 0.8;
                        };
                        top-p = mkOption {
                          type = types.either types.number types.str;
                          default = 0.9;
                        };
                        top-k = mkOption {
                          type = types.int;
                          default = 40;
                        };
                        min-p = mkOption {
                          type = types.either types.number types.str;
                          default = 0.0;
                        };
                        repeat-penalty = mkOption {
                          type = types.either types.number types.str;
                          default = 1.0;
                        };
                      };
                    };
                  };
                };
              }
            )
          );
        };
        whisper = mkOption {
          default = { };
          description = "The whisper models, by llama-swap's model ID, served at the OpenAI path /v1/audio/transcriptions.";
          type = types.attrsOf (
            types.submodule (
              { name, ... }:
              {
                options.model = mkOption {
                  type = types.str;
                  default = name;
                  description = "The name of its file in models.";
                };
              }
            )
          );
        };
      };

      config = lib.mkIf cfg.enable {
        assertions =
          lib.mapAttrsToList (id: c: {
            assertion = cfg.models ? ${c.model};
            message = "swanLake.llamaSwap: ${id}'s model ${c.model} is not in swanLake.llamaSwap.models";
          }) (cfg.configurations // cfg.whisper)
          ++ [
            {
              assertion = lib.intersectAttrs cfg.configurations cfg.whisper == { };
              message = "swanLake.llamaSwap: an ID is both an LLM and a whisper model";
            }
          ];

        systemd.tmpfiles.settings.llama-models.${cfg.dir}.d.mode = "0755";

        services.llama-swap = {
          enable = true;
          package = lib.mkDefault pkgs.bleeding-cuda.llama-swap;
          settings = {
            models =
              lib.mapAttrs (_: c: {
                cmd = "${llama-server} -m ${modelPath c.model} --port \${PORT} ${flags c.settings}";
              }) cfg.configurations
              # whisper-server's /health, llama-swap's default check,
              # answers 200 once the model is loaded.
              // lib.mapAttrs (_: w: {
                cmd = "${whisper-server} -m ${modelPath w.model} --host 127.0.0.1 --port \${PORT} --inference-path /v1/audio/transcriptions";
              }) cfg.whisper;
            # The LLMs stay in llama-swap's default group, which swaps and
            # is exclusive.
            routing.router.settings.groups = lib.mkIf (cfg.whisper != { }) {
              whisper = {
                persistent = true;
                swap = false;
                exclusive = false;
                members = lib.attrNames cfg.whisper;
              };
            };
          };
        };

        # Type exec, so that a slow or failing download holds up no boot or
        # deploy; it exits 0 whatever it fetched.
        systemd.services.llama-models-download = lib.mkIf (downloads != { }) {
          description = "Download of the missing model files";
          wantedBy = [ "multi-user.target" ];
          wants = [ "network-online.target" ];
          after = [
            "network-online.target"
            "systemd-tmpfiles-setup.service"
          ];
          path = [ pkgs.aria2 ];
          script = lib.concatMapStrings (model: ''
            if [[ ! -f ${lib.escapeShellArg model.path} ]]; then
              if aria2c --max-connection-per-server=4 --min-split-size=1M \
                --dir ${lib.escapeShellArg cfg.dir} --out ${lib.escapeShellArg "${model.filename}.tmp"} \
                ${lib.escapeShellArg model.url}; then
                mv ${lib.escapeShellArg "${model.path}.tmp"} ${lib.escapeShellArg model.path}
              else
                echo "cannot download ${model.filename} from ${model.url}" >&2
              fi
            fi
          '') (lib.attrValues downloads);
          serviceConfig = {
            Type = "exec";
            RemainAfterExit = true;
          };
        };
      };
    };
}
