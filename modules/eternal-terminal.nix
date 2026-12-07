{ ... }:
{

  flake.nixosModules.eternal-terminal =
    { config, ... }:
    {
      key = "swan-lake-common.modules.nixos.eternal-terminal";

      config = {
        services.eternal-terminal = {
          enable = config.services.openssh.enable;
        };
        networking.firewall.allowedTCPPorts = [ config.services.eternal-terminal.port ];
      };
    };
}
