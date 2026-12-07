{ ... }:
{

  flake.nixosModules.systemd-boot =
    { ... }:
    {
      key = "swan-lake-common.modules.nixos.systemd-boot";
      config = {
        boot.loader.systemd-boot.enable = true;
        boot.loader.efi.canTouchEfiVariables = true;
      };
    };

}
