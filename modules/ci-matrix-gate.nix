{ lib, ... }:
{
  perSystem =
    { config, pkgs, ... }:
    let
      checker = config.packages.check-no-flake-source-leak;
    in
    {
      # This bootstraps the PR matrix and is not itself a matrix entry.
      legacyPackages.ci-matrix-gate = pkgs.writeShellApplication {
        name = "ci-matrix-gate";
        # Use the runner's Nix clients, daemon and ci-gcroot.
        runtimeInputs = [
          pkgs.coreutils
          pkgs.gitMinimal
          pkgs.python3
        ];
        text = ''
          exec python3 ${../tools/ci-matrix-gate/ci-matrix-gate.py} \
            --projection ${../tools/ci-matrix-gate/default-outputs.nix} \
            --checker ${lib.getExe checker} \
            --checker-drv ${builtins.unsafeDiscardStringContext checker.drvPath} "$@"
        '';
      };
    };
}
