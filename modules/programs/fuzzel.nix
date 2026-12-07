{ ... }:
{
  flake.homeModules.fuzzel =
    { pkgs, ... }:
    {
      key = "swan-lake-common.modules.home.fuzzel";

      home.packages = with pkgs; [
        fuzzel
      ];

      impermanence.local-files = [ ".cache/fuzzel" ];

      stylix.targets.fuzzel.enable = true;
    };
}
