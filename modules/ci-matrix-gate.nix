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

      # Runs this gate, and nix from the caller's PATH.
      legacyPackages.pr-matrix-entries = pkgs.writeShellApplication {
        name = "pr-matrix-entries";
        runtimeInputs = [
          config.legacyPackages.ci-matrix-gate
          pkgs.coreutils
          pkgs.gitMinimal
          pkgs.jq
        ];
        text = builtins.readFile ../scripts/pr-matrix-entries.sh;
      };

      tests.pr-matrix-entries =
        pkgs.runCommand "pr-matrix-entries-test"
          {
            nativeBuildInputs = [
              pkgs.gitMinimal
              pkgs.jq
              pkgs.shellcheck
            ];
            src = lib.fileset.toSource {
              root = ../.;
              fileset = lib.fileset.unions [
                ../scripts/pr-matrix-entries.sh
                ../tools/ci-matrix-gate/pr-workflow-fixture.sh
              ];
            };
          }
          ''
            fixture=$src/tools/ci-matrix-gate/pr-workflow-fixture.sh
            shellcheck "$fixture"
            bash "$fixture" ${lib.getExe config.legacyPackages.pr-matrix-entries}
            touch $out
          '';

      tests.ci-matrix-gate-fixture-lock =
        pkgs.runCommand "ci-matrix-gate-fixture-lock-test"
          {
            nativeBuildInputs = [
              pkgs.gitMinimal
              pkgs.python3
            ];
            src = lib.fileset.toSource {
              root = ../tools/ci-matrix-gate;
              fileset = lib.fileset.unions [
                ../tools/ci-matrix-gate/ci-matrix-gate.py
                ../tools/ci-matrix-gate/test_fixture_lock.py
              ];
            };
          }
          ''
            python3 $src/test_fixture_lock.py
            touch $out
          '';
    };
}
