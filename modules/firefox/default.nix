{ self, ... }:
let
  # The .xpi in home-manager's extensions.packages layout. The icon is the Org
  # mode unicorn from orgmode.org's sources (GNU FDL 1.3), fetched rather than
  # committed.
  orgCaptureExtensionFn =
    {
      lib,
      stdenvNoCC,
      fetchurl,
      zip,
    }:
    let
      addonId = "org-capture-dev@binarin";
      manifest = lib.importJSON ./org-capture-extension/manifest.json;
      icon = fetchurl {
        url = "https://git.sr.ht/~bzg/orgweb/blob/25e338ad55149a2fc6b995c3ee4efa72bd6eb980/resources/img/org-mode-unicorn-borderless-icon.svg";
        hash = "sha256-hIiy8OwzABnm1ZlXSahftO1g7F9AvkLfae8DLGYiVmY=";
      };
    in
    stdenvNoCC.mkDerivation {
      pname = "org-capture-extension";
      inherit (manifest) version;
      src = ./org-capture-extension;
      nativeBuildInputs = [ zip ];

      buildPhase = ''
        runHook preBuild
        mkdir -p icons
        cp ${icon} icons/org-mode-unicorn.svg
        find . -type f -exec chmod 644 {} +
        TZ=UTC find . -exec touch -h -t 198001010000 {} +
        find . -type f | sed 's|^\./||' | LC_ALL=C sort > "$NIX_BUILD_TOP/files"
        TZ=UTC zip -X -D "$NIX_BUILD_TOP/extension.xpi" -@ < "$NIX_BUILD_TOP/files"
        runHook postBuild
      '';

      installPhase = ''
        runHook preInstall
        dir=$out/share/mozilla/extensions/{ec8030f7-c20a-464f-9b0e-13a3a9e97384}
        mkdir -p "$dir"
        cp "$NIX_BUILD_TOP/extension.xpi" "$dir/${addonId}.xpi"
        runHook postInstall
      '';

      passthru = { inherit addonId; };
    };
in
{
  perSystem =
    { pkgs, ... }:
    {
      packages.org-capture-extension = pkgs.callPackage orgCaptureExtensionFn { };
    };

  # Policies go here rather than into home-manager's programs.firefox.policies:
  # Firefox reads /etc/firefox/policies/policies.json in place of the policies
  # built into the package, so on a machine with this module home-manager's
  # would be ignored.
  flake.nixosModules.firefox =
    {
      pkgs,
      ...
    }:
    let
      # Installed from addons.mozilla.org in every profile; Firefox updates them.
      amoExtensions = {
        "{3c078156-979c-498b-8990-85f7987dd929}" = "sidebery";
        "{531906d3-e22f-4a6c-a102-8057b88a1a63}" = "single-file";
        "{446900e4-71c2-419f-a6a7-df9c091e268b}" = "bitwarden-password-manager";
        "myallychou@gmail.com" = "youtube-recommended-videos";
        "{08f0f80f-2b26-4809-9267-287a5bdda2da}" = "tubearchivist-companion";
      };
    in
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
          policies = {
            ExtensionSettings = builtins.mapAttrs (_: slug: {
              installation_mode = "force_installed";
              install_url = "https://addons.mozilla.org/firefox/downloads/latest/${slug}/latest.xpi";
            }) amoExtensions;
            # Locks browser.shell.checkDefaultBrowser to false, which also gates
            # the default-browser screens of a new profile's onboarding.
            DontCheckDefaultBrowser = true;
          };
        };
      };
    };

  # Plain `firefox` opens the default, personal profile; other profiles need
  # their own Wayland app id (`--name firefox-<name>`) for window rules to
  # tell them apart.
  flake.homeModules.firefox =
    {
      config,
      lib,
      pkgs,
      ...
    }:
    let
      inherit (config.stylix) fonts;
      baseSettings = {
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
        # The built-in theme following the system colour scheme, which the
        # next pref forces to dark. It must be an int: Firefox ignores a bool.
        "extensions.activeThemeID" = "default-theme@mozilla.org";
        "ui.systemUsesDarkTheme" = 1;
        "extensions.autoDisableScopes" = 0;
        "font.name.monospace.x-western" = fonts.monospace.name;
        "font.name.sans-serif.x-western" = fonts.sansSerif.name;
        "font.name.serif.x-western" = fonts.serif.name;
        "font.minimum-size.x-western" = 16;
        "font.size.monospace.x-western" = 16;
        # Stylix sizes are in points; Firefox wants whole pixels.
        "font.size.variable.x-western" = builtins.floor (fonts.sizes.applications * 4.0 / 3.0 + 0.5);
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
    in
    {
      key = "swan-lake-common.modules.home.firefox";

      # stylix.fonts supplies the font settings.
      imports = [
        self.homeModules.stylix
      ];

      # Extends home-manager's profile submodule, so the base applies to
      # profiles that consumers declare too.
      options.programs.firefox.profiles = lib.mkOption {
        type = lib.types.attrsOf (
          lib.types.submodule {
            userChrome = lib.mkDefault (builtins.readFile ./userChrome.css);
            extensions.packages = [
              self.packages.${pkgs.stdenv.hostPlatform.system}.org-capture-extension
            ];
            settings = lib.mapAttrs (_: lib.mkDefault) baseSettings;
          }
        );
      };

      config = {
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
          # The personal profile. Its path is the name of an existing profile
          # directory: renaming it would start an empty profile.
          profiles.dev-edition-default = {
            id = 0;
            isDefault = true;
          };
        };
      };
    };
}
