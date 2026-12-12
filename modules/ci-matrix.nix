# Check tiers and the CI matrix, for common and, through
# flakeModules.ci-matrix (in flakeModules.default), for its consumers:
#
# - checks hold only formatting and evaluation. checks.eval forces the
#   derivation path of every entry of ciMatrix and ciMatrixHeavy, so an
#   evaluation error or a module assertion in any of them fails
#   `nix flake check`, which builds none of them;
# - perSystem.tests.<name> (legacyPackages.<system>.tests): tests that gate
#   merge requests, the CI matrix entries test-<name>;
# - perSystem.heavy.<name> (legacyPackages.<system>.heavy): long-running
#   tests, VM tests and the like, the entries heavy-<name> of
#   ciMatrixHeavy. CI builds them nightly on master and on dispatch, never
#   in merge request pipelines.
#
# ciMatrix.<system> and ciMatrixHeavy.<system> are lib.ciMatrix and
# lib.ciMatrixHeavy of the flake (../lib/ci-matrix.nix): CI builds each entry
# by its own job, as
# `ci-gcroot build .#ciMatrix.x86_64-linux.<entry> --name <entry>`, and
# runs check-no-flake-source-leak on its output.
{ self, lib, ... }:
let
  commonSelf = self;

  ciMatrixModule =
    {
      self,
      lib,
      config,
      flake-parts-lib,
      ...
    }:
    {
      key = "swan-lake-common.modules.flake.ci-matrix";

      options.perSystem = flake-parts-lib.mkPerSystemOption {
        options.tests = lib.mkOption {
          type = lib.types.lazyAttrsOf lib.types.package;
          default = { };
          description = "Tests that gate merge requests: the CI matrix entries test-<name>, each built by its own job. `nix flake check` only evaluates them.";
        };
        options.heavy = lib.mkOption {
          type = lib.types.lazyAttrsOf lib.types.package;
          default = { };
          description = "Long-running tests (VM tests and the like): the ciMatrixHeavy entries heavy-<name>, built nightly on master and on dispatch, never for a merge request. `nix flake check` only evaluates them.";
        };
      };

      config = {
        flake.ciMatrix = lib.genAttrs config.systems (
          system: commonSelf.lib.ciMatrix { flake = self; inherit system; }
        );
        flake.ciMatrixHeavy = lib.genAttrs config.systems (
          system: commonSelf.lib.ciMatrixHeavy { flake = self; inherit system; }
        );

        perSystem =
          {
            config,
            pkgs,
            system,
            ...
          }:
          {
            legacyPackages.tests = config.tests;
            legacyPackages.heavy = config.heavy;

            # For CI's matrix jobs: `nix run .#check-no-flake-source-leak --
            # --entry <entry> <output>` (./check-no-flake-source-leak.nix). A
            # default, so a flake's own app of the same name wins.
            apps.check-no-flake-source-leak = lib.mapAttrsRecursive (_: lib.mkDefault) {
              type = "app";
              program = lib.getExe commonSelf.packages.${system}.check-no-flake-source-leak;
              meta.description = "Check that a system's closure does not hold the flake's own source";
            };

            checks.eval = pkgs.writeText "ci-matrix-eval" (
              lib.concatLines (
                lib.mapAttrsToList (
                  name: drv: "${name} ${builtins.unsafeDiscardStringContext drv.drvPath}"
                ) (self.ciMatrix.${system} // self.ciMatrixHeavy.${system})
              )
            );
          };
      };
    };

  ciMatrix = import ../lib/ci-matrix.nix { inherit lib; };
in
{
  imports = [ ciMatrixModule ];

  flake.lib = { inherit (ciMatrix) ciMatrix ciMatrixHeavy; };
  flake.flakeModules.ci-matrix = ciMatrixModule;

  perSystem =
    { pkgs, ... }:
    {
      # lib.ciMatrix's names, on a flake with one output of each kind.
      tests.ci-matrix =
        let
          flake = {
            deploy.nodes.deployed.profiles = {
              system.path = "deployed-system";
              user.path = "deployed-user";
            };
            nixosConfigurations = {
              deployed.config.system.build.toplevel = "deployed";
              plain.config.system.build.toplevel = "plain";
              skipped.config = {
                ci.doBuild = false;
                system.build.toplevel = "skipped";
              };
            };
            homeConfigurations.home.activationPackage = "home";
            packages.x86_64-linux.package = "package";
            devShells.x86_64-linux.default = "devshell";
            systemConfigs = {
              deployed = "deployed-system-config";
              manager = "manager";
            };
            legacyPackages.x86_64-linux = {
              tests.unit = "unit";
              heavy.vm = "vm";
            };
          };
          system = "x86_64-linux";
          actual = {
            matrix = ciMatrix.ciMatrix { inherit flake system; };
            heavy = ciMatrix.ciMatrixHeavy { inherit flake system; };
          };
          expected = {
            matrix = {
              deploy-system-deployed = "deployed-system";
              deploy-user-deployed = "deployed-user";
              nixos-config-plain = "plain";
              home-config-home = "home";
              package-package = "package";
              devshell-default = "devshell";
              system-config-manager = "manager";
              test-unit = "unit";
            };
            heavy.heavy-vm = "vm";
          };
        in
        assert lib.assertMsg (actual == expected)
          "lib.ciMatrix: expected ${builtins.toJSON expected}, got ${builtins.toJSON actual}";
        pkgs.writeText "ci-matrix-test" (builtins.toJSON actual);
    };
}
