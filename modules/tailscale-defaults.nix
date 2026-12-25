{ ... }:
{
  flake.nixosModules.tailscale-defaults =
    { config, lib, ... }:
    let
      cfg = config.services.tailscale;
      # Same condition under which nixpkgs defines tailscaled-set.
      hasSetUnit = cfg.enable && (cfg.extraSetFlags != [ ] || cfg.relayServerPort != null);
    in
    {
      key = "swan-lake-common.modules.nixos.tailscale-defaults";

      config = lib.mkIf hasSetUnit {
        # A switch restarts a changed unit only while it is active, so the
        # oneshot stays active to have changed set flags applied on switch.
        # PartOf keeps it re-applying whenever tailscaled restarts.
        systemd.services.tailscaled-set = {
          partOf = [ "tailscaled.service" ];
          serviceConfig.RemainAfterExit = true;
        };
      };
    };
}
