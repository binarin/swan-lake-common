# `control` runs Headscale and, on the tailnet as tag:server, an HTTP
# server that its firewall lets in from tailscale0 only. `client` has
# services.tailscale (kernel mode, an untagged user node) and the userspace
# instance `second` (tag:test), both on that one Headscale. The second
# instance enrols from its key file, reaches control by its MagicDNS name
# through its HTTP and SOCKS5 proxy, keeps control off the client's
# loopback services and proxy, restarting or stopping it leaves the kernel
# instance's interface, rules and routes alone, and its node stays logged
# in with tags set in Headscale beyond its definition's.
{ pkgs, module }:
let
  controlURL = "https://control";

  tls = pkgs.runCommand "userspace-tailnet-vm-test-tls" { nativeBuildInputs = [ pkgs.openssl ]; } ''
    mkdir $out
    openssl req -x509 -newkey rsa:2048 -sha256 -days 36500 -nodes \
      -keyout $out/key.pem -out $out/cert.pem \
      -subj '/CN=control' -addext 'subjectAltName=DNS:control'
  '';

  policy = pkgs.writeText "userspace-tailnet-vm-test-policy.json" (
    builtins.toJSON {
      tagOwners = {
        "tag:server" = [ ];
        "tag:test" = [ ];
      };
      acls = [
        {
          action = "accept";
          src = [ "*" ];
          dst = [ "*:*" ];
        }
      ];
    }
  );

  served = pkgs.writeTextDir "hello" "hello\n";

  tailnetNode = {
    services.tailscale = {
      enable = true;
      extraDaemonFlags = [ "--no-logs-no-support" ];
    };
    security.pki.certificateFiles = [ "${tls}/cert.pem" ];
    documentation.enable = false;
    system.stateVersion = "26.05";
  };
