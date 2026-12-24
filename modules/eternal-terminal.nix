{ ... }:
{
  # Empty: kept while nixos-config's baseline imports it; drop it once
  # nothing does.
  flake.nixosModules.eternal-terminal = {
    key = "swan-lake-common.modules.nixos.eternal-terminal";
  };
}
