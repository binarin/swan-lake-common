{ inputs, ... }:
let
  module = {
    key = "swan-lake-common.modules.nixos.userspace-tailnet";
    imports = [ ./_module.nix ];
  };
in
{
  imports = [ inputs.flake-parts.flakeModules.modules ];

  flake.modules.nixos.userspace-tailnet = module;

  perSystem =
    { pkgs, ... }:
    {
      ciMatrixSystems = [
        "test-userspace-tailnet"
        "heavy-userspace-tailnet-vm-test"
      ];
      tests = import ./_tests.nix { inherit pkgs inputs module; };

      # A heavy test (modules/ci-matrix.nix); run it with
      # `nix build -L .#legacyPackages.x86_64-linux.heavy.userspace-tailnet-vm-test`.
      heavy.userspace-tailnet-vm-test = import ./_vm-test.nix {
        inherit pkgs module;
        inherit (inputs.self.lib) testCA;
      };
    };
}
