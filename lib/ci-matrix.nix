# A flake's CI matrix: one entry per output that CI builds, each by its
# own job, under a name that is the job's and its GC root slot's. The rules
# and names are those of nixos-config's former `ncf ci matrix`:
#
# - deploy-<profile>-<node>: every deploy-rs profile;
# - nixos-config-<name>: a nixosConfiguration that is no deploy node, unless
#   its `ci.doBuild` is false;
# - home-config-<name>: every homeConfiguration;
# - package-<name>, devshell-<name>: the system's packages and devShells;
# - system-config-<name>: a systemConfig that is no deploy node;
# - test-<name>: the system's legacyPackages.tests.
#
# ciMatrixHeavy is the separate set heavy-<name> of legacyPackages.heavy.
# Configurations are not per system: they are in every system's matrix.
{ lib }:
let
  prefixed = prefix: lib.mapAttrs' (name: lib.nameValuePair "${prefix}-${name}");
in
{
  ciMatrix =
    { flake, system }:
    let
      deployNodes = flake.deploy.nodes or { };
      notDeployed = lib.filterAttrs (name: _: !deployNodes ? ${name});
      deployProfiles = lib.concatMapAttrs (
        node: nodeConfig:
        lib.mapAttrs' (profile: profileConfig: lib.nameValuePair "deploy-${profile}-${node}" profileConfig.path) (
          nodeConfig.profiles or { }
        )
      ) deployNodes;
      nixosToplevels = lib.mapAttrs (_: nixos: nixos.config.system.build.toplevel) (
        lib.filterAttrs (_: nixos: nixos.config.ci.doBuild or true) (
          notDeployed (flake.nixosConfigurations or { })
        )
      );
      homeActivations = lib.mapAttrs (_: home: home.activationPackage) (flake.homeConfigurations or { });
    in
    deployProfiles
    // prefixed "nixos-config" nixosToplevels
    // prefixed "home-config" homeActivations
    // prefixed "package" (flake.packages.${system} or { })
    // prefixed "devshell" (flake.devShells.${system} or { })
    // prefixed "system-config" (notDeployed (flake.systemConfigs or { }))
    // prefixed "test" (flake.legacyPackages.${system}.tests or { });

  ciMatrixHeavy = { flake, system }: prefixed "heavy" (flake.legacyPackages.${system}.heavy or { });
}
