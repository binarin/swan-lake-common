{
  pkgs,
  inputs,
  sshTrust,
  nixosModule,
  sshCa,
}:
let
  inherit (pkgs) lib;
  sshKeys = import (pkgs.path + "/nixos/tests/ssh-keys.nix") pkgs;

  throws = v: !(builtins.tryEval (builtins.deepSeq v v)).success;

  homePatterns = sshTrust.networkHostPatterns {
    domain = "home.example";
    network = "192.168.2.0";
    prefix = 24;
  };

  caLine =
    patterns: id: "@cert-authority ${lib.concatStringsSep "," patterns} ${sshTrust.keyLine id}";

  nixos =
    extra:
    (inputs.nixpkgs.lib.nixosSystem {
      modules = [
        inputs.nixpkgs.nixosModules.readOnlyPkgs
        nixosModule
        {
          nixpkgs.pkgs = pkgs;
          boot.loader.grub.enable = false;
          fileSystems."/" = {
            device = "none";
            fsType = "tmpfs";
          };
          system.stateVersion = "26.05";
          programs.ssh.knownHosts.legacy = {
            hostNames = [ "legacy.example" ];
            publicKey = sshKeys.snakeOilPublicKey;
          };
        }
        extra
      ];
    }).config;

  knownHostsText = cfg: cfg.environment.etc."ssh/ssh_known_hosts".text;

  cases = {
    ipv4-aligned = {
      actual = map sshTrust.ipv4HostPatterns [
        {
          network = "192.168.2.0";
          prefix = 24;
        }
        {
          network = "192.168.0.0";
          prefix = 16;
        }
        {
          network = "10.0.0.0";
          prefix = 8;
        }
        {
          network = "0.0.0.0";
          prefix = 0;
        }
        {
          network = "192.168.2.10";
          prefix = 32;
        }
      ];
      expected = [
        [ "192.168.2.*" ]
        [ "192.168.*.*" ]
        [ "10.*.*.*" ]
        [ "*.*.*.*" ]
        [ "192.168.2.10" ]
      ];
    };

    ipv4-split-octet = {
      actual = {
        p22 = sshTrust.ipv4HostPatterns {
          network = "10.0.4.0";
          prefix = 22;
        };
        p23 = sshTrust.ipv4HostPatterns {
          network = "172.16.254.0";
          prefix = 23;
        };
        p10 = sshTrust.ipv4HostPatterns {
          network = "100.64.0.0";
          prefix = 10;
        };
        p31 = sshTrust.ipv4HostPatterns {
          network = "192.168.2.254";
          prefix = 31;
        };
        p25 =
          let
            ps = sshTrust.ipv4HostPatterns {
              network = "192.168.2.128";
              prefix = 25;
            };
          in
          {
            count = builtins.length ps;
            first = builtins.head ps;
            last = lib.last ps;
          };
        p1 = sshTrust.ipv4HostPatterns {
          network = "128.0.0.0";
          prefix = 1;
        };
      };
      expected = {
        p22 = [
          "10.0.4.*"
          "10.0.5.*"
          "10.0.6.*"
          "10.0.7.*"
        ];
        p23 = [
          "172.16.254.*"
          "172.16.255.*"
        ];
        p10 = map (i: "100.${toString (64 + i)}.*.*") (lib.range 0 63);
        p31 = [
          "192.168.2.254"
          "192.168.2.255"
        ];
        p25 = {
          count = 128;
          first = "192.168.2.128";
          last = "192.168.2.255";
        };
        p1 = map (i: "${toString (128 + i)}.*.*.*") (lib.range 0 127);
      };
    };

    network-patterns = {
      actual = {
        home = homePatterns;
        p16 = sshTrust.networkHostPatterns {
          domain = "home.binarin.info";
          network = "192.168.0.0";
          prefix = 16;
        };
        tailnet = sshTrust.networkHostPatterns { domain = "lynx-lizard.ts.net"; };
        addressesOnly = sshTrust.networkHostPatterns {
          network = "10.1.0.0";
          prefix = 16;
        };
      };
      expected = {
        home = [
          "*.home.example"
          "192.168.2.*"
        ];
        p16 = [
          "*.home.binarin.info"
          "192.168.*.*"
        ];
        tailnet = [ "*.lynx-lizard.ts.net" ];
        addressesOnly = [ "10.1.*.*" ];
      };
    };

    invalid-networks-throw = {
      actual = {
        host-bits = throws (
          sshTrust.ipv4HostPatterns {
            network = "192.168.2.1";
            prefix = 24;
          }
        );
        split-host-bits = throws (
          sshTrust.ipv4HostPatterns {
            network = "10.0.2.0";
            prefix = 22;
          }
        );
        octet-range = throws (
          sshTrust.ipv4HostPatterns {
            network = "192.168.256.0";
            prefix = 24;
          }
        );
        leading-zero = throws (
          sshTrust.ipv4HostPatterns {
            network = "192.168.02.0";
            prefix = 24;
          }
        );
        ipv6 = throws (
          sshTrust.ipv4HostPatterns {
            network = "fd00::";
            prefix = 64;
          }
        );
        prefix-range = throws (
          sshTrust.ipv4HostPatterns {
            network = "10.0.0.0";
            prefix = 33;
          }
        );
        network-without-prefix = throws (sshTrust.networkHostPatterns { network = "10.0.0.0"; });
        nothing = throws (sshTrust.networkHostPatterns { });
        bad-domain = throws (sshTrust.networkHostPatterns { domain = "a b"; });
      };
      expected = {
        host-bits = true;
        split-host-bits = true;
        octet-range = true;
        leading-zero = true;
        ipv6 = true;
        prefix-range = true;
        network-without-prefix = true;
        nothing = true;
        bad-domain = true;
      };
    };

    port-patterns = {
      actual = sshTrust.knownHostsPortPatterns [
        "*.home.example"
        "192.168.2.*"
        "!gw.home.example"
        "[bastion.example]:2200"
        "*.home.example"
      ];
      expected = [
        "*.home.example"
        "192.168.2.*"
        "!gw.home.example"
        "[bastion.example]:2200"
        "[*.home.example]:*"
        "[192.168.2.*]:*"
        "![gw.home.example]:*"
      ];
    };

    known-hosts-lines = {
      actual = sshTrust.hostCaKnownHostsLines {
        hostPatterns = homePatterns;
        revokedKeys = [
          sshKeys.snakeOilEd25519PublicKey
          (lib.removeSuffix " snakeoil" sshKeys.snakeOilEd25519PublicKey)
        ];
      };
      expected =
        map (caLine [
          "*.home.example"
          "192.168.2.*"
          "[*.home.example]:*"
          "[192.168.2.*]:*"
        ]) sshTrust.hostCaKeyIds
        ++ [ "@revoked * ${lib.removeSuffix " snakeoil" sshKeys.snakeOilEd25519PublicKey}" ];
    };

    known-hosts-invalid-throw = {
      actual = {
        no-patterns = throws (sshTrust.hostCaKnownHostsLines { hostPatterns = [ ]; });
        comma = throws (sshTrust.hostCaKnownHostsLines { hostPatterns = [ "a,b" ]; });
        space = throws (sshTrust.hostCaKnownHostsLines { hostPatterns = [ "a b" ]; });
        bad-revoked = throws (
          sshTrust.hostCaKnownHostsLines {
            hostPatterns = [ "a" ];
            revokedKeys = [ "not a key" ];
          }
        );
      };
      expected = {
        no-patterns = true;
        comma = true;
        space = true;
        bad-revoked = true;
      };
    };

    module-appends-to-system-known-hosts = {
      actual = knownHostsText (nixos {
        swanLake.sshHostTrust = {
          enable = true;
          hostPatterns = homePatterns;
          revokedKeys = [ sshKeys.snakeOilEd25519PublicKey ];
        };
      });
      # programs.ssh's text ends in a newline, and `lines` joins with another.
      expected =
        lib.concatStringsSep "\n" (
          [
            "legacy.example ${sshKeys.snakeOilPublicKey}"
            ""
          ]
          ++ sshTrust.hostCaKnownHostsLines {
            hostPatterns = homePatterns;
            revokedKeys = [ sshKeys.snakeOilEd25519PublicKey ];
          }
        )
        + "\n";
    };

    module-disabled-is-inert = {
      actual = knownHostsText (nixos {
        swanLake.sshHostTrust.hostPatterns = homePatterns;
      });
      expected = "legacy.example ${sshKeys.snakeOilPublicKey}\n";
    };

    module-needs-patterns = {
      actual = throws (
        knownHostsText (nixos {
          swanLake.sshHostTrust.enable = true;
        })
      );
      expected = true;
    };
  };

  failures = lib.filterAttrs (_: c: c.actual != c.expected) cases;
  report = lib.concatStringsSep "\n" (
    lib.mapAttrsToList (name: c: ''
      FAIL ${name}
        expected: ${builtins.toJSON c.expected}
        actual:   ${builtins.toJSON c.actual}'') failures
  );

  # The generated lines with the registry's host CA keys swapped for the
  # snake-oil ECDSA key, which signs the test host certificates here.
  testKnownHosts =
    let
      caKeys = map (id: sshTrust.keys.${id}.publicKey) sshTrust.hostCaKeyIds;
      testCa = lib.removeSuffix " snakeoil" sshKeys.snakeOilPublicKey;
    in
    pkgs.writeText "ssh-host-trust-known-hosts" (
      lib.replaceStrings caKeys (map (_: testCa) caKeys) (
        lib.concatStringsSep "\n" (
          sshTrust.hostCaKnownHostsLines {
            hostPatterns = homePatterns;
            revokedKeys = [ sshKeys.snakeOilEd25519PublicKey ];
          }
        )
        + "\n"
      )
    );

  testRegistry = pkgs.writeText "ssh-host-trust-registry.json" (
    builtins.toJSON {
      schema = "swan-lake-ssh-trust-registry";
      version = 1;
      keys.test-host-ca = {
        publicKey = lib.removeSuffix " snakeoil" sshKeys.snakeOilPublicKey;
        description = "snake-oil test host CA";
        trust = {
          login = false;
          userCa = false;
          hostCa = true;
        };
      };
    }
  );
