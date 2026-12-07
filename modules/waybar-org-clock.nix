{ ... }:
let
  # The current org clock for waybar's custom/org-clock module.
  packageFn =
    { rustPlatform }:
    rustPlatform.buildRustPackage {
      pname = "waybar-org-clock";
      version = "0.1.0";
      src = ../tools/waybar-org-clock;
      cargoLock.lockFile = ../tools/waybar-org-clock/Cargo.lock;
      meta.mainProgram = "waybar-org-clock";
    };
in
{
  perSystem =
    { pkgs, ... }:
    {
      packages.waybar-org-clock = pkgs.callPackage packageFn { };

      # tools/waybar-org-clock/.envrc enters it.
      devShells.waybar-org-clock = pkgs.mkShell {
        packages = with pkgs; [
          cargo
          rustc
          rust-analyzer
          clippy
          rustfmt
        ];
      };
    };
}
