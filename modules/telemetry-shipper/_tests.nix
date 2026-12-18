# Evaluation checks of the shipper's unit and Vector settings. Building the
# unit runs `vector validate` on the settings, the VRL remap included. The
# shipping itself is swan-lake's telemetry VM test, against its ClickHouse.
{
  pkgs,
  inputs,
  module,
}:
let
  inherit (pkgs) lib;

  nixos =
    extra:
    (inputs.nixpkgs.lib.nixosSystem {
      modules = [
        inputs.nixpkgs.nixosModules.readOnlyPkgs
        module
        {
          nixpkgs.pkgs = pkgs;
          boot.loader.grub.enable = false;
          fileSystems."/" = {
            device = "none";
            fsType = "tmpfs";
          };
          system.stateVersion = "26.05";
          networking.hostName = "shipper";
          swanLake.telemetryShipper = {
            enable = true;
            endpoint = "http://telemetry.example.org:8123";
            passwordFile = "/run/secrets/telemetry-password";
          };
        }
        extra
      ];
    }).config;

  direct = nixos { };
  proxied = nixos { swanLake.telemetryShipper.proxy = "http://127.0.0.1:1055"; };

  sink = cfg: cfg.services.vector.settings.sinks.clickhouse_logs;
  service = cfg: cfg.systemd.services.vector;

  cases = {
    sink = {
      actual = {
        inherit (sink direct)
          endpoint
          database
          table
          auth
          batch
          buffer
          ;
        proxy = (sink direct) ? proxy;
        credential = (service direct).serviceConfig.LoadCredential;
        secretDirectory = direct.services.vector.settings.secret.credentials.path;
        journal = (service direct).serviceConfig.SupplementaryGroups;
      };
      expected = {
        endpoint = "http://telemetry.example.org:8123";
        database = "telemetry";
        table = "logs";
        auth = {
          strategy = "basic";
          user = "shipper";
          password = "SECRET[credentials.clickhouse-password]";
        };
        batch.timeout_secs = 5;
        buffer = {
          type = "disk";
          max_size = 268435488;
          when_full = "block";
        };
        proxy = false;
        credential = [ "clickhouse-password:/run/secrets/telemetry-password" ];
        secretDirectory = "/run/credentials/vector.service";
        journal = "systemd-journal";
      };
    };

    proxied = {
      actual = (sink proxied).proxy;
      expected = {
        enabled = true;
        http = "http://127.0.0.1:1055";
        https = "http://127.0.0.1:1055";
      };
    };

    disabled-is-inert = {
      actual = (nixos { swanLake.telemetryShipper.enable = lib.mkForce false; }).services.vector.enable;
      expected = false;
    };
  };

  failures = lib.filterAttrs (_: c: c.actual != c.expected) cases;
  report = lib.concatStringsSep "\n" (
    lib.mapAttrsToList (name: c: ''
      FAIL ${name}
        expected: ${builtins.toJSON c.expected}
        actual:   ${builtins.toJSON c.actual}'') failures
  );
in
{
  telemetry-shipper =
    pkgs.runCommand "telemetry-shipper-tests"
      {
        passAsFile = [ "report" ];
        inherit report;
        units = map (cfg: cfg.systemd.units."vector.service".unit) [
          direct
          proxied
        ];
      }
      ''
        if [ -s "$reportPath" ]; then
          cat "$reportPath"
          exit 1
        fi
        echo "${toString (builtins.length (builtins.attrNames cases))} telemetry-shipper cases passed" > $out
      '';
}
