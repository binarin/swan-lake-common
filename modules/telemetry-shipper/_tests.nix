# Evaluation checks of the shipper's unit and the Collector's
# configuration. Building the test runs `otelcol validate` on it, with a
# stand-in password. The shipping itself is swan-lake's telemetry VM test,
# against its ClickHouse.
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

  service = cfg: cfg.systemd.services.opentelemetry-collector;

  cases = {
    unit = {
      actual = {
        credential = (service direct).serviceConfig.LoadCredential;
        runtimeDirectory = (service direct).serviceConfig.RuntimeDirectoryMode;
        package = direct.services.opentelemetry-collector.package.pname;
        validatedAtBuild = !direct.services.opentelemetry-collector.validateConfigFile;
        journal = (service direct).serviceConfig.SupplementaryGroups;
      };
      expected = {
        credential = [ "clickhouse-password:/run/secrets/telemetry-password" ];
        runtimeDirectory = "0700";
        package = "otelcol-contrib";
        validatedAtBuild = true;
        journal = [ "systemd-journal" ];
      };
    };

    disabled-is-inert = {
      actual =
        (nixos { swanLake.telemetryShipper.enable = lib.mkForce false; })
        .services.opentelemetry-collector.enable;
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
        checks = direct.system.checks ++ proxied.system.checks;
        direct = direct.services.opentelemetry-collector.configFile;
        proxied = proxied.services.opentelemetry-collector.configFile;
        password = "\${file:/run/opentelemetry-collector/clickhouse-password}";
        nativeBuildInputs = [ pkgs.yq-go ];
      }
      ''
        if [ -s "$reportPath" ]; then
          cat "$reportPath"
          exit 1
        fi
        expect() {
          local got
          got=$(yq -r "$2" "$1")
          if [ "$got" != "$3" ]; then
            echo "FAIL $1 $2: expected $3, got $got" >&2
            exit 1
          fi
        }
        e=.exporters.clickhouse
        expect "$direct" "$e.endpoint" http://telemetry.example.org:8123
        expect "$direct" "$e.username" shipper
        expect "$direct" "$e.password" "$password"
        expect "$direct" "$e.database" telemetry
        expect "$direct" "$e.logs_table_name" otel_logs
        expect "$direct" "$e.create_schema" false
        expect "$direct" "$e.sending_queue.storage" file_storage/queue
        expect "$direct" "$e.sending_queue.block_on_overflow" true
        expect "$direct" "$e.sending_queue.batch.flush_timeout" 5s
        expect "$direct" "$e.retry_on_failure.max_elapsed_time" 0
        expect "$direct" "$e.connection_params.http_proxy" null
        expect "$proxied" "$e.connection_params.http_proxy" http://127.0.0.1:1055
        expect "$direct" .receivers.journald.storage file_storage/journald
        expect "$direct" .receivers.journald.convert_to_semantic_conventions true
        expect "$direct" '.service.pipelines.logs.receivers | join(",")' journald
        echo "${toString (builtins.length (builtins.attrNames cases))} telemetry-shipper cases passed" > $out
      '';
}
