let
  # telegram-desktop whose tray icon click brings a window that is open on
  # another Wayland workspace to the current one, instead of leaving it there.
  # A package beside nixpkgs' telegram-desktop; the gui home module installs
  # it.
  packageFn =
    { telegram-desktop }:
    telegram-desktop.override {
      unwrapped = telegram-desktop.unwrapped.overrideAttrs (old: {
        patches = (old.patches or [ ]) ++ [ ./tray-remap.patch ];
      });
    };
in
{
  perSystem =
    { pkgs, ... }:
    {
      packages.telegram-desktop-tray-remap = pkgs.callPackage packageFn { };
    };

  flake.overlays.telegram-desktop-tray-remap = final: _prev: {
    telegram-desktop-tray-remap = final.callPackage packageFn { };
  };
}
