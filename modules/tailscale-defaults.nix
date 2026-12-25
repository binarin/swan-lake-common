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
        # switch-to-configuration restarts a changed unit only while it is
        # active, so keep this oneshot active to have changed set flags
        # reapplied. PartOf reruns it whenever tailscaled restarts.
        systemd.services.tailscaled-set = {
          partOf = [ "tailscaled.service" ];
          serviceConfig.RemainAfterExit = true;
          # Temporary until every machine has switched once (SL-704): a
          # switch starts the active targets' new wants, so this starts a
          # tailscaled-set that an older configuration left inactive.
          wantedBy = [ "multi-user.target" ];
        };
      };
    };
}
