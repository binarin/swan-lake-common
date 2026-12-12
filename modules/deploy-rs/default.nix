{ inputs, ... }:
let
  deployRs = import ./_lib.nix;
in
{
  # `(common.lib.deployRs pkgs).activate.nixos nixosConfigurations.<name>` is a
  # deploy-rs profile path, as upstream's `deploy-rs.lib.<system>.activate.nixos`;
  # `activate.systemManager systemConfigs.<name>` is one for system-manager.
  flake.lib.deployRs = deployRs;

  perSystem =
    { pkgs, ... }:
    {
      ciMatrixSystems = [ "test-deploy-rs-activate" ];
      tests.deploy-rs-activate = import ./_tests.nix { inherit pkgs inputs deployRs; };
    };
}
