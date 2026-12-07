{ ... }:
{
  # wprintidle-c's daemon, which tracks the Wayland idle time. nixpkgs has no
  # wprintidle-c: the configuration's pkgs provide it (an overlay building
  # github:devrintalen/wprintidle-c), or the configuration sets `package`.
  # Without either the module does nothing.
  flake.homeModules.wprintidle =
    {
      config,
      lib,
      pkgs,
      ...
    }:
    let
      cfg = config.services.wprintidle-c;
    in
    {
      key = "swan-lake-common.modules.home.wprintidle";

      options.services.wprintidle-c.package = lib.mkOption {
        type = lib.types.nullOr lib.types.package;
        default = pkgs.wprintidle-c or null;
        defaultText = lib.literalExpression "pkgs.wprintidle-c or null";
        description = "wprintidle-c, with bin/wprintidle-c-daemon. null: no daemon.";
      };

      config = lib.mkIf (cfg.package != null) {
        home.packages = [ cfg.package ];

        systemd.user.services.wprintidle-c = {
          Unit = {
            Description = "wprintidle-c Wayland idle tracker";
            PartOf = [ "graphical-session.target" ];
            After = [ "graphical-session.target" ];
            Wants = [ "graphical-session.target" ];
          };

          Service = {
            ExecStart = "${cfg.package}/bin/wprintidle-c-daemon 1000";
            Restart = "on-failure";
            RestartSec = 5;
          };

          Install = {
            WantedBy = [ "graphical-session.target" ];
          };
        };
      };
    };
}
