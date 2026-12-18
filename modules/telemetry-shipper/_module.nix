# Ships the machine's journal to the fleet's ClickHouse with Vector
# (services.vector): a journald source, a remap to the columns of the
# `logs` table, and a ClickHouse sink over HTTP.
#
# The sink authenticates as `user`, by default the hostname, with the
# password in `passwordFile`. The server derives the stored `host` from
# that user, so the rows carry no host of their own. The password reaches
# Vector as a systemd credential (LoadCredential), read through Vector's
# `directory` secret backend: it is in neither the Nix store nor the
# unit's environment.
#
# Batches go out every `batchTimeoutSecs` at the latest, through a disk
# buffer in Vector's state directory that blocks when full. A blocked sink
# makes the journald source stop reading, and the journal keeps the rest,
# so an unreachable server loses nothing that journald still has.
#
# Only the current boot is read. The journald source remembers its cursor
# in the state directory, so a restart resumes where it stopped.
{
  config,
  lib,
  ...
}:
let
  inherit (lib) mkOption types;
  cfg = config.swanLake.telemetryShipper;

  credential = "clickhouse-password";
  credentialsDirectory = "/run/credentials/vector.service";

  # Journald fields that have their own column, or that only duplicate
  # another field or describe the journal file.
  notInFields = [
    "timestamp"
    "message"
    "host"
    "source_type"
    "PRIORITY"
    "_SYSTEMD_UNIT"
    "__REALTIME_TIMESTAMP"
    "__MONOTONIC_TIMESTAMP"
    "_SOURCE_REALTIME_TIMESTAMP"
    "__SEQNUM"
    "__SEQNUM_ID"
  ];
in
{
  options.swanLake.telemetryShipper = {
    enable = lib.mkEnableOption "shipping the journal to ClickHouse with Vector";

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
      description = "The database of the logs table.";
    };

    logsTable = mkOption {
      type = types.str;
      default = "logs";
      description = ''
        The table of the journal's rows: ts, unit, priority, message and
        fields (a map of the other journald fields); host is the server's.
      '';
    };

    batchTimeoutSecs = mkOption {
      type = types.ints.positive;
      default = 5;
      description = "The longest a row waits in a batch before it is sent.";
    };

    bufferMaxBytes = mkOption {
      type = types.ints.between 268435488 (1024 * 1024 * 1024 * 1024);
      default = 268435488;
      description = ''
        The size of the sink's disk buffer, at least Vector's minimum of
        268435488 bytes.
      '';
    };
  };

  config = lib.mkIf cfg.enable {
    services.vector = {
      enable = true;
      journaldAccess = true;
      settings = {
        secret.credentials = {
          type = "directory";
          path = credentialsDirectory;
          remove_trailing_whitespace = true;
        };

        sources.journald = {
          type = "journald";
          current_boot_only = true;
        };

        transforms.journald_rows = {
          type = "remap";
          inputs = [ "journald" ];
          source = ''
            fields = filter(.) -> |key, _value| {
              !includes(${builtins.toJSON notInFields}, key)
            }
            row = {}
            row.ts = .timestamp
            row.unit = to_string(._SYSTEMD_UNIT) ?? ""
            row.priority = to_int(.PRIORITY) ?? 6
            row.message = to_string(.message) ?? encode_json(.message)
            row.fields = map_values(fields) -> |value| {
              to_string(value) ?? encode_json(value)
            }
            . = row
          '';
        };

        sinks.clickhouse_logs = {
          type = "clickhouse";
          inputs = [ "journald_rows" ];
          inherit (cfg) endpoint database;
          table = cfg.logsTable;
          auth = {
            strategy = "basic";
            inherit (cfg) user;
            password = "SECRET[credentials.${credential}]";
          };
          date_time_best_effort = true;
          compression = "gzip";
          batch.timeout_secs = cfg.batchTimeoutSecs;
          buffer = {
            type = "disk";
            max_size = cfg.bufferMaxBytes;
            when_full = "block";
          };
        }
        // lib.optionalAttrs (cfg.proxy != null) {
          proxy = {
            enabled = true;
            http = cfg.proxy;
            https = cfg.proxy;
          };
        };
      };
    };

    systemd.services.vector.serviceConfig.LoadCredential = [ "${credential}:${cfg.passwordFile}" ];
  };
}
