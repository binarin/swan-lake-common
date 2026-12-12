{ ... }:
{
  perSystem =
    { pkgs, ... }:
    {
      packages.brightnessctl-wrapper = pkgs.callPackage ./_brightnessctl-wrapper.nix {
        niri = pkgs.niri-patched;
      };
    };
}
