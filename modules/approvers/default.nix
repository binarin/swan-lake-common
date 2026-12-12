{
  self,
  inputs,
  lib,
  ...
}:
let
  approvers = import ./_lib.nix {
    inherit lib;
    inherit (self.lib) sshTrust;
  };
  nixosModule = {
    key = "swan-lake-common.modules.nixos.approvers";
    imports = [ (import ./_module.nix { inherit approvers; }) ];
  };
in
{
  imports = [ inputs.flake-parts.flakeModules.modules ];

  flake.lib.approvers = approvers;
  flake.modules.nixos.approvers = nixosModule;

  perSystem =
    { pkgs, ... }:
    {
      ciMatrixSystems = [ "test-approvers" ];
      tests = import ./_tests.nix {
        inherit
          pkgs
          inputs
          approvers
          nixosModule
          ;
        inherit (self.lib) sshTrust;
      };
    };
}
