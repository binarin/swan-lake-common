# Check tiers and the CI matrix, for common and, through
# flakeModules.ci-matrix (in flakeModules.default), for its consumers:
#
# - checks hold only formatting and evaluation. checks.eval forces the
#   derivation path of the CI matrix entries that are no system (see
#   below): packages, devShells, and tests and heavy entries not named in
#   perSystem.ciMatrixSystems. An evaluation error in any of them fails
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
# runs check-no-flake-source-leak on its output. ciMatrixLabels.<system> and
# ciMatrixHeavyLabels.<system> list the entries as { name, label }: CI's
# defining job emits that list, and each job is titled by its short label.
#
# ciMatrixWarm.<system> and ciMatrixWarmLabels.<system> are the warm entries
# of the flake's warmConfigurations (../lib/ci-matrix.nix), kept out of
# ciMatrix so that the merge request gate and build jobs do not take them.
# Merge requests only evaluate them, all in one process, with
# `nix run .#ci-warm-eval` (../tools/ci-warm-eval). They are systems, so
# checks.eval leaves them out.
#
# One system per nix process. Nix does not free an evaluated NixOS,
# system-manager or home-manager configuration before the process ends, so
# memory only grows with each configuration one process evaluates: forcing
# every system of a flake in one process took minutes and 10-18 GB. So
# nothing run routinely, by agents or CI, evaluates several of them in one
# process. checks.eval evaluates no system: it leaves out deploy profiles,
# nixosConfigurations, homeConfigurations and systemConfigs by their kind,
# and the tests and heavy entries named in perSystem.ciMatrixSystems.
# Each system is evaluated by its own CI job; to check one by hand,
# evaluate its drvPath alone (`nix eval --raw .#ciMatrix.x86_64-linux.<entry>.drvPath`).
#
# perSystem.ciMatrixSystems names, as test-<name> or heavy-<name>, every
# test or heavy entry whose evaluation evaluates such a configuration: a VM
# test, a configuration's toplevel or activation package, or a test that
# evaluates a configuration (nixosSystem, homeManagerConfiguration, a
# flake's nixosConfigurations) to inspect it. Set it next to the entry's
# definition. A name that is no test or heavy entry fails checks.eval.
# Whether an entry is a system cannot be read off its value without
# evaluating it, which is what checks.eval must not do.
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
          description = "Tests that gate merge requests: the CI matrix entries test-<name>, each built by its own job. `nix flake check` evaluates those not in ciMatrixSystems.";
        };
        options.heavy = lib.mkOption {
          type = lib.types.lazyAttrsOf lib.types.package;
          default = { };
          description = "Long-running tests (VM tests and the like): the ciMatrixHeavy entries heavy-<name>, built nightly on master and on dispatch, never for a merge request. `nix flake check` evaluates those not in ciMatrixSystems.";
        };
        options.ciMatrixSystems = lib.mkOption {
          type = lib.types.listOf lib.types.str;
          default = [ ];
          example = [
            "test-guest-toplevel"
            "heavy-network-vm-test"
          ];
          description = "The tests and heavy entries, as test-<name> and heavy-<name>, whose evaluation evaluates a NixOS, system-manager or home-manager configuration (VM tests, toplevels, checks of configurations). checks.eval leaves them out: CI evaluates each in its own job.";
        };
      };

      config = {
        flake.ciMatrix = lib.genAttrs config.systems (
          system:
          commonSelf.lib.ciMatrix {
            flake = self;
            inherit system;
          }
        );
        # Acquired source and entries are projected in one evaluation for the PR fixture gate.
        flake.ciMatrixGateView = lib.genAttrs config.systems (system: {
          sourcePath = toString self.outPath;
          dirtyRev = self.dirtyRev or null;
          matrix = self.ciMatrix.${system};
        });
        flake.ciMatrixHeavy = lib.genAttrs config.systems (
          system:
          commonSelf.lib.ciMatrixHeavy {
            flake = self;
            inherit system;
          }
        );
        flake.ciMatrixLabels = lib.genAttrs config.systems (
          system:
          commonSelf.lib.ciMatrixLabels {
            flake = self;
            inherit system;
          }
        );
        flake.ciMatrixHeavyLabels = lib.genAttrs config.systems (
          system:
          commonSelf.lib.ciMatrixHeavyLabels {
            flake = self;
            inherit system;
          }
        );
        flake.ciMatrixWarm = lib.genAttrs config.systems (
          system:
          commonSelf.lib.ciMatrixWarm {
            flake = self;
            inherit system;
          }
        );
        flake.ciMatrixWarmLabels = lib.genAttrs config.systems (
          system:
          commonSelf.lib.ciMatrixWarmLabels {
            flake = self;
            inherit system;
          }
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
            apps.ci-warm-eval = lib.mapAttrsRecursive (_: lib.mkDefault) {
              type = "app";
              program = lib.getExe commonSelf.legacyPackages.${system}.ci-warm-eval;
              meta.description = "Evaluate every warm CI matrix entry in one Determinate Nix process";
            };

            checks.eval = pkgs.writeText "ci-matrix-eval" (
              lib.concatLines (
                lib.mapAttrsToList (name: drv: "${name} ${builtins.unsafeDiscardStringContext drv.drvPath}") (
                  commonSelf.lib.ciMatrixEval {
                    flake = self;
                    inherit system;
                    systemEntries = config.ciMatrixSystems;
                  }
                )
              )
            );
          };
      };
    };

  ciMatrix = import ../lib/ci-matrix.nix { inherit lib; };
