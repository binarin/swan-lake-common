{
  flake.nixosModules.personal-nix-cache =
    { config, lib, ... }:
    let
      cfg = config.swanLake.publicNixCache;
    in
    {
      key = "swan-lake-common.modules.nixos.personal-nix-cache";

      options.swanLake.publicNixCache.publicKey = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        description = "Public key for the B2-backed Nix cache. Until set, only existing substituters are used.";
      };

      config.nix.settings = {
        fallback = true;
        substituters = lib.mkIf (cfg.publicKey != null) [ "https://nix-cache.binarin.info" ];
        trusted-public-keys = lib.mkIf (cfg.publicKey != null) [ cfg.publicKey ];
      };
    };
}
