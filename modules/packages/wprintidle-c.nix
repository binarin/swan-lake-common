{ inputs, ... }:
let
  # wprintidle-c from the wprintidle-c input (not a flake): the client and the
  # daemon that tracks the Wayland idle time.
  packageFn =
    {
      stdenv,
      wayland-scanner,
      pkg-config,
      wayland,
    }:
    stdenv.mkDerivation {
      pname = "wprintidle-c";
      version = "0.1.0";
      src = inputs.wprintidle-c;

      nativeBuildInputs = [
        wayland-scanner
        pkg-config
      ];
      buildInputs = [ wayland ];

      # The Makefile's `install` target hardcodes /usr paths, so don't use it.
      dontUseMakeInstall = true;

      buildFlags = [ "CC=${stdenv.cc.targetPrefix}cc" ];

      installPhase = ''
        runHook preInstall
        install -Dm755 wprintidle-c-daemon $out/bin/wprintidle-c-daemon
        install -Dm755 wprintidle-c      $out/bin/wprintidle-c
        runHook postInstall
      '';

      meta.mainProgram = "wprintidle-c";
    };
in
{
  perSystem =
    { pkgs, ... }:
    {
      packages.wprintidle-c = pkgs.callPackage packageFn { };
    };

  flake.overlays.wprintidle-c = final: _prev: {
    wprintidle-c = final.callPackage packageFn { };
  };
}
