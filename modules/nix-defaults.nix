{ ... }:
{
  flake.nixosModules.nix-defaults =
    { config, lib, ... }:
    {
      key = "swan-lake-common.modules.nixos.nix-defaults";

      config.nix = lib.mkIf config.nix.enable {
        channel.enable = lib.mkDefault false;
        settings.experimental-features = lib.mkDefault [
          "nix-command"
          "flakes"
        ];
      };
    };
}
