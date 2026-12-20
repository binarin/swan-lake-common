{ inputs, self, ... }:
{
  imports = [ inputs.home-manager.flakeModules.home-manager ];
  flake.homeModules.local-checkout-links = ./_hm;
  perSystem = { pkgs, ... }: {
    ciMatrixSystems = [ "test-local-checkout-links-module" ];
    tests = import ./_tests {
      inherit pkgs inputs;
      module = self.homeModules.local-checkout-links;
    };
    # The full nspawn lifecycle needs a builder with uid-range or the root
    # driver, which no CI builder has; build it by hand (README.md).
    legacyPackages.local-checkout-links-activation = import ./_tests/activation.nix {
      inherit pkgs inputs;
      module = self.homeModules.local-checkout-links;
    };
  };
}
