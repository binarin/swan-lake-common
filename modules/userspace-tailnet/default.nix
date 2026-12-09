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
      checks = import ./_tests.nix { inherit pkgs inputs module; };

      # Not a flake check (CI runners lack kvm); run it with
      # `nix build -L .#legacyPackages.x86_64-linux.userspace-tailnet-vm-test`.
      legacyPackages.userspace-tailnet-vm-test = import ./_vm-test.nix { inherit pkgs module; };
    };
}
