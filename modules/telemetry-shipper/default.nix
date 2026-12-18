{ inputs, self, ... }:
let
  module = {
    key = "swan-lake-common.modules.nixos.telemetry-shipper";
    imports = [ ./_module.nix ];
  };
in
{
  imports = [ inputs.flake-parts.flakeModules.modules ];

  flake.modules.nixos.telemetry-shipper = module;

  perSystem =
    { pkgs, ... }:
    {
      ciMatrixSystems = [ "test-telemetry-shipper" ];
      tests = import ./_tests.nix {
        inherit pkgs inputs module;
        monitored = self.nixosModules.monitored;
      };
    };
}
