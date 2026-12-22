{ self, ... }:
{
  flake.nixosModules.swayidle =
    { ... }:
    {
      key = "swan-lake-common.modules.nixos.swayidle";

      security.pam.services.swaylock = { };
    };

  flake.homeModules.swayidle =
    {
      lib,
      pkgs,
      config,
      ...
    }:
    {
      key = "swan-lake-common.modules.home.swayidle";

      imports = [
        self.homeModules.stylix
      ];

      options = {
        services.swayidle.binarin = {
          brightness = {
            ac = {
              timeout = lib.mkOption {
                type = lib.types.int;
                default = 180;
                description = "Brightness dim timeout in seconds when on AC power";
              };
            };
            battery = {
              timeout = lib.mkOption {
                type = lib.types.int;
                default = 60;
                description = "Brightness dim timeout in seconds when on battery";
              };
            };
          };

          lock = {
            ac = {
              timeout = lib.mkOption {
                type = lib.types.int;
                default = 300;
                description = "Lock session timeout in seconds when on AC power";
              };
            };
            battery = {
              timeout = lib.mkOption {
                type = lib.types.int;
                default = 180;
                description = "Lock session timeout in seconds when on battery";
              };
            };
          };

          post-lock = {
            ac = {
              timeout = lib.mkOption {
                type = lib.types.int;
                default = 330;
                description = "Post-lock timeout in seconds when on AC power (powers off monitors)";
              };
            };
            battery = {
              timeout = lib.mkOption {
                type = lib.types.int;
                default = 200;
                description = "Post-lock timeout in seconds when on battery (suspends system)";
              };
            };
          };

          hooks = {
            lockWatcher = lib.mkOption {
              type = lib.types.nullOr lib.types.str;
              default = null;
              description = "Command started before swaylock with a pipe on its stdin: it reads the line `locked` once swaylock holds the lock, and end of file once swaylock has exited. Its failure does not affect locking.";
            };
            beforeSleep = lib.mkOption {
              type = lib.types.listOf lib.types.str;
              default = [ ];
              description = "Commands started in the background before suspend, after the lock request.";
            };
            afterResume = lib.mkOption {
              type = lib.types.listOf lib.types.str;
              default = [ ];
              description = "Commands started in the background after resume.";
            };
          };
        };
      };

      config =
        let
          cfg = config.services.swayidle.binarin;

          # Wrapper that handles both DDC monitors (via ddcutil) and laptop
          # displays; from the configuration's pkgs, for its niri.
          brightnessctl-wrapper = pkgs.callPackage ../packages/_brightnessctl-wrapper.nix {
            niri = pkgs.niri-patched;
          };

          # Helper to create a wrapper script that runs a command only on AC power
          onAcPower =
            name: command:
            pkgs.writeShellApplication {
              name = "on-ac-power-${name}";
              runtimeInputs = [ pkgs.systemd ];
              text = ''
                # systemd-ac-power exits with 0 if on AC power, non-zero if on battery
                if systemd-ac-power; then
                  ${command}
                fi
              '';
            };

          # Helper to create a wrapper script that runs a command only on battery power
          onBatteryPower =
            name: command:
            pkgs.writeShellApplication {
              name = "on-battery-power-${name}";
              runtimeInputs = [ pkgs.systemd ];
              text = ''
                # systemd-ac-power exits with 0 if on AC power, non-zero if on battery
                if ! systemd-ac-power; then
                  ${command}
                fi
              '';
            };

          doSessionLock = pkgs.writeShellApplication {
            name = "do-session-lock";
            runtimeInputs = [
              config.programs.emacs.package
              pkgs.coreutils
              config.programs.swaylock.package
            ];
            # swayidle blocks its event loop until this script exits, and
            # emacsclient waits for as long as Emacs is busy: lock first, and
            # clock out in the background with a time limit.
            text =
              if cfg.hooks.lockWatcher == null then
                ''
                  ${swaylockCommand}
                  ${clockOut}
                ''
              else
                # swaylock inherits fd 3 and holds it until it exits, after
                # --daemonize too, so the watcher's end of file is the unlock.
                # A watcher that is gone only leaves a pipe nobody reads, and
                # swaylock never writes to it; the echo runs in a subshell so
                # that its SIGPIPE cannot end this script.
                ''
                  exec 3> >(exec ${cfg.hooks.lockWatcher}) || true
                  ${swaylockCommand}
                  (echo locked >&3) 2>/dev/null || true
                  exec 3>&-
                  ${clockOut}
                '';
          };
          swaylockCommand = "swaylock --show-failed-attempts --daemonize --show-keyboard-layout --indicator-caps-lock";
          clockOut = ''(timeout 30 emacsclient -n -a true --eval "(b/clock-out-on-screen-lock)" || true) &'';

          beforeSleep =
            let
              lockSession = "${lib.getExe' pkgs.systemd "loginctl"} lock-session";
            in
            if cfg.hooks.beforeSleep == [ ] then
              lockSession
            else
              lib.getExe (
                pkgs.writeShellApplication {
                  name = "before-sleep";
                  text = ''
                    status=0
                    ${lockSession} || status=$?
                    ${lib.concatMapStrings (c: "(${c}) &\n") cfg.hooks.beforeSleep}
                    exit "$status"
                  '';
                }
              );

          afterResume =
            let
              powerOn = "${lib.getExe pkgs.niri-patched} msg action power-on-monitors";
            in
            if cfg.hooks.afterResume == [ ] then
              powerOn
            else
              lib.getExe (
                pkgs.writeShellApplication {
                  name = "after-resume";
                  text = ''
                    ${lib.concatMapStrings (c: "(${c}) &\n") cfg.hooks.afterResume}
                    exec ${powerOn}
                  '';
                }
              );

          # Wrapped commands for brightness control (using wrapper for DDC monitor support)
          dimBrightnessAc = onAcPower "br-10" "${lib.getExe brightnessctl-wrapper} -s s 10%";
          dimBrightnessBattery = onBatteryPower "br-10" "${lib.getExe brightnessctl-wrapper} -s s 10%";

          # Wrapped commands for lock
          lockAc = onAcPower "lock-session" "${lib.getExe' pkgs.systemd "loginctl"} lock-session";
          lockBattery = onBatteryPower "lock-session" "${lib.getExe' pkgs.systemd "loginctl"} lock-session";

          # Wrapped commands for post-lock actions
          postLockAc = onAcPower "niri-dpms-off" "${lib.getExe pkgs.niri-patched} msg action power-off-monitors";
          postLockBattery = onBatteryPower "suspend" "${lib.getExe' pkgs.systemd "systemctl"} suspend";
        in
        {

          stylix.targets.swaylock.enable = true;
          programs.swaylock.enable = true;

          services.swayidle = {
            enable = true;
            extraArgs = [
              "-w"
              "-d"
            ];
            events = {
              before-sleep = beforeSleep;
              after-resume = afterResume;
              lock = "${lib.getExe doSessionLock}";
            };
            timeouts = [
              # Brightness dimming - AC power
              {
                timeout = cfg.brightness.ac.timeout;
                command = "${lib.getExe dimBrightnessAc}";
                resumeCommand = "${lib.getExe brightnessctl-wrapper} -r";
              }
              # Brightness dimming - Battery power
              {
                timeout = cfg.brightness.battery.timeout;
                command = "${lib.getExe dimBrightnessBattery}";
                resumeCommand = "${lib.getExe brightnessctl-wrapper} -r";
              }
              # Lock session - AC power
              {
                timeout = cfg.lock.ac.timeout;
                command = "${lib.getExe lockAc}";
              }
              # Lock session - Battery power
              {
                timeout = cfg.lock.battery.timeout;
                command = "${lib.getExe lockBattery}";
              }
              # Post-lock action - AC power
              {
                timeout = cfg.post-lock.ac.timeout;
                command = "${lib.getExe postLockAc}";
              }
              # Post-lock action - Battery power
              {
                timeout = cfg.post-lock.battery.timeout;
                command = "${lib.getExe postLockBattery}";
              }
            ];
          };
        };
    };

}
