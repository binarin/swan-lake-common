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
      # The build runs the unit tests in src/ (waybar-org-clock has no library
      # target); tests.waybar-org-clock runs fmt and clippy.
      cargoTestFlags = [ "--bins" ];
      meta.mainProgram = "waybar-org-clock";
    };
in
{
  perSystem =
    { pkgs, self', ... }:
    {
      packages.waybar-org-clock = pkgs.callPackage packageFn { };
      # fmt and clippy; waybar-org-clock has no integration tests (tests/), and its
      # unit tests run in its build.
      tests.waybar-org-clock = self'.packages.waybar-org-clock.overrideAttrs (old: {
        nativeCheckInputs = (old.nativeCheckInputs or [ ]) ++ [
          pkgs.rustfmt
          pkgs.clippy
        ];
        checkPhase = ''
          runHook preCheck
          cargo fmt --check
          cargo clippy --all-targets -- -D warnings
          runHook postCheck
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
