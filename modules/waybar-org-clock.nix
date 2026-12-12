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
      # The tests run in tests.waybar-org-clock, not in every build.
      doCheck = false;
      meta.mainProgram = "waybar-org-clock";
    };
in
{
  perSystem =
    { pkgs, self', ... }:
    {
      packages.waybar-org-clock = pkgs.callPackage packageFn { };
      tests.waybar-org-clock = self'.packages.waybar-org-clock.overrideAttrs (old: {
        doCheck = true;
        nativeCheckInputs = (old.nativeCheckInputs or [ ]) ++ [
          pkgs.rustfmt
          pkgs.clippy
        ];
        preCheck = ''
          cargo fmt --check
          cargo clippy --all-targets -- -D warnings
        '';
      });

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
