{ self, inputs, ... }:
let
  inherit (self.lib) sshTrust;
in
{
  # Client trust in swan-lake host certificates: the system known_hosts gets
  # `@cert-authority` lines for the registry's `hostCa` keys, valid for
  # `hostPatterns` (each also in its `[PATTERN]:*` form, as ssh looks a host
  # on another port up as `[HOST]:PORT`), and `@revoked` lines for
  # `revokedKeys`. A host is accepted when it presents a certificate signed by
  # one of those keys whose principals include the name or address ssh was
  # given; host keys need no known_hosts entries of their own.
  # `lib.sshTrust.networkHostPatterns` turns a network into patterns.
  flake.modules.nixos.ssh-host-trust =
    { config, lib, ... }:
    let
      inherit (lib) mkOption types;
      cfg = config.swanLake.sshHostTrust;
    in
    {
      key = "swan-lake-common.modules.nixos.ssh-host-trust";

      options.swanLake.sshHostTrust = {
        enable = lib.mkEnableOption "trust in host certificates signed by the registry's host CAs";

        hostPatterns = mkOption {
          type = types.listOf types.str;
          default = [ ];
          example = [
            "*.home.example.org"
            "192.168.2.*"
          ];
          description = ''
            known_hosts host patterns the host CAs are trusted for, such as
            the results of `lib.sshTrust.networkHostPatterns`. Each also
            counts for any port other than 22 (`[PATTERN]:*`).
          '';
        };

        revokedKeys = mkOption {
          type = types.listOf types.str;
          default = [ ];
          description = ''
            Public keys (`TYPE BASE64`; a trailing comment is dropped) that
            ssh refuses for every host: retired host keys, whose
            certificates are refused with them, or a retired CA.
          '';
        };
      };

      config = lib.mkIf cfg.enable {
        # programs.ssh writes this file from its knownHosts; these lines follow.
        environment.etc."ssh/ssh_known_hosts".text = lib.mkAfter (
          lib.concatStringsSep "\n" (
            sshTrust.hostCaKnownHostsLines { inherit (cfg) hostPatterns revokedKeys; }
          )
          + "\n"
        );
      };
    };

  perSystem =
    { pkgs, self', ... }:
    {
      ciMatrixSystems = [ "test-ssh-host-trust" ];
      tests = import ./_tests.nix {
        inherit pkgs inputs sshTrust;
        nixosModule = self.modules.nixos.ssh-host-trust;
        sshCa = self'.packages.ssh-ca;
      };
    };
}