in
{
  ssh-host-trust =
    pkgs.runCommand "ssh-host-trust-tests"
      {
        passAsFile = [ "report" ];
        inherit report;
      }
      ''
        if [ -s "$reportPath" ]; then
          cat "$reportPath"
          exit 1
        fi
        echo "${toString (builtins.length (builtins.attrNames cases))} ssh-host-trust cases passed" > $out
      '';

  # Real ssh against local sshds through a ProxyCommand, so that any name
  # can be dialled: the name and port given to ssh are what it looks up in
  # known_hosts and checks against the certificate's principals.
  ssh-host-trust-openssh =
    pkgs.runCommand "ssh-host-trust-openssh"
      {
        nativeBuildInputs = [
          pkgs.openssh
          pkgs.socat
        ];
      }
      ''
        set -euo pipefail
        export HOME=$PWD
        install -m 600 ${sshKeys.snakeOilPrivateKey} ca
        install -m 600 ${sshKeys.snakeOilEd25519PrivateKey} revoked
        echo ${lib.escapeShellArg sshKeys.snakeOilEd25519PublicKey} > revoked.pub
        ssh-keygen -q -t ed25519 -N "" -C rogue-ca -f rogue-ca
        ssh-keygen -q -t ed25519 -N "" -C client -f client
        principals=furfur,furfur.home.example,furfur.elsewhere.example,192.168.2.10,192.168.3.10
        ssh-keygen -q -t ed25519 -N "" -C good -f good
        ssh-keygen -q -t ed25519 -N "" -C rogue -f rogue
        ssh-keygen -q -s ca -h -I revoked -n "$principals" revoked.pub
        ssh-keygen -q -s rogue-ca -h -I rogue -n "$principals" rogue.pub

        # The good host's certificate from ssh-ca, with the snake-oil key as
        # the registry's only host CA; ssh-ca reads OpenSSH-format keys only.
        ssh-keygen -q -p -P "" -N "" -f ca
        mkdir -m 700 runtime
        XDG_RUNTIME_DIR=$PWD/runtime SSH_CA_REGISTRY=${testRegistry} \
          ${lib.getExe sshCa} sign --host good.pub --ca test-host-ca --ca-key ca \
          --principal furfur.home.example ${
            lib.concatMapStringsSep " " (p: "--principal ${p}") [
              "furfur"
              "furfur.elsewhere.example"
              "192.168.2.10"
              "192.168.3.10"
            ]
          } --key-id good --yes
        ssh-keygen -L -f good-cert.pub
        cp ${testKnownHosts} known_hosts
        cat known_hosts

        start_sshd() {
          local host=$1 port=$2
          "$(command -v sshd)" -f /dev/null -D -e \
            -o Port="$port" -o ListenAddress=127.0.0.1 \
            -o HostKey="$PWD/$host" -o HostCertificate="$PWD/$host-cert.pub" \
            -o AuthorizedKeysFile="$PWD/client.pub" -o UsePAM=no -o StrictModes=no \
            -o PidFile=none -o PerSourcePenalties=no 2> "sshd-$host.log" &
        }
        start_sshd good 20022
        start_sshd revoked 20023
        start_sshd rogue 20024
        for port in 20022 20023 20024; do
          for _ in $(seq 100); do
            socat -u OPEN:/dev/null TCP:127.0.0.1:$port 2>/dev/null && break
            sleep 0.1
          done
        done

        # The sandbox's build user has no login shell, so sshd ends every
        # dial at user authentication. ssh only gets there, to the server's
        # SERVICE_ACCEPT, once it has accepted the host key.
        dial() {
          local backend=$1 port=$2 name=$3
          ssh -v -F none -i client -o IdentitiesOnly=yes -o BatchMode=yes \
            -o StrictHostKeyChecking=yes -o UserKnownHostsFile=/dev/null \
            -o GlobalKnownHostsFile="$PWD/known_hosts" -o CheckHostIP=no \
            -o ProxyCommand="socat - TCP:127.0.0.1:$backend" \
            -p "$port" -l "$(id -un)" "$name" true 2>&1 || true
        }
        accept() {
          local backend=$1 port=$2 name=$3 lookup=$3
          [ "$port" = 22 ] || lookup="[$name]:$port"
          echo "--- accept $*"
          log=$(dial "$@")
          case "$log" in
            *"Host '$lookup' is known and matches the ED25519-CERT host certificate."*"SSH2_MSG_SERVICE_ACCEPT received"*) ;;
            *) echo "$log"; echo "FAIL: not accepted by certificate: $*"; exit 1 ;;
          esac
          echo "$log" | grep -F -e "is known and matches" -e "SSH2_MSG_SERVICE_ACCEPT"
        }
        refuse() {
          local want=$1
          shift
          echo "--- refuse $*"
          log=$(dial "$@")
          case "$log" in
            *"SSH2_MSG_SERVICE_ACCEPT received"*) echo "$log"; echo "FAIL: accepted $*"; exit 1 ;;
            *"$want"*) ;;
            *) echo "$log"; echo "FAIL: expected '$want'"; exit 1 ;;
          esac
          echo "$log" | grep -F -e "$want" -e "Certificate invalid" -e "No ED25519 host key is known"
        }

        accept 20022 22 furfur.home.example
        accept 20022 2222 furfur.home.example
        accept 20022 22 192.168.2.10
        accept 20022 2222 192.168.2.10
        # In a principal, but outside the host patterns.
        refuse "Host key verification failed" 20022 22 furfur.elsewhere.example
        refuse "Host key verification failed" 20022 2222 furfur.elsewhere.example
        refuse "Host key verification failed" 20022 22 192.168.3.10
        refuse "Host key verification failed" 20022 22 furfur
        # Inside the host patterns, but not a principal.
        refuse "Host key verification failed" 20022 22 other.home.example
        refuse "Host key verification failed" 20022 22 192.168.2.11
        # A revoked host key, with a valid certificate.
        refuse "REVOKED" 20023 22 furfur.home.example
        refuse "REVOKED" 20023 2222 192.168.2.10
        # Signed by a CA that is not trusted.
        refuse "Host key verification failed" 20024 22 furfur.home.example

        echo "--- ssh-keygen -F"
        ssh-keygen -F furfur.home.example -f known_hosts | grep -q '@cert-authority'
        ssh-keygen -F '[furfur.home.example]:2222' -f known_hosts | grep -q '@cert-authority'
        ssh-keygen -F '[192.168.2.10]:2222' -f known_hosts | grep -q '@cert-authority'
        if ssh-keygen -F furfur.elsewhere.example -f known_hosts | grep -q '@cert-authority'; then
          exit 1
        fi

        kill $(jobs -p) || true
        touch $out
      '';
}
