{ inputs, self, ... }:
{
  imports = [ inputs.home-manager.flakeModules.home-manager ];
  flake.homeModules.local-checkout-links = ./_hm;
  perSystem = { pkgs, ... }: {
    ciMatrixSystems = [
      "test-local-checkout-links-module"
      "heavy-local-checkout-links-activation"
    ];
    tests = import ./_tests {
      inherit pkgs inputs;
      module = self.homeModules.local-checkout-links;
    };
    # The full nspawn lifecycle needs a container-capable builder or root
    # driver: a heavy test (modules/ci-matrix.nix), run with
    # `nix build -L .#legacyPackages.x86_64-linux.heavy.local-checkout-links-activation`.
    heavy.local-checkout-links-activation = import ./_tests/activation.nix {
      inherit pkgs inputs;
      module = self.homeModules.local-checkout-links;
    };
  };
}
