# Evaluation checks: the userspace instance next to services.tailscale,
# each with its own unit, port and socket, and the options' assertions.
# The VM test (_vm-test.nix) runs the two.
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
          services.tailscale.enable = true;
          swanLake.userspaceTailnet = {
            enable = true;
            name = "sl";
            loginServer = "https://headscale.example.org";
            authKeyFile = "/run/secrets/sl-key";
          };
        }
        extra
      ];
    }).config;

  failedAssertions = cfg: map (a: a.message) (lib.filter (a: !a.assertion) cfg.assertions);

  tagged = nixos { swanLake.userspaceTailnet.tags = [ "tag:deploy-starter" ]; };
  untagged = nixos { };

  service = cfg: cfg.systemd.services.tailscaled-sl;
  autoconnect = cfg: cfg.systemd.services.tailscaled-sl-autoconnect;
  # Whether the autoconnect script runs `tailscale up` with exactly these
  # flags.
  upWith =
    cfg: flags:
    lib.hasInfix ''
      "$tailscale" up ${lib.escapeShellArgs flags}
    '' (autoconnect cfg).script;
  baseUpFlags = [
    "--login-server=https://headscale.example.org"
    "--auth-key=file:/run/secrets/sl-key"
    "--timeout=60s"
    "--shields-up"
  ];

  cases = {
    both-instances = {
      actual = {
        assertions = failedAssertions tagged;
        kernel = {
          enabled = tagged.systemd.services ? tailscaled;
          inherit (tagged.services.tailscale) port interfaceName;
        };
        userspace = {
          execStart = (service tagged).serviceConfig.ExecStart;
          user = (service tagged).serviceConfig.User;
          inherit (tagged.swanLake.userspaceTailnet) proxyUrl socketPath;
          cli = lib.any (p: (p.name or "") == "tailscale-sl") tagged.environment.systemPackages;
          systemUser = tagged.users.users.tailscaled-sl.isSystemUser;
        };
        autoconnect = {
          inherit (autoconnect tagged) wantedBy partOf;
          up = upWith tagged baseUpFlags;
          tags = lib.hasInfix "expected_tags='[\"tag:deploy-starter\"]'" (autoconnect tagged).script;
          shields = lib.hasInfix ''"$tailscale" set --shields-up'' (autoconnect tagged).script;
          logout = lib.hasInfix ''"$tailscale" logout'' (autoconnect tagged).script;
        };
      };
      expected = {
        assertions = [ ];
        kernel = {
          enabled = true;
          port = 41641;
          interfaceName = "tailscale0";
        };
        userspace = {
          execStart = lib.escapeShellArgs [
            (lib.getExe' pkgs.tailscale "tailscaled")
            "--tun=userspace-networking"
            "--statedir=/var/lib/tailscale-sl"
            "--socket=/run/tailscale-sl/tailscaled.sock"
            "--port=41642"
            "--socks5-server=127.0.0.1:1055"
            "--outbound-http-proxy-listen=127.0.0.1:1055"
            "--no-logs-no-support"
          ];
          user = "tailscaled-sl";
          proxyUrl = "http://127.0.0.1:1055";
          socketPath = "/run/tailscale-sl/tailscaled.sock";
          cli = true;
          systemUser = true;
        };
        autoconnect = {
          wantedBy = [ "tailscaled-sl.service" ];
          partOf = [ "tailscaled-sl.service" ];
          up = true;
          tags = true;
          shields = true;
          logout = true;
        };
      };
    };

    untagged-is-a-user-node = {
      actual = {
        up = upWith untagged baseUpFlags;
        tags = lib.hasInfix "expected_tags='[]'" (autoconnect untagged).script;
      };
      expected = {
        up = true;
        tags = true;
      };
    };

    disabled-is-inert = {
      actual =
        (nixos { swanLake.userspaceTailnet.enable = lib.mkForce false; }).systemd.services ? tailscaled-sl;
      expected = false;
    };

    assertions = {
      actual = {
        same-port = failedAssertions (nixos {
          swanLake.userspaceTailnet.port = 41641;
        });
        bad-name = failedAssertions (nixos {
          swanLake.userspaceTailnet.name = lib.mkForce "Sl_1";
        });
        bad-tag = failedAssertions (nixos {
          swanLake.userspaceTailnet.tags = [ "deploy-starter" ];
        });
        bad-server = failedAssertions (nixos {
          swanLake.userspaceTailnet.loginServer = lib.mkForce "headscale.example.org";
        });
        same-port-kernel-off = failedAssertions (nixos {
          services.tailscale.enable = lib.mkForce false;
          swanLake.userspaceTailnet.port = 41641;
        });
      };
      expected = {
        same-port = [
          "swanLake.userspaceTailnet.port 41641 must be fixed and differ from services.tailscale.port"
        ];
        bad-name = [ "swanLake.userspaceTailnet.name `Sl_1` must be lower-case letters, digits and `-`" ];
        bad-tag = [ ''swanLake.userspaceTailnet.tags must all start with `tag:`: ["deploy-starter"]'' ];
        bad-server = [
          "swanLake.userspaceTailnet.loginServer `headscale.example.org` must be an http(s) URL"
        ];
        same-port-kernel-off = [ ];
      };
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
  # Building the units runs shellcheck on the autoconnect script.
  userspace-tailnet =
    pkgs.runCommand "userspace-tailnet-tests"
      {
        passAsFile = [ "report" ];
        inherit report;
        units = map (u: tagged.systemd.units.${u}.unit) [
          "tailscaled-sl.service"
          "tailscaled-sl-autoconnect.service"
        ];
      }
      ''
        if [ -s "$reportPath" ]; then
          cat "$reportPath"
          exit 1
        fi
        echo "${toString (builtins.length (builtins.attrNames cases))} userspace-tailnet cases passed" > $out
      '';
}
