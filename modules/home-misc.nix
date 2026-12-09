{
  flake.homeModules.home-misc =
    { config, lib, ... }:
    {
      key = "swan-lake-common.modules.home.home-misc";

      config = {
        home.localCheckoutLinks.checkouts.nixos-config = lib.mkDefault "${config.home.homeDirectory}/personal-workspace/swan-lake-umbrella/nixos-config";
        news.display = "silent";
        xdg.userDirs.setSessionVariables = false; # 26.05 default
        home.keyboard = lib.mkDefault null;
        home.activation = {
          removeCommonConfictingFiles = lib.hm.dag.entryBefore [ "checkLinkTargets" ] ''
            $DRY_RUN_CMD rm -fv ~/.gtkrc-2.0 ~/.gtkrc-2.0.backup
            $DRY_RUN_CMD rm -fv ~/.config/emacs/{early-,}init.el{,c}
          '';
        };
      };
    };
}
