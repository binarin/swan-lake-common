# A flake's CI matrix: one entry per output that CI builds, each by its
# own job, under a name that is its GC root slot's and a short label that
# is the job's title. The rules, names and labels are those of
# nixos-config's former `ncf ci matrix`:
#
# - deploy-<profile>-<node> (d:<profile>:<node>): every deploy-rs profile;
# - nixos-config-<name> (c:<name>): a nixosConfiguration that is no deploy
#   node, unless its `ci.doBuild` is false;
# - home-config-<name> (h:<name>): every homeConfiguration;
# - package-<name> (p:<name>), devshell-<name> (s:<name>): the system's
#   packages and devShells;
# - system-config-<name> (m:<name>): a systemConfig that is no deploy node;
# - test-<name> (t:<name>): the system's legacyPackages.tests.
#
# ciMatrixHeavy is the separate set heavy-<name> (x:<name>) of
# legacyPackages.heavy. ciMatrixWarm is the separate set
# warm-<set>-<machine> (w:<machine>@<set>): the toplevel of each of the
# flake's warmConfigurations.<set>.<machine>, a machine evaluated on a common
# set it is not on. Configurations are not per system: they are in every
# system's matrix.
#
# ciMatrix, ciMatrixHeavy and ciMatrixWarm map each name to its output.
# ciMatrixLabels, ciMatrixHeavyLabels and ciMatrixWarmLabels list the same
# entries, by name, as { name, label }: what CI's defining job emits. A
# label comes with its name from the same kind below, so the two cannot
# drift apart.
#
# Listing the entries' names or labels forces no output, except that the
# `ci.doBuild` filter evaluates each nixosConfiguration that is no deploy
# node far enough to read that option.
#
# ciMatrixEval is what checks.eval evaluates in one nix process: the
# entries of ciMatrix and ciMatrixHeavy that are no system, by kind
# (packages, devShells, tests and heavy entries), less the test-<name> and
# heavy-<name> entries named in `systemEntries` (perSystem.ciMatrixSystems,
# ../modules/ci-matrix.nix).
{ lib }:
let
  # The entries of one kind: <namePrefix>-<key>, labelled <labelPrefix>:<key>,
  # each { label, output } with the output left unevaluated.
  ofKind =
    namePrefix: labelPrefix:
    lib.mapAttrs' (
      key: output:
      lib.nameValuePair "${namePrefix}-${key}" {
        label = "${labelPrefix}:${key}";
        inherit output;
      }
    );

  packageEntries =
    { flake, system }:
    ofKind "package" "p" (flake.packages.${system} or { })
    // ofKind "devshell" "s" (flake.devShells.${system} or { });
  testEntries = { flake, system }: ofKind "test" "t" (flake.legacyPackages.${system}.tests or { });
  heavyEntries = { flake, system }: ofKind "heavy" "x" (flake.legacyPackages.${system}.heavy or { });

  # Refuses names that collide (set a-b with machine c, set a with machine
  # b-c) or that no CI job can take, rather than dropping or renaming one.
  warmEntries =
    { flake, system }:
    let
      entries = lib.concatLists (
        lib.mapAttrsToList (
          set:
          lib.mapAttrsToList (
            machine: nixos: {
              name = "warm-${set}-${machine}";
              value = {
                label = "w:${machine}@${set}";
                output = nixos.config.system.build.toplevel;
              };
            }
          )
        ) (flake.warmConfigurations or { })
      );
      names = map (entry: entry.name) entries;
      invalid = lib.filter (name: builtins.match "[A-Za-z0-9_-]+" name == null) names;
      duplicate = lib.filter (name: lib.count (other: other == name) names > 1) (lib.unique names);
    in
    if invalid != [ ] then
      throw "warmConfigurations give entry names outside [A-Za-z0-9_-]: ${toString invalid}"
    else if duplicate != [ ] then
      throw "warmConfigurations give the same entry name twice: ${toString duplicate}"
    else
      lib.listToAttrs entries;

  matrixEntries =
    { flake, system }:
    let
      deployNodes = flake.deploy.nodes or { };
      notDeployed = lib.filterAttrs (name: _: !deployNodes ? ${name});
      deployProfiles = lib.concatMapAttrs (
        node: nodeConfig:
        lib.mapAttrs' (
          profile: profileConfig:
          lib.nameValuePair "deploy-${profile}-${node}" {
            label = "d:${profile}:${node}";
            output = profileConfig.path;
          }
        ) (nodeConfig.profiles or { })
      ) deployNodes;
      nixosToplevels = lib.mapAttrs (_: nixos: nixos.config.system.build.toplevel) (
        lib.filterAttrs (_: nixos: nixos.config.ci.doBuild or true) (
          notDeployed (flake.nixosConfigurations or { })
        )
      );
      homeActivations = lib.mapAttrs (_: home: home.activationPackage) (flake.homeConfigurations or { });
    in
    deployProfiles
    // ofKind "nixos-config" "c" nixosToplevels
    // ofKind "home-config" "h" homeActivations
    // packageEntries { inherit flake system; }
    // ofKind "system-config" "m" (notDeployed (flake.systemConfigs or { }))
    // testEntries { inherit flake system; };

  outputs = lib.mapAttrs (_: entry: entry.output);
  labels = lib.mapAttrsToList (
    name: entry: {
      inherit name;
      inherit (entry) label;
    }
  );
in
{
  ciMatrix = args: outputs (matrixEntries args);
  ciMatrixLabels = args: labels (matrixEntries args);

  ciMatrixHeavy = args: outputs (heavyEntries args);
  ciMatrixHeavyLabels = args: labels (heavyEntries args);

  ciMatrixWarm = args: outputs (warmEntries args);
  ciMatrixWarmLabels = args: labels (warmEntries args);

  ciMatrixEval =
    {
      flake,
      system,
      systemEntries,
    }:
    let
      candidates = outputs (
        packageEntries { inherit flake system; }
        // testEntries { inherit flake system; }
        // heavyEntries { inherit flake system; }
      );
      unknown = lib.filter (
        name: !(lib.hasPrefix "test-" name || lib.hasPrefix "heavy-" name) || !candidates ? ${name}
      ) systemEntries;
    in
    if unknown != [ ] then
      throw "ciMatrixSystems names no test-<name> or heavy-<name> entry: ${toString unknown}"
    else
      removeAttrs candidates systemEntries;
}
