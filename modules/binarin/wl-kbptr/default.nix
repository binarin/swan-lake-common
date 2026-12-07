{ ... }:
{
  # wl-kbptr's config is linked from the swan-lake-common checkout, so edits
  # apply at once: the configuration names that checkout `swan-lake-common` in
  # home.localCheckoutLinks.checkouts (null: the store copy).
  flake.homeModules.wl-kbptr =
    {
      pkgs,
      config,
      lib,
      ...
    }:
    {
      key = "swan-lake-common.modules.home.wl-kbptr";
      home.packages = [
        pkgs.wl-kbptr
      ];

      # Without a checkout configured, the config comes from the store.
      home.localCheckoutLinks.checkouts.swan-lake-common = lib.mkOptionDefault null;
      home.localCheckoutLinks.files."${lib.removePrefix "${config.home.homeDirectory}/" config.xdg.configHome}/wl-kbptr/config" =
        {
          checkout = "swan-lake-common";
          source = "modules/binarin/wl-kbptr/config";
          fallback = ./config;
        };
    };
}
