{ lib, ... }:
{
  perSystem =
    { config, pkgs, ... }:
    {
      # Not in packages, which would make it a CI matrix entry. Consumers run
      # it as `nix run .#ci-warm-eval` (apps.ci-warm-eval, ./ci-matrix.nix),
      # so a merge request gets it from the common it builds against.
      legacyPackages.ci-warm-eval = pkgs.writeShellApplication {
        name = "ci-warm-eval";
        # determinate-nix and ci-gcroot are the runner's.
        runtimeInputs = [
          pkgs.coreutils
          pkgs.git
          pkgs.gnugrep
          pkgs.gnused
          pkgs.jq
        ];
        text = builtins.readFile ../tools/ci-warm-eval/ci-warm-eval.sh;
      };

      tests.ci-warm-eval =
        pkgs.runCommand "ci-warm-eval-test"
          {
            nativeBuildInputs = [
              pkgs.bash
              pkgs.coreutils
              pkgs.git
              pkgs.gnugrep
              pkgs.jq
              pkgs.shellcheck
            ];
          }
          ''
            export HOME=$TMPDIR
            shellcheck ${../tools/ci-warm-eval/test-ci-warm-eval.sh}
            bash ${../tools/ci-warm-eval/test-ci-warm-eval.sh} ${lib.getExe config.legacyPackages.ci-warm-eval}
            touch $out
          '';
    };
}
