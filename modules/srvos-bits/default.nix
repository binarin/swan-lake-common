{ ... }:
{
  # The parts of srvos (https://github.com/nix-community/srvos, MIT, see
  # ./_srvos/LICENSE) that workstations use, copied unchanged from srvos
  # 8e7316bf so that consumers need no srvos input: firewall and networkd
  # defaults, nix daemon settings, mDNS on DHCP interfaces, and known_hosts
  # for github.com, gitlab.com and git.sr.ht.
  flake.nixosModules.srvos-bits = {
    key = "swan-lake-common.modules.nixos.srvos-bits";
    imports = [
      ./_srvos/nixos/common/networking.nix
      ./_srvos/nixos/common/nix.nix
      ./_srvos/nixos/mixins/mdns.nix
      ./_srvos/shared/common/well-known-hosts.nix
    ];
  };
}
