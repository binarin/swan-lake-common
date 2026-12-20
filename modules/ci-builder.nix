{ ... }:
{
  flake.nixosModules.ci-builder =
    { ... }:
    {
      key = "swan-lake-common.modules.nixos.ci-builder";

      # CI builders must see fresh cache pushes instead of rebuilding paths that
      # were missing during the default one-hour negative cache lifetime.
      nix.settings.narinfo-cache-negative-ttl = 60;
    };
}
