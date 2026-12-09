# A second tailnet on a machine whose first one is services.tailscale in
# kernel mode: another tailscaled, with --tun=userspace-networking, its own
# state directory, socket and UDP port. Two kernel-mode tailscaleds clash
# (both use routing table 52, the same `ip rule` priorities and fwmark bits,
# and each one's cleanup removes the other's rules); a userspace one makes
# no interface, routes, rules, firewall rules or DNS settings, so the two
# leave each other alone.
#
# Programs reach the second tailnet through its proxy on loopback, one
# port that speaks both HTTP (CONNECT and plain) and SOCKS5: `HTTPS_PROXY`
# for CLIs and gRPC clients, a PAC rule for browsers. Its names resolve in
# tailscaled, through the tailnet's MagicDNS names and extra records.
#
# The node keeps its shields up (`--shields-up`), so other nodes can open
# no connection to it. In userspace mode tailscaled forwards a connection
# to the node's own tailnet address to 127.0.0.1, which would let them
# reach the machine's loopback services, the proxy among them, and so the
# machine's networks as the machine.
#
# For an instance named NAME: units tailscaled-NAME and
# tailscaled-NAME-autoconnect, user and group tailscaled-NAME, state in
# /var/lib/tailscale-NAME, socket /run/tailscale-NAME/tailscaled.sock, and
# `tailscale-NAME`, the tailscale CLI for that socket. Only root (and the
# instance's user) can change the instance; other users can only read it.
{
  config,
  lib,
  pkgs,
  ...
}:
let
  inherit (lib) mkOption types;
  cfg = config.swanLake.userspaceTailnet;

  unit = "tailscaled-${cfg.name}";
  stateDirectory = "tailscale-${cfg.name}";
  socketPath = "/run/${stateDirectory}/tailscaled.sock";
  proxyAddress = "127.0.0.1:${toString cfg.proxyPort}";

  cli = pkgs.writeShellScriptBin "tailscale-${cfg.name}" ''
    exec ${lib.getExe' cfg.package "tailscale"} --socket=${socketPath} "$@"
  '';

  upFlags = [
    "--login-server=${cfg.loginServer}"
    "--auth-key=file:${cfg.authKeyFile}"
    "--timeout=60s"
    "--shields-up"
  ];
  tagsJSON = builtins.toJSON (lib.sort lib.lessThan cfg.tags);
in
{
  options.swanLake.userspaceTailnet = {
    enable = lib.mkEnableOption "a second tailnet, as a userspace tailscaled";

    name = mkOption {
      type = types.str;
      example = "sl";
      description = ''
        The instance's name, in its units, user, directories and CLI
        (`tailscale-NAME`). Lower-case letters, digits and `-`.
      '';
    };

    package = lib.mkPackageOption pkgs "tailscale" { };

    loginServer = mkOption {
      type = types.str;
      example = "https://headscale.example.org";
      description = "The tailnet's control server URL (`tailscale up --login-server`).";
    };

    authKeyFile = mkOption {
      type = types.str;
      example = "/run/secrets/userspace-tailnet-auth-key";
      description = ''
        A file with the one-time key that enrols the node, read by root.
        It is used while the node is logged out; a logged-in node ignores
        it.
      '';
    };

    tags = mkOption {
      type = types.listOf types.str;
      default = [ ];
      example = [ "tag:deploy-starter" ];
      description = ''
        The node's tags. They come from its one-time key, made with them:
        Headscale refuses tags that a node advertises when it enrols with a
        key. Empty: an untagged node of the key's user. When the running
        node's tags differ, the autoconnect service logs it out and fails,
        and says so; the node is then off the tailnet until it enrols
        again with a key for these tags.
      '';
    };

    port = mkOption {
      type = types.port;
      default = 41642;
      description = ''
        UDP port for the tunnel's traffic. It must differ from
        services.tailscale.port.
      '';
    };

    proxyPort = mkOption {
      type = types.port;
      default = 1055;
      description = "TCP port on 127.0.0.1 of the HTTP and SOCKS5 proxy into the tailnet.";
    };

    proxyUrl = mkOption {
      type = types.str;
      readOnly = true;
      default = "http://${proxyAddress}";
      defaultText = lib.literalExpression ''"http://127.0.0.1:''${toString proxyPort}"'';
      description = "The proxy's URL, for `HTTPS_PROXY` and PAC files.";
    };

    socketPath = mkOption {
      type = types.str;
      readOnly = true;
      default = socketPath;
      defaultText = lib.literalExpression ''"/run/tailscale-''${name}/tailscaled.sock"'';
      description = "The instance's LocalAPI socket.";
    };
  };

  config = lib.mkIf cfg.enable {
    assertions = [
      {
        assertion = builtins.match "[a-z0-9][a-z0-9-]*" cfg.name != null;
        message = "swanLake.userspaceTailnet.name `${cfg.name}` must be lower-case letters, digits and `-`";
      }
      {
        assertion = lib.all (lib.hasPrefix "tag:") cfg.tags;
        message = "swanLake.userspaceTailnet.tags must all start with `tag:`: ${builtins.toJSON cfg.tags}";
      }
      {
        assertion = lib.hasPrefix "https://" cfg.loginServer || lib.hasPrefix "http://" cfg.loginServer;
        message = "swanLake.userspaceTailnet.loginServer `${cfg.loginServer}` must be an http(s) URL";
      }
      {
        assertion =
          cfg.port != 0 && !(config.services.tailscale.enable && config.services.tailscale.port == cfg.port);
        message = "swanLake.userspaceTailnet.port ${toString cfg.port} must be fixed and differ from services.tailscale.port";
      }
    ];

    environment.systemPackages = [ cli ];

    users.users.${unit} = {
      isSystemUser = true;
      group = unit;
    };
    users.groups.${unit} = { };

    # Without --cleanup before and after, unlike the stock unit: in kernel
    # mode it removes the routes and rules that services.tailscale's
    # tailscaled set up.
    systemd.services.${unit} = {
      description = "Tailscale, userspace instance ${cfg.name}";
      after = [ "network-online.target" ];
      wants = [ "network-online.target" ];
      wantedBy = [ "multi-user.target" ];
      serviceConfig = {
        Type = "notify";
        ExecStart = lib.escapeShellArgs [
          (lib.getExe' cfg.package "tailscaled")
          "--tun=userspace-networking"
          "--statedir=/var/lib/${stateDirectory}"
          "--socket=${socketPath}"
          "--port=${toString cfg.port}"
          "--socks5-server=${proxyAddress}"
          "--outbound-http-proxy-listen=${proxyAddress}"
          # Its logs would go to Tailscale Inc., which serves no other
          # control server.
          "--no-logs-no-support"
        ];
        Restart = "on-failure";
        User = unit;
        Group = unit;
        StateDirectory = stateDirectory;
        StateDirectoryMode = "0700";
        RuntimeDirectory = stateDirectory;
        RuntimeDirectoryMode = "0755";
        UMask = "0077";

        # Userspace networking needs no privileges.
        CapabilityBoundingSet = "";
        NoNewPrivileges = true;
        ProtectSystem = "strict";
        ProtectHome = true;
        PrivateTmp = true;
        PrivateDevices = true;
        ProtectClock = true;
        ProtectControlGroups = true;
        ProtectHostname = true;
        ProtectKernelLogs = true;
        ProtectKernelModules = true;
        ProtectKernelTunables = true;
        RestrictAddressFamilies = [
          "AF_INET"
          "AF_INET6"
          "AF_NETLINK"
          "AF_UNIX"
        ];
        RestrictNamespaces = true;
        RestrictRealtime = true;
        RestrictSUIDSGID = true;
        LockPersonality = true;
        MemoryDenyWriteExecute = true;
        SystemCallArchitectures = "native";
      };
      stopIfChanged = false;
    };

    # Enrols a logged-out node with the key. Keeps a logged-in node's
    # shields up, also for one enrolled before they were part of the
    # enrolment. Logs out a running node whose tags are not `tags`. Leaves a
    # logged-in node alone otherwise (one starting, waiting for approval,
    # or stopped by `tailscale-NAME down`).
    systemd.services."${unit}-autoconnect" = {
      description = "Enrol the userspace Tailscale instance ${cfg.name}";
      after = [ "${unit}.service" ];
      wants = [ "${unit}.service" ];
      partOf = [ "${unit}.service" ];
      wantedBy = [ "${unit}.service" ];
      path = [
        cli
        pkgs.jq
      ];
      enableStrictShellChecks = true;
      serviceConfig = {
        Type = "oneshot";
        RemainAfterExit = true;
        TimeoutStartSec = "3min";
        Restart = "on-failure";
        RestartSec = "30s";
      };
      script = ''
        tailscale="tailscale-${cfg.name}"
        expected_tags=${lib.escapeShellArg tagsJSON}
        while :; do
          state=$("$tailscale" status --json --peers=false | jq -r .BackendState) || state=unreachable
          case "$state" in
            NeedsLogin)
              echo "Logging in to ${cfg.loginServer}"
              "$tailscale" up ${lib.escapeShellArgs upFlags}
              ;;
            Running)
              "$tailscale" set --shields-up
              tags=$("$tailscale" status --json --peers=false | jq -c '.Self.Tags // [] | sort')
              if [ "$tags" != "$expected_tags" ]; then
                echo "The node's tags are $tags, not $expected_tags: logging it out; enrol it again with a key for those" >&2
                "$tailscale" logout
                exit 1
              fi
              echo "State: $state, tags $tags"
              exit 0
              ;;
            Starting | Stopped | NeedsMachineAuth)
              "$tailscale" set --shields-up
              echo "State: $state"
              exit 0
              ;;
            *)
              sleep 1
              ;;
          esac
        done
      '';
    };
  };
}
