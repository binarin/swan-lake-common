{ ... }:
let
  # The niri-desk daemon and CLI: per-project workspace routing, screen pins,
  # desk placement and the layout switch binding for niri.
  packageFn =
    { rustPlatform }:
    rustPlatform.buildRustPackage {
      pname = "niri-desk";
      version = "0.1.0";
      src = ../tools/niri-desk;
      cargoLock.lockFile = ../tools/niri-desk/Cargo.lock;
      meta.mainProgram = "niri-desk";
    };
in
{
  perSystem =
    { pkgs, ... }:
    {
      packages.niri-desk = pkgs.callPackage packageFn { };

      # tools/niri-desk/.envrc enters it.
      devShells.niri-desk = pkgs.mkShell {
        packages = with pkgs; [
          cargo
          rustc
          rust-analyzer
          clippy
          rustfmt
        ];
      };
    };

  flake.overlays.niri-desk = final: prev: {
    niri-desk = final.callPackage packageFn { };
  };
}
