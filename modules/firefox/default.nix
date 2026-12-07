{ self, ... }:
{
  flake.nixosModules.firefox =
    {
      pkgs,
      ...
    }:
    {
      key = "swan-lake-common.modules.nixos.firefox";

      config = {
        programs.firefox = {
          enable = true;
          package = pkgs.firefox-devedition;
          languagePacks = [
            "en-US"
            "en-GB"
            "nl"
            "ru"
            "es-ES"
          ];
        };
      };
    };

  flake.homeModules.firefox =
    {
      config,
      lib,
      pkgs,
      ...
    }:
    {
      key = "swan-lake-common.modules.home.firefox";
      imports = [
        self.homeModules.stylix
      ];

      config = {
        stylix.targets.firefox.enable = true;
        stylix.targets.firefox.profileNames = [ "dev-edition-default" ];
        stylix.targets.firefox.firefoxGnomeTheme.enable = true;

        impermanence.local-directories = [ ".config/mozilla/firefox" ];

        home.packages = [
          (pkgs.writeShellScriptBin "firefox" ''
            exec firefox-devedition "$@"
          '')
          (pkgs.writeShellScriptBin "x-www-browser" ''
            exec firefox-devedition "$@"
          '')
        ];

        programs.firefox = {
          enable = true;
          package = pkgs.firefox-devedition;
          configPath = "${config.xdg.configHome}/mozilla/firefox";
          profiles.dev-edition-default = {
            id = 0;
            isDefault = true;

            userChrome = (builtins.readFile ./userChrome.css);

            userContent = "";

            settings = {
              "xpinstall.signatures.required" = false;
              "browser.aboutConfig.showWarning" = false;
              "browser.legacyUserProfileCustomizations.stylesheets" = true;
              "browser.search.suggest.enabled" = true;
              "browser.sessionstore.restore_on_demand" = true;
              "browser.sessionstore.restore_pinned_tabs_on_demand" = false;
              "browser.startup.page" = 3;
              "browser.tabs.closeWindowWithLastTab" = false;
              "browser.tabs.hoverPreview.enabled" = true;
              "browser.urlbar.suggest.searches" = true;
              "devtools.chrome.enabled" = true;
              "devtools.debugger.prompt-connection" = false;
              "devtools.debugger.remote-enabled" = true;
              "extensions.activeThemeID" = "default-theme@mozilla.org";
              "ui.systemUsesDarkTheme" = true;
              "font.minimum-size.x-western" = lib.mkForce 16;
              "font.size.monospace.x-western" = lib.mkForce 16;
              "gfx.webrender.all" = true;
              "intl.accept_languages" = "en,nl,ru";
              "layers.acceleration.force-enabled" = true;
              "media.autoplay.blocking_policy" = 2;
              "media.videocontrols.picture-in-picture.enable-when-switching-tabs.enabled" = true;
              "network.protocol-handler.external.zoommtg" = false;
              "privacy.clearOnShutdown_v2.cookiesAndStorage" = false;
              "privacy.clearOnShutdown_v2.historyFormDataAndDownloads" = false;
              "privacy.sanitize.sanitizeOnShutdown" = false;
              "sidebar.revamp" = true;
              "sidebar.verticalTabs" = false;
              "svg.context-properties.content.enabled" = true;
              "toolkit.legacyUserProfileCustomizations.stylesheets" = true;
              "toolkit.tabbox.switchByScrolling" = false;
              "ui.key.chromeAccess" = 3; # Ctrl-Shift
              "ui.key.contentAccess" = 5; # Alt-Shift
              "ui.key.menuAccessKey" = -1;
            };
          };
        };
      };
    };
}