in
{
  imports = [ ciMatrixModule ];

  flake.lib = {
    inherit (ciMatrix)
      ciMatrix
      ciMatrixHeavy
      ciMatrixLabels
      ciMatrixHeavyLabels
      ciMatrixWarm
      ciMatrixWarmLabels
      ciMatrixEval
      ;
  };
  flake.flakeModules.ci-matrix = ciMatrixModule;

  perSystem =
    { pkgs, ... }:
    {
      # lib.ciMatrix's names and labels, on a flake with one output of each
      # kind, and what lib.ciMatrixEval leaves to checks.eval; warm entries
      # are in neither. The labels are also listed from the same flake with
      # every output a throw, which fails if listing them evaluates an output.
      tests.ci-matrix =
        let
          flakeWith = output: {
            deploy.nodes.deployed.profiles = {
              system.path = output "deployed-system";
              user.path = output "deployed-user";
            };
            nixosConfigurations = {
              deployed.config.system.build.toplevel = output "deployed";
              plain.config.system.build.toplevel = output "plain";
              skipped.config = {
                ci.doBuild = false;
                system.build.toplevel = output "skipped";
              };
            };
            homeConfigurations.home.activationPackage = output "home";
            packages.x86_64-linux.package = output "package";
            devShells.x86_64-linux.default = output "devshell";
            systemConfigs = {
              deployed = output "deployed-system-config";
              manager = output "manager";
            };
            warmConfigurations = {
              common-next = {
                deployed.config.system.build.toplevel = output "warm-deployed";
                plain.config.system.build.toplevel = output "warm-plain";
              };
              common-next-x.plain.config.system.build.toplevel = output "warm-x-plain";
            };
            legacyPackages.x86_64-linux = {
              tests = {
                unit = output "unit";
                guest = output "guest";
              };
              heavy = {
                vm = output "vm";
                soak = output "soak";
              };
            };
          };
          flake = flakeWith (output: output);
          unevaluatedFlake = flakeWith (output: throw "listing the labels evaluated the output ${output}");
          system = "x86_64-linux";
          warmRefused =
            warmConfigurations:
            !(builtins.tryEval (
              builtins.deepSeq (ciMatrix.ciMatrixWarmLabels {
                flake = { inherit warmConfigurations; };
                inherit system;
              }) true
            )).success;
          labelsOf =
            entries:
            let
              labels = map (entry: entry.label) entries;
            in
            {
              inherit entries;
              unique = lib.length (lib.unique labels) == lib.length labels;
            };
          actual = {
            matrix = ciMatrix.ciMatrix { inherit flake system; };
            heavy = ciMatrix.ciMatrixHeavy { inherit flake system; };
            labels = labelsOf (
              builtins.deepSeq (ciMatrix.ciMatrixLabels {
                flake = unevaluatedFlake;
                inherit system;
              }) (ciMatrix.ciMatrixLabels { inherit flake system; })
            );
            heavyLabels = labelsOf (
              builtins.deepSeq (ciMatrix.ciMatrixHeavyLabels {
                flake = unevaluatedFlake;
                inherit system;
              }) (ciMatrix.ciMatrixHeavyLabels { inherit flake system; })
            );
            warm = ciMatrix.ciMatrixWarm { inherit flake system; };
            warmLabels = labelsOf (
              builtins.deepSeq (ciMatrix.ciMatrixWarmLabels {
                flake = unevaluatedFlake;
                inherit system;
              }) (ciMatrix.ciMatrixWarmLabels { inherit flake system; })
            );
            noWarm = ciMatrix.ciMatrixWarm {
              flake = { };
              inherit system;
            };
            ambiguousWarmNameRefused = warmRefused {
              a-b.c = { };
              a.b-c = { };
            };
            invalidWarmNameRefused = warmRefused { common-next."m.x" = { }; };
            eval = ciMatrix.ciMatrixEval {
              inherit flake system;
              systemEntries = [
                "test-guest"
                "heavy-vm"
              ];
            };
            unknownSystemEntryRefused =
              !(builtins.tryEval (
                ciMatrix.ciMatrixEval {
                  inherit flake system;
                  systemEntries = [ "nixos-config-plain" ];
                }
              )).success;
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
              test-guest = "guest";
            };
            heavy = {
              heavy-vm = "vm";
              heavy-soak = "soak";
            };
            labels = {
              entries = [
                {
                  name = "deploy-system-deployed";
                  label = "d:system:deployed";
                }
                {
                  name = "deploy-user-deployed";
                  label = "d:user:deployed";
                }
                {
                  name = "devshell-default";
                  label = "s:default";
                }
                {
                  name = "home-config-home";
                  label = "h:home";
                }
                {
                  name = "nixos-config-plain";
                  label = "c:plain";
                }
                {
                  name = "package-package";
                  label = "p:package";
                }
                {
                  name = "system-config-manager";
                  label = "m:manager";
                }
                {
                  name = "test-guest";
                  label = "t:guest";
                }
                {
                  name = "test-unit";
                  label = "t:unit";
                }
              ];
              unique = true;
            };
            heavyLabels = {
              entries = [
                {
                  name = "heavy-soak";
                  label = "x:soak";
                }
                {
                  name = "heavy-vm";
                  label = "x:vm";
                }
              ];
              unique = true;
            };
            warm = {
              warm-common-next-deployed = "warm-deployed";
              warm-common-next-plain = "warm-plain";
              warm-common-next-x-plain = "warm-x-plain";
            };
            warmLabels = {
              entries = [
                {
                  name = "warm-common-next-deployed";
                  label = "w:deployed@common-next";
                }
                {
                  name = "warm-common-next-plain";
                  label = "w:plain@common-next";
                }
                {
                  name = "warm-common-next-x-plain";
                  label = "w:plain@common-next-x";
                }
              ];
              unique = true;
            };
            noWarm = { };
            ambiguousWarmNameRefused = true;
            invalidWarmNameRefused = true;
            eval = {
              package-package = "package";
              devshell-default = "devshell";
              test-unit = "unit";
              heavy-soak = "soak";
            };
            unknownSystemEntryRefused = true;
          };
        in
        assert lib.assertMsg (
          actual == expected
        ) "lib.ciMatrix: expected ${builtins.toJSON expected}, got ${builtins.toJSON actual}";
        pkgs.writeText "ci-matrix-test" (builtins.toJSON actual);
    };
}
