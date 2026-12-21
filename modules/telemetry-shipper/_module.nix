# Ships the machine's journal and metrics to the fleet's ClickHouse with
# the OpenTelemetry Collector (services.opentelemetry-collector, the contrib
# distribution): the journald, hostmetrics and prometheus receivers and the
# clickhouse exporter over HTTP, into the OpenTelemetry schema's logs and
# metrics tables, which the server creates (the exporter's create_schema is
# off).
#
# Journald's fields are mapped to OpenTelemetry's semantic conventions:
# MESSAGE is the body, PRIORITY the severity, _HOSTNAME and the process's
# fields resource attributes, the rest log attributes named journald.<FIELD>.
# The unit, _SYSTEMD_UNIT, becomes the resource's service.name, and so the
# table's ServiceName.
#
# The exporter authenticates as `user`, by default the hostname, with the
# password in `passwordFile`; the server derives the stored sender from
# that user, so host.name is informational. The password reaches the
# Collector as a systemd credential, which the unit copies without its
# newline into its runtime directory for the configuration's file
# provider: it is in neither the Nix store nor the unit's environment.
#
# Metrics (`metrics.enable`) are scraped every `metrics.interval`: the
# hostmetrics receiver for the kernel's counters, and a node_exporter on
# loopback, owned by this module, for what hostmetrics lacks (pressure
# stall information, mdraid, btrfs, systemd units, and textfile metrics
# from scripts) and for the hardware sensors (hwmon), through the
# prometheus receiver. node_exporter skips a sensor it cannot read, where
# hostmetrics' hardware scraper fails the scrape and logs an error each
# time. The resource's service.name is the source, hostmetrics or
# node_exporter. Monotonic cumulative sums become deltas
# (cumulative_to_delta), so an increase over a window is the sum of its
# values; the first point after every start of the Collector is the
# baseline and is not sent. Of node_systemd_unit_state, only the points
# of units failed at the time are kept (state="failed" with the value 1):
# node_exporter has a series for each of a unit's five states, 0 but for
# the current one, so no failed units means no rows. Of node_hwmon_*, only
# the readings, alarms and faults are kept, with the series that name the
# chips and sensors; the limits and fan-control settings are constants.
#
# Batches go out every `batchTimeout` at the latest. The sending queue is
# on disk (file_storage in the state directory), blocks when full and
# retries for ever, and the journald receiver then retries too: an
# unreachable server loses nothing that the queue or the journal still
# has. The receiver keeps its journal cursor in the state directory, so a
# restart resumes where it stopped. Each signal's queue holds up to
# `queueBytes` of serialized records, which arrive with the time they
# were made, however late; its file shrinks again once the queue has
# drained (rebound compaction). The Collector runs as its own system user,
# so that a machine can mount a file system of its own at the state
# directory, `stateDirectory`, to keep the queue across reboots or off a
# small root.
#
# With `persistentQueue` off, the sending queues are in memory, still
# bounded by `queueBytes`, for a machine whose state directory cannot
# hold the queue's database (bbolt needs a shared, writable mmap). The
# records queued while the server is unreachable are then lost when the
# Collector stops or restarts; the journal cursor has moved past them, so
# the receiver does not read them again.
{
  config,
  lib,
  pkgs,
  ...
}:
let
  inherit (lib) mkOption types;
  cfg = config.swanLake.telemetryShipper;
  format = pkgs.formats.yaml { };

  credential = "clickhouse-password";
  # monitored's textfile directory and group, so that its producers write
  # into it unchanged.
  textfileDirectory = "/var/lib/prometheus-node-exporter-text-files";
  textfileGroup = "node-exporter-textfile";
  nodeExporter = config.services.prometheus.exporters.node;
  setResource = service: {
    metric_statements = [
      ''set(resource.attributes["service.name"], "${service}")''
      ''set(resource.attributes["host.name"], "${config.networking.hostName}")''
    ];
  };
  stateDirectory = "/var/lib/opentelemetry-collector";
  user = "opentelemetry-collector";
  forever = {
    enabled = true;
    max_elapsed_time = 0;
  };

  settings = password: {
    extensions = {
      "file_storage/journald" = {
        directory = "${stateDirectory}/journald";
        create_directory = true;
      };
    }
    // lib.optionalAttrs cfg.persistentQueue {
      "file_storage/queue" = {
        directory = "${stateDirectory}/queue";
        create_directory = true;
        # The database keeps the space it grew to; compacted once a queue
        # that grew past 100 MiB has drained below 10 MiB, and at start.
        compaction = {
          directory = "${stateDirectory}/queue-compaction";
          on_start = true;
          on_rebound = true;
          cleanup_on_start = true;
        };
      };
    };

    processors = lib.optionalAttrs cfg.metrics.enable {
      "transform/hostmetrics" = setResource "hostmetrics";
      "transform/node_exporter" = setResource "node_exporter";
      "filter/systemd_unit_state" = {
        error_mode = "ignore";
        metric_conditions = [
          ''metric.name == "node_systemd_unit_state" and (datapoint.attributes["state"] != "failed" or datapoint.value_double != 1.0)''
        ];
      };
      "filter/hwmon" = {
        error_mode = "ignore";
        metric_conditions = [
          ''IsMatch(metric.name, "^node_hwmon_") and not IsMatch(metric.name, "^node_hwmon_(chip_names|sensor_label|humidity|freq_freq_mhz|power_average_watt|[a-z]+_(celsius|volts|amps|rpm|watt|joule_total)|[a-z_]+_(alarm|fault)(_celsius)?)$")''
        ];
      };
      cumulative_to_delta = { };
    };

    receivers = {
      journald = {
        journalctl_path = "${config.systemd.package}/bin/journalctl";
        storage = "file_storage/journald";
        priority = cfg.priority;
        convert_to_semantic_conventions = true;
        retry_on_failure = forever;
        operators = [
          {
            type = "copy";
            from = ''attributes["journald._SYSTEMD_UNIT"]'';
            to = ''resource["service.name"]'';
            "if" = ''attributes["journald._SYSTEMD_UNIT"] != nil'';
          }
        ];
      };
    }
    // lib.optionalAttrs cfg.metrics.enable {
      host_metrics = {
        collection_interval = cfg.metrics.interval;
        scrapers = {
          cpu.metrics."system.cpu.utilization".enabled = true;
          load = { };
          memory.metrics = {
            "system.memory.utilization".enabled = true;
            "system.linux.memory.available".enabled = true;
          };
          paging = { };
          disk = { };
          # Virtual file systems, tmpfs among them, are left out by default;
          # the store is a read-only view of the file system under it.
          filesystem = {
            exclude_mount_points = {
              mount_points = [ "/nix/store" ];
              match_type = "strict";
            };
            metrics."system.filesystem.utilization".enabled = true;
          };
          network = { };
          processes = { };
          system = { };
        };
      };

      prometheus = {
        config.scrape_configs = [
          {
            job_name = "node_exporter";
            scrape_interval = cfg.metrics.interval;
            static_configs = [
              { targets = [ "${nodeExporter.listenAddress}:${toString nodeExporter.port}" ]; }
            ];
          }
        ];
      };
    };

    exporters.clickhouse = {
      inherit (cfg) endpoint database;
      username = cfg.user;
      inherit password;
      logs_table_name = cfg.logsTable;
      metrics_tables =
        lib.genAttrs
          [
            "gauge"
            "sum"
            "histogram"
            "exponential_histogram"
            "summary"
          ]
          (type: {
            name = "otel_metrics_${type}";
          });
      create_schema = false;
      async_insert = true;
      timeout = "30s";
      retry_on_failure = forever;
      sending_queue = {
        enabled = true;
        sizer = "bytes";
        queue_size = cfg.queueBytes;
        block_on_overflow = true;
        batch = {
          sizer = "items";
          flush_timeout = cfg.batchTimeout;
          min_size = 8192;
        };
      }
      // lib.optionalAttrs cfg.persistentQueue { storage = "file_storage/queue"; };
    }
    // lib.optionalAttrs (cfg.proxy != null) {
      connection_params.http_proxy = cfg.proxy;
    };

    service = {
      extensions = [ "file_storage/journald" ] ++ lib.optional cfg.persistentQueue "file_storage/queue";
      pipelines = {
        logs = {
          receivers = [ "journald" ];
          exporters = [ "clickhouse" ];
        };
      }
      // lib.optionalAttrs cfg.metrics.enable {
        "metrics/hostmetrics" = {
          receivers = [ "host_metrics" ];
          processors = [
            "transform/hostmetrics"
            "cumulative_to_delta"
          ];
          exporters = [ "clickhouse" ];
        };
        "metrics/node_exporter" = {
          receivers = [ "prometheus" ];
          processors = [
            "filter/systemd_unit_state"
            "filter/hwmon"
            "transform/node_exporter"
            "cumulative_to_delta"
          ];
          exporters = [ "clickhouse" ];
        };
      };
      # No listener for the Collector's own metrics.
      telemetry.metrics.level = "none";
      # Its own log goes to the journal, which it ships: no multi-line
      # stack trace with every warning.
      telemetry.logs.disable_stacktrace = true;
    };
  };

  # The credential, without the trailing newline that the file provider
  # would keep, in the unit's own runtime directory.
  passwordPath = "/run/opentelemetry-collector/${credential}";

  configFile = format.generate "telemetry-shipper.yaml" (settings "\${file:${passwordPath}}");

  # The file provider cannot read the credential at build time: the same
  # settings with a stand-in password.
  validated = pkgs.runCommand "telemetry-shipper-validated" { } ''
    ${lib.getExe cfg.package} validate --config=file:${format.generate "telemetry-shipper-check.yaml" (settings "stand-in")}
    touch $out
  '';
