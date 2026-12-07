{ ... }:
{
  flake.nixosModules.devenv =
    { pkgs, ... }:
    {
      key = "swan-lake-common.modules.nixos.devenv";
      environment.systemPackages = with pkgs; [
        bleeding.devenv
      ];
    };

  flake.homeModules.devenv =
    {
      pkgs,
      lib,
      osConfig ? null,
      ...
    }:
    {
      key = "swan-lake-common.modules.home.devenv";
      config = lib.mkIf (osConfig == null) {
        home.packages = [
          pkgs.bleeding.devenv
        ];
      };
    };

}
