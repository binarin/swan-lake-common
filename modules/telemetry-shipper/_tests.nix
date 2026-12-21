# Evaluation checks of the shipper's units and the Collector's
# configuration, and of its refusal to run beside monitored's metrics.
# Building the test runs `otelcol validate` on it, with a stand-in
# password. The shipping itself is swan-lake's telemetry VM test,
# against its ClickHouse.
{
  pkgs,
  inputs,
  module,
  monitored,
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
  logsOnly = nixos { swanLake.telemetryShipper.metrics.enable = false; };
  inMemory = nixos {
    swanLake.telemetryShipper = {
      persistentQueue = false;
      queueBytes = 64 * 1024 * 1024;
    };
  };
  withMonitored =
    exportMetrics:
    nixos {
      imports = [ monitored ];
      swanLake.exportMetrics = {
        enable = exportMetrics;
        remoteWriteUrl = "http://192.0.2.1:8428/api/v1/write";
      };
    };
  failedAssertions = cfg: map (a: a.message) (lib.filter (a: !a.assertion) cfg.assertions);
  nodeExporter = cfg: cfg.systemd.services.prometheus-node-exporter;

  service = cfg: cfg.systemd.services.opentelemetry-collector;

  cases = {
    unit = {
      actual = {
        credential = (service direct).serviceConfig.LoadCredential;
        runtimeDirectory = (service direct).serviceConfig.RuntimeDirectoryMode;
        package = direct.services.opentelemetry-collector.package.pname;
        validatedAtBuild = !direct.services.opentelemetry-collector.validateConfigFile;
        journal = (service direct).serviceConfig.SupplementaryGroups;
        user = (service direct).serviceConfig.User;
        dynamicUser = (service direct).serviceConfig.DynamicUser;
        systemUser = direct.users.users.opentelemetry-collector.isSystemUser;
        mounts = (service direct).unitConfig.RequiresMountsFor;
      };
      expected = {
        credential = [ "clickhouse-password:/run/secrets/telemetry-password" ];
        runtimeDirectory = "0700";
        package = "otelcol-contrib";
        validatedAtBuild = true;
        journal = [ "systemd-journal" ];
        user = "opentelemetry-collector";
        dynamicUser = false;
        systemUser = true;
        mounts = [ "/var/lib/opentelemetry-collector" ];
      };
    };

    # On loopback only, with the default collectors off, and the D-Bus
    # socket that the systemd collector needs allowed by the sandbox.
    node-exporter =
      let
        unit = nodeExporter direct;
      in
      {
        actual = {
          loopback = lib.hasInfix "--web.listen-address 127.0.0.1:9100" unit.serviceConfig.ExecStart;
          noDefaults = lib.hasInfix "--collector.disable-defaults" unit.serviceConfig.ExecStart;
          dbus = lib.elem "AF_UNIX" unit.serviceConfig.RestrictAddressFamilies;
          hwmon = lib.hasInfix "--collector.hwmon " unit.serviceConfig.ExecStart;
        };
        expected = {
          loopback = true;
          noDefaults = true;
          dbus = true;
          hwmon = true;
        };
      };

    logs-only = {
      actual = logsOnly.services.prometheus.exporters.node.enable;
      expected = false;
    };

    # monitored imported but off: the shipper's node_exporter alone.
    monitored-off = {
      actual = {
        assertions = failedAssertions (withMonitored false);
        nodeExporter = (withMonitored false).services.prometheus.exporters.node.enable;
      };
      expected = {
        assertions = [ ];
        nodeExporter = true;
      };
    };

    monitored-on-conflicts = {
      actual = failedAssertions (withMonitored true);
      expected = [
        "swanLake.telemetryShipper.metrics and swanLake.exportMetrics cannot both be enabled"
      ];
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
        checks =
          direct.system.checks ++ proxied.system.checks ++ logsOnly.system.checks ++ inMemory.system.checks;
        direct = direct.services.opentelemetry-collector.configFile;
        proxied = proxied.services.opentelemetry-collector.configFile;
        logsOnly = logsOnly.services.opentelemetry-collector.configFile;
        inMemory = inMemory.services.opentelemetry-collector.configFile;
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
        expect "$direct" "$e.sending_queue.sizer" bytes
        expect "$direct" "$e.sending_queue.queue_size" 1073741824
        expect "$direct" "$e.sending_queue.batch.sizer" items
        expect "$direct" '.extensions["file_storage/queue"].compaction.on_rebound' true
        expect "$direct" '.extensions["file_storage/queue"].compaction.directory' /var/lib/opentelemetry-collector/queue-compaction
        expect "$direct" "$e.retry_on_failure.max_elapsed_time" 0
        expect "$direct" "$e.connection_params.http_proxy" null
        expect "$proxied" "$e.connection_params.http_proxy" http://127.0.0.1:1055
        expect "$direct" .receivers.journald.storage file_storage/journald
        expect "$direct" .receivers.journald.convert_to_semantic_conventions true
        expect "$direct" '.service.pipelines.logs.receivers | join(",")' journald
        expect "$direct" "$e.metrics_tables.sum.name" otel_metrics_sum
        expect "$direct" "$e.metrics_tables.exponential_histogram.name" otel_metrics_exponential_histogram
        h=.receivers.host_metrics
        expect "$direct" "$h.collection_interval" 10s
        expect "$direct" "$h.scrapers.hardware" null
        expect "$direct" "$h.scrapers | keys | sort | join(\",\")" cpu,disk,filesystem,load,memory,network,paging,processes,system
        expect "$direct" "$h.scrapers.memory.metrics[\"system.linux.memory.available\"].enabled" true
        expect "$direct" "$h.scrapers.filesystem.metrics[\"system.filesystem.utilization\"].enabled" true
        expect "$direct" "$h.scrapers.cpu.metrics[\"system.cpu.utilization\"].enabled" true
        expect "$direct" '.receivers.prometheus.config.scrape_configs[0].static_configs[0].targets[0]' 127.0.0.1:9100
        expect "$direct" '.processors["transform/hostmetrics"].metric_statements[0]' 'set(resource.attributes["service.name"], "hostmetrics")'
        expect "$direct" '.processors["transform/node_exporter"].metric_statements[0]' 'set(resource.attributes["service.name"], "node_exporter")'
        expect "$direct" '.service.pipelines["metrics/hostmetrics"].processors | join(",")' transform/hostmetrics,cumulative_to_delta
        expect "$direct" '.service.pipelines["metrics/node_exporter"].processors | join(",")' filter/systemd_unit_state,filter/hwmon,transform/node_exporter,cumulative_to_delta
        expect "$direct" .service.telemetry.logs.disable_stacktrace true
        expect "$logsOnly" '.service.pipelines | keys | join(",")' logs
        expect "$logsOnly" '.receivers | keys | join(",")' journald
        expect "$inMemory" "$e.sending_queue.storage" null
        expect "$inMemory" "$e.sending_queue.sizer" bytes
        expect "$inMemory" "$e.sending_queue.queue_size" 67108864
        expect "$inMemory" '.extensions | keys | join(",")' file_storage/journald
        expect "$inMemory" '.service.extensions | join(",")' file_storage/journald
        expect "$inMemory" .receivers.journald.storage file_storage/journald
        echo "${toString (builtins.length (builtins.attrNames cases))} telemetry-shipper cases passed" > $out
      '';
}