in
pkgs.testers.runNixOSTest {
  name = "userspace-tailnet";

  nodes.control =
    { nodes, ... }:
    {
      imports = [ tailnetNode ];
      services.headscale = {
        enable = true;
        address = "0.0.0.0";
        port = 443;
        settings = {
          server_url = controlURL;
          tls_cert_path = "${tls}/cert.pem";
          tls_key_path = "${tls}/key.pem";
          grpc_listen_addr = "127.0.0.1:50443";
          metrics_listen_addr = "127.0.0.1:9090";
          prefixes = {
            v4 = "100.64.0.0/10";
            v6 = "";
          };
          derp = {
            server = {
              enabled = true;
              region_id = 999;
              region_code = "control";
              region_name = "control";
              stun_listen_addr = "0.0.0.0:3478";
              ipv4 = nodes.control.networking.primaryIPAddress;
              automatically_add_embedded_derp_region = true;
            };
            urls = [ ];
            paths = [ ];
            auto_update_enabled = false;
          };
          dns = {
            magic_dns = true;
            base_domain = "tailnet.test";
            override_local_dns = false;
          };
          policy = {
            mode = "file";
            path = policy;
          };
        };
      };
      environment.systemPackages = [
        pkgs.curl
        pkgs.headscale
      ];

      systemd.services.tailnet-http = {
        wantedBy = [ "multi-user.target" ];
        serviceConfig.ExecStart = "${pkgs.python3}/bin/python3 -m http.server 8000 --directory ${served}";
      };

      networking.firewall = {
        allowedTCPPorts = [ 443 ];
        allowedUDPPorts = [ 3478 ];
        trustedInterfaces = [ "tailscale0" ];
      };
    };

  nodes.client = {
    imports = [
      module
      tailnetNode
    ];
    environment.systemPackages = [
      pkgs.curl
      pkgs.jq
    ];
    # A service for the machine only, which the tailnet must not reach.
    systemd.services.loopback-http = {
      wantedBy = [ "multi-user.target" ];
      serviceConfig.ExecStart = "${pkgs.python3}/bin/python3 -m http.server 9000 --bind 127.0.0.1 --directory ${served}";
    };
    swanLake.userspaceTailnet = {
      enable = true;
      name = "second";
      loginServer = controlURL;
      authKeyFile = "/run/second-key";
      tags = [ "tag:test" ];
    };
  };

  testScript = ''
    import json

    def preauth_key(args):
        # Retried: Headscale can be slow enough for the CLI's deadline.
        out = control.wait_until_succeeds(f"headscale preauthkeys create --expiration 1h {args}", timeout=60)
        return out.strip().splitlines()[-1]

    def self_status(command):
        return json.loads(client.succeed(f"{command} status --json --peers=false"))

    def running(command):
        return f"{command} status --json --peers=false | jq -e '.BackendState == \"Running\"'"

    def kernel_state():
        return (
            client.succeed("ip rule show"),
            client.succeed("ip route show table 52"),
            client.succeed("iptables-save | grep -v '^#' | sed -E 's/\\[[0-9]+:[0-9]+\\]//'"),
        )

    def write_key(key):
        client.succeed(f"install -m 0400 /dev/null /run/second-key && echo {key} >/run/second-key")

    needs_login = "tailscale-second status --json --peers=false | jq -e '.BackendState == \"NeedsLogin\"'"

    def shields_up():
        return json.loads(client.succeed("tailscale-second debug prefs"))["ShieldsUp"]

    def shields_hold(second_ip):
        # From another node, to the second instance's own address: neither
        # the machine's loopback services nor its proxy.
        control.fail(f"curl -sSf --max-time 5 http://{second_ip}:9000/hello")
        control.fail(f"curl -sSf --max-time 5 -x http://{second_ip}:1055 http://control.tailnet.test:8000/hello")

    def fetch(proxy_flags):
        out = client.succeed(f"curl -sSf --max-time 20 {proxy_flags} http://control.tailnet.test:8000/hello")
        assert out == "hello\n", out

    start_all()
    control.wait_for_unit("headscale.service")
    control.wait_for_open_port(443)
    control.wait_for_unit("tailnet-http.service")

    with subtest("control is on the tailnet as tag:server"):
        control.wait_for_unit("tailscaled.service")
        key = preauth_key("--tags tag:server")
        control.succeed(f"timeout 60 tailscale up --login-server ${controlURL} --auth-key {key} --accept-dns=false")
        control_ip = control.succeed("tailscale ip -4").strip()

    with subtest("client's kernel instance enrols as a user node"):
        control.succeed("headscale users create kernel")
        user = next(u for u in json.loads(control.succeed("headscale users list --output json")) if u["name"] == "kernel")
        key = preauth_key(f"--user {user['id']}")
        client.wait_for_unit("tailscaled.service")
        client.succeed(f"timeout 60 tailscale up --login-server ${controlURL} --auth-key {key} --accept-dns=false")
        client.succeed(f"curl -sSf --max-time 20 http://{control_ip}:8000/hello")

    with subtest("the second instance waits for its key"):
        client.wait_for_unit("tailscaled-second.service")
        client.fail("test -e /run/second-key")
        client.wait_until_succeeds(needs_login)
        client.fail("curl -sSf --max-time 5 -x http://127.0.0.1:1055 http://control.tailnet.test:8000/hello")

    with subtest("with a key for its tags, it enrols"):
        write_key(preauth_key("--tags tag:test"))
        client.succeed("systemctl restart tailscaled-second-autoconnect.service")
        client.succeed(running("tailscale-second"))

    with subtest("the two instances are two nodes, on their own ports and sockets"):
        kernel = self_status("tailscale")["Self"]
        second = self_status("tailscale-second")["Self"]
        print(kernel, second)
        assert kernel["PublicKey"] != second["PublicKey"]
        assert set(kernel["TailscaleIPs"]).isdisjoint(second["TailscaleIPs"])
        assert second.get("Tags") == ["tag:test"], second.get("Tags")
        assert not kernel.get("Tags"), kernel.get("Tags")
        second_ip = client.succeed("tailscale-second ip -4").strip()

        client.succeed("test -S /run/tailscale/tailscaled.sock", "test -S /run/tailscale-second/tailscaled.sock")
        client.succeed("ss -Hulnp 'sport = :41641' | grep -q tailscaled")
        client.succeed("ss -Hulnp 'sport = :41642' | grep -q tailscaled")
        listeners = client.succeed("ss -Htln 'sport = :1055'").split()
        assert "127.0.0.1:1055" in listeners and "*:1055" not in listeners and "0.0.0.0:1055" not in listeners, listeners
        pid = client.succeed("systemctl show -P MainPID tailscaled-second.service").strip()
        assert client.succeed(f"stat -c %U /proc/{pid}").strip() == "tailscaled-second"
        # The second instance makes no interface.
        links = client.succeed("ip -o link show | cut -d: -f2").split()
        assert [l for l in links if "tailscale" in l or "tun" in l] == ["tailscale0"], links

    with subtest("the proxy reaches control by its MagicDNS name, over the second instance"):
        # The machine itself does not know the name.
        client.fail("curl -sSf --max-time 5 http://control.tailnet.test:8000/hello")
        # And control's firewall keeps the port off the LAN.
        client.fail("curl -sSf --max-time 5 http://control:8000/hello")
        fetch("-x http://127.0.0.1:1055")
        fetch("--proxytunnel -x http://127.0.0.1:1055")
        fetch("--socks5-hostname 127.0.0.1:1055")
        requests = control.succeed("journalctl -u tailnet-http -o cat")
        assert requests.count(f"{second_ip} - - ") >= 3, requests

    with subtest("other nodes reach neither the machine's loopback nor its proxy"):
        client.succeed("curl -sSf --max-time 5 http://127.0.0.1:9000/hello")
        assert shields_up() is True
        shields_hold(second_ip)
        # Without the shields both go through, which is what they stop.
        client.succeed("tailscale-second set --shields-up=false")
        control.wait_until_succeeds(f"curl -sSf --max-time 5 http://{second_ip}:9000/hello", timeout=30)
        control.succeed(f"curl -sSf --max-time 5 -x http://{second_ip}:1055 http://control.tailnet.test:8000/hello")
        # The autoconnect service raises them again on a logged-in node.
        client.succeed("systemctl restart tailscaled-second-autoconnect.service")
        assert shields_up() is True
        shields_hold(second_ip)
        fetch("-x http://127.0.0.1:1055")

    with subtest("restarting and stopping the second instance leaves the kernel one alone"):
        before = kernel_state()
        assert "lookup 52" in before[0], before[0]
        client.succeed("rm /run/second-key")
        client.succeed("systemctl restart tailscaled-second.service")
        # Logged in still, from its state, without the key.
        client.wait_until_succeeds(running("tailscale-second"), timeout=60)
        assert self_status("tailscale-second")["Self"]["PublicKey"] == second["PublicKey"]
        assert kernel_state() == before
        client.succeed("systemctl stop tailscaled-second.service")
        assert kernel_state() == before
        client.succeed(running("tailscale"))
        client.succeed(f"curl -sSf --max-time 20 http://{control_ip}:8000/hello")
        client.fail("curl -sSf --max-time 5 -x http://127.0.0.1:1055 http://control.tailnet.test:8000/hello")
        client.succeed("systemctl start tailscaled-second.service")
        client.wait_until_succeeds(running("tailscale-second"), timeout=60)
        fetch("-x http://127.0.0.1:1055")
        shields_hold(second_ip)

    with subtest("a node with tags beyond its definition's stays logged in"):
        nodes = json.loads(control.succeed("headscale nodes list --output json"))
        node = next(n for n in nodes if second_ip in n["ip_addresses"])
        control.succeed(f"headscale nodes tag -i {node['id']} -t tag:test,tag:server")
        client.wait_until_succeeds(
            "tailscale-second status --json --peers=false"
            " | jq -e '(.Self.Tags | sort) == [\"tag:server\", \"tag:test\"]'",
            timeout=60,
        )
        client.succeed("systemctl restart tailscaled-second.service")
        client.wait_until_succeeds(running("tailscale-second"), timeout=60)
        client.wait_for_unit("tailscaled-second-autoconnect.service")
        client.succeed(
            "journalctl -u tailscaled-second-autoconnect.service -o cat"
            " | grep -F 'swanLake.userspaceTailnet.tags are [\"tag:test\"]'"
        )
        assert self_status("tailscale-second")["Self"]["PublicKey"] == second["PublicKey"]
        fetch("-x http://127.0.0.1:1055")
  '';
}