in
{
  options.swanLake.telemetryShipper = {
    enable = lib.mkEnableOption "shipping the journal and metrics to ClickHouse with the OpenTelemetry Collector";

    package = lib.mkPackageOption pkgs "opentelemetry-collector-contrib" { };

    endpoint = mkOption {
      type = types.strMatching "https?://.+";
      example = "http://telemetry.example.org:8123";
      description = "ClickHouse's HTTP interface.";
    };

    proxy = mkOption {
      type = types.nullOr types.str;
      default = null;
      example = "http://127.0.0.1:1055";
      description = ''
        An HTTP proxy that reaches the endpoint, such as a userspace
        tailscaled's; null to connect directly.
      '';
    };

    user = mkOption {
      type = types.str;
      default = config.networking.hostName;
      defaultText = lib.literalExpression "config.networking.hostName";
      description = "The ClickHouse user that inserts the rows.";
    };

    passwordFile = mkOption {
      type = types.str;
      example = "/run/secrets/telemetry-clickhouse-password";
      description = ''
        A file with the user's password, read by systemd as the unit's
        credential. A trailing newline is ignored.
      '';
    };

    database = mkOption {
      type = types.str;
      default = "telemetry";
      description = "The database of the logs and metrics tables.";
    };

    logsTable = mkOption {
      type = types.str;
      default = "otel_logs";
      description = "The logs table, in the OpenTelemetry schema.";
    };

    priority = mkOption {
      type = types.enum [
        "emerg"
        "alert"
        "crit"
        "err"
        "warning"
        "notice"
        "info"
        "debug"
      ];
      default = "info";
      description = "The least important journal priority that is shipped.";
    };

    batchTimeout = mkOption {
      type = types.str;
      default = "5s";
      description = "The longest a record waits in a batch before it is sent.";
    };

    queueBytes = mkOption {
      type = types.ints.positive;
      default = 1024 * 1024 * 1024;
      defaultText = lib.literalExpression "1024 * 1024 * 1024";
      description = ''
        The size of each signal's sending queue, in bytes of
        serialized log records or metric data points; the file on disk
        can take more. When the logs' is full, the receiver waits and the
        journal keeps the rest; when the metrics' is, the scrapes wait
        and are lost.
      '';
    };

    persistentQueue = mkOption {
      type = types.bool;
      default = true;
      description = ''
        Whether the sending queues are on disk, in the state directory,
        and so survive a restart of the Collector; off, they are in
        memory, and what they hold is lost when it stops.
      '';
    };

    stateDirectory = mkOption {
      type = types.str;
      readOnly = true;
      default = stateDirectory;
      description = ''
        The Collector's state: the journal cursor, and the sending queues
        with persistentQueue.
        A file system mounted there is the unit's (RequiresMountsFor).
      '';
    };

    metrics = {
      enable = lib.mkOption {
        type = types.bool;
        default = true;
        description = ''
          Whether to ship the host's metrics too, from hostmetrics and a
          node_exporter of this module's own on loopback. It replaces
          swanLake.exportMetrics, which cannot be on with it.
        '';
      };

      interval = mkOption {
        type = types.str;
        default = "10s";
        description = "How often the metrics are scraped.";
      };
    };
  };

  config = lib.mkIf cfg.enable {
    assertions = [
      {
        # Both would run the one node_exporter on :9100, with other collectors.
        assertion = !(cfg.metrics.enable && config.swanLake.exportMetrics.enable or false);
        message = "swanLake.telemetryShipper.metrics and swanLake.exportMetrics cannot both be enabled";
      }
    ];

    services.opentelemetry-collector = {
      enable = true;
      inherit (cfg) package;
      inherit configFile;
      validateConfigFile = false;
    };

    system.checks = [ validated ];

    users.users.${user} = {
      isSystemUser = true;
      group = user;
    };
    users.groups = {
      ${user} = { };
    }
    // lib.optionalAttrs cfg.metrics.enable { ${textfileGroup} = { }; };

    systemd.services.opentelemetry-collector.unitConfig.RequiresMountsFor = [ stateDirectory ];
    systemd.services.opentelemetry-collector.serviceConfig = {
      # A static user, so that a file system mounted at the state directory
      # needs no /var/lib/private around it. systemd moves the dynamic
      # user's directory there on the first start.
      DynamicUser = lib.mkForce false;
      User = user;
      Group = user;
      LoadCredential = [ "${credential}:${cfg.passwordFile}" ];
      RuntimeDirectory = "opentelemetry-collector";
      RuntimeDirectoryMode = "0700";
      UMask = "0077";
      ExecStartPre = [
        (pkgs.writeShellScript "telemetry-shipper-password" ''
          ${pkgs.coreutils}/bin/tr -d '\n' <"$CREDENTIALS_DIRECTORY/${credential}" >${passwordPath}
        '')
      ];
    };

    services.prometheus.exporters.node = lib.mkIf cfg.metrics.enable {
      enable = true;
      listenAddress = "127.0.0.1";
      port = 9100;
      # Only what hostmetrics lacks, and the hardware sensors. The
      # module's sandbox allows the D-Bus socket only for collectors listed
      # here, so systemd must be.
      enabledCollectors = [
        "pressure"
        "mdadm"
        "btrfs"
        "systemd"
        "textfile"
        "hwmon"
      ];
      extraFlags = [
        "--collector.disable-defaults"
        "--web.disable-exporter-metrics"
        "--collector.textfile.directory=${textfileDirectory}"
      ];
    };

    # As monitored's: a producer writes its own `<name>.prom` there
    # atomically (a temporary file in the directory, then a rename), with
    # the group as a supplementary group; setgid, so that every file is
    # readable under it.
    systemd.tmpfiles.settings.node-exporter-textfile = lib.mkIf cfg.metrics.enable {
      ${textfileDirectory}.d = {
        mode = "2775";
        user = "root";
        group = textfileGroup;
      };
    };
  };
}
