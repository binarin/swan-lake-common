{ self, ... }:
let
  packageFn =
    {
      pkgs,
      writeShellApplication,
      wireplumber,
      pipewire,
      jq,
      libnotify,
      procps,
    }:
    writeShellApplication {
      name = "bt-headset-mic";
      runtimeInputs = [
        wireplumber
        pipewire
        jq
        libnotify
        procps
      ];
      text = builtins.readFile ./_bt-headset-mic;
      derivationArgs.postCheck = import ./_tests.nix {
        inherit pkgs;
        script = ./_bt-headset-mic;
      };
    };
in
{
  perSystem =
    { pkgs, self', ... }:
    {
      packages.bt-headset-mic = pkgs.callPackage packageFn { };
      tests.bt-headset-mic = self'.packages.bt-headset-mic;
    };

  # A waybar button that allows or forbids the mic of Bluetooth headsets for
  # every application; the script's header has the details. The mode lasts
  # across WirePlumber restarts and reboots.
  flake.homeModules.bt-headset-mic =
    {
      config,
      lib,
      options,
      pkgs,
      ...
    }:
    let
      cfg = config.services.bt-headset-mic;
      exe = lib.getExe cfg.package;
      signal = toString cfg.waybarSignal;
    in
    {
      key = "swan-lake-common.modules.home.bt-headset-mic";

      options.services.bt-headset-mic = with lib; {
        enable = mkEnableOption "the waybar toggle that allows or forbids Bluetooth headset mics";
        package = mkOption {
          type = types.package;
          default = self.packages.${pkgs.stdenv.hostPlatform.system}.bt-headset-mic;
        };
        waybarSignal = mkOption {
          type = types.ints.between 1 30;
          default = 8;
          description = "SIGRTMIN offset that makes waybar refresh the module; unique among waybar's modules.";
        };
      };

      config = lib.mkIf cfg.enable (
        lib.mkMerge [
          {
            home.packages = [ cfg.package ];

            # Runs on each WirePlumber start and restart. The session target
            # starts it at login and on a home-manager switch, which starts
            # only new units wanted by targets.
            systemd.user.services.bt-headset-mic = {
              Unit = {
                Description = "Allow or forbid Bluetooth headset mics as last chosen";
                Wants = [ "wireplumber.service" ];
                After = [ "wireplumber.service" ];
                PartOf = [ "wireplumber.service" ];
              };
              Service = {
                Type = "oneshot";
                RemainAfterExit = true;
                Environment = [ "BT_HEADSET_MIC_WAYBAR_SIGNAL=${signal}" ];
                ExecStart = "${exe} apply";
              };
              Install.WantedBy = [
                "wireplumber.service"
                config.wayland.systemd.target
              ];
            };

            programs.waybar.settings.mainBar = {
              modules-right = lib.mkBefore [ "custom/bt-headset-mic" ];
              "custom/bt-headset-mic" = {
                return-type = "json";
                exec = "${exe} waybar";
                interval = 30;
                signal = cfg.waybarSignal;
                on-click = "BT_HEADSET_MIC_WAYBAR_SIGNAL=${signal} ${exe} toggle";
              };
            };
          }
          (lib.optionalAttrs (options ? impermanence) {
            impermanence.persist-directories = [
              "${lib.removePrefix "${config.home.homeDirectory}/" config.xdg.stateHome}/bt-headset-mic"
            ];
          })
        ]
      );
    };
}
