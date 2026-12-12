{ ... }:
{
  flake.nixosModules.wayland =
    { ... }:
    {
      key = "swan-lake-common.modules.nixos.wayland";

      programs.dconf.enable = true;
    };

  flake.homeModules.wayland =
    {
      pkgs,
      ...
    }:
    {
      key = "swan-lake-common.modules.home.wayland";

      config = {
        home.packages = [
          # From the configuration's pkgs, so that it asks the configuration's
          # niri for the outputs.
          (pkgs.callPackage ./packages/_brightnessctl-wrapper.nix { niri = pkgs.niri-patched; })
        ];

        home.sessionVariables = {
          MOZ_ENABLE_WAYLAND = "1";
          NIXOS_OZONE_WL = "1";
          SDL_VIDEODRIVER = "wayland";

          # needs qt5.qtwayland in systemPackages
          QT_QPA_PLATFORM = "wayland";
          QT_WAYLAND_DISABLE_WINDOWDECORATION = "1";
        };
      };
    };
}
