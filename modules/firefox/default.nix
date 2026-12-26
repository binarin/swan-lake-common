{
  self,
  inputs,
  lib,
  ...
}:
let
  orgCaptureAddonId = "org-capture-dev@binarin";

  # Every extension the profiles get, by the name the other options use.
  # Those with an amoSlug are installed from addons.mozilla.org by policy.
  # writableStorage allows extensionStorage: only for extensions whose
  # storage.local is small plain settings, since writing it replaces the
  # extension's IndexedDB with a merged copy.
  extensions = {
    sidebery = {
      id = "{3c078156-979c-498b-8990-85f7987dd929}";
      amoSlug = "sidebery";
    };
    single-file = {
      id = "{531906d3-e22f-4a6c-a102-8057b88a1a63}";
      amoSlug = "single-file";
      writableStorage = true;
    };
    bitwarden = {
      id = "{446900e4-71c2-419f-a6a7-df9c091e268b}";
      amoSlug = "bitwarden-password-manager";
    };
    youtube-recommended-videos = {
      id = "myallychou@gmail.com";
      amoSlug = "youtube-recommended-videos";
    };
    tubearchivist-companion = {
      id = "{08f0f80f-2b26-4809-9267-287a5bdda2da}";
      amoSlug = "tubearchivist-companion";
      writableStorage = true;
    };
    kagi-search = {
      id = "search@kagi.com";
      amoSlug = "kagi-search-for-firefox";
    };
    ublock-origin = {
      id = "uBlock0@raymondhill.net";
      amoSlug = "ublock-origin";
    };
    org-capture.id = orgCaptureAddonId;
  };

  # Firefox's id for an extension's toolbar button (makeWidgetId in
  # ExtensionCommon.sys.mjs).
  widgetId =
    id:
    lib.concatMapStrings (c: if builtins.match "[a-z0-9_-]" c != null then c else "_") (
      lib.stringToCharacters (lib.toLower id)
    )
    + "-browser-action";

  # Names in `extensions` for extension buttons, Firefox widget ids for the
  # rest; "spring", "spacer" and "separator" are new special widgets.
  defaultToolbar = {
    navBar = [
      "sidebar-button"
      "back-button"
      "forward-button"
      "stop-reload-button"
      "spring"
      "urlbar-container"
      "spring"
      "unified-extensions-button"
      "tubearchivist-companion"
      "org-capture"
      "ublock-origin"
      "bitwarden"
      "sidebery"
      "single-file"
      "developer-button"
      "downloads-button"
    ];
    unpinned = [
      "youtube-recommended-videos"
      "kagi-search"
    ];
  };

  # null disables the command. Org Capture's keys repeat its manifest's
  # suggestions so that a profile where they were changed by hand gets them back.
  defaultShortcuts = {
    bitwarden = {
      _execute_browser_action = "Alt+Shift+V";
      _execute_sidebar_action = "Alt+V";
      autofill_login = "Alt+F";
      generate_password = null;
    };
    sidebery._execute_sidebar_action = "Alt+E";
    single-file.custom-command-0 = "Alt+K";
    org-capture = {
      _execute_browser_action = null;
      capture-template-1 = "Alt+C";
      capture-template-2 = "Alt+Z";
      capture-template-3 = "Alt+X";
      capture-template-4 = null;
    };
  };

  # Prefs that shape the window frame userChrome.css styles; the UI test
  # starts Firefox with these alone.
  frameSettings = {
    "browser.legacyUserProfileCustomizations.stylesheets" = true;
    "toolkit.legacyUserProfileCustomizations.stylesheets" = true;
    "browser.toolbars.bookmarks.visibility" = "never";
    # Pages and built-in pages in dark mode. It must be an int: Firefox
    # ignores a bool.
    "ui.systemUsesDarkTheme" = 1;
    "sidebar.revamp" = true;
    "sidebar.verticalTabs" = false;
  };

  theme = import ./_theme.nix;

  themeId =
    profile:
    "profile-theme-${
      lib.concatMapStrings (c: if builtins.match "[A-Za-z0-9._-]" c != null then c else "-") (
        lib.stringToCharacters profile
      )
    }@binarin";

  firefoxProfileSetupFn =
    {
      stdenvNoCC,
      python3,
    }:
    let
      python = python3.withPackages (ps: [ ps.cramjam ]);
    in
    stdenvNoCC.mkDerivation {
      pname = "firefox-profile-setup";
      version = "0.3.0";
      src = ../../tools/firefox-profile-setup;
      nativeBuildInputs = [ python ];
      buildInputs = [ python ];
      dontBuild = true;
      doCheck = true;
      checkPhase = ''
        runHook preCheck
        python3 -m unittest -v test_firefox_profile_setup test_storage test_toolbar
        runHook postCheck
      '';
      # Python resolves the symlink, so the script finds moz_idb next to it.
      installPhase = ''
        runHook preInstall
        install -Dm644 moz_idb.py -t $out/lib/firefox-profile-setup
        install -Dm755 firefox_profile_setup.py -t $out/lib/firefox-profile-setup
        mkdir -p $out/bin
        ln -s $out/lib/firefox-profile-setup/firefox_profile_setup.py $out/bin/firefox-profile-setup
        runHook postInstall
      '';
      meta.mainProgram = "firefox-profile-setup";
    };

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
      addonId = orgCaptureAddonId;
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
    { config, pkgs, ... }:
    {
      packages.org-capture-extension = pkgs.callPackage orgCaptureExtensionFn { };
      packages.firefox-profile-setup = pkgs.callPackage firefoxProfileSetupFn { };

      ciMatrixSystems = [ "test-firefox-profile-setup" ];
      tests.firefox-ui = import ./_ui-test.nix {
        inherit pkgs frameSettings theme;
        sidebarId = extensions.sidebery.id;
      };
      tests.firefox-profile-themes = import ./_theme-tests.nix {
        inherit pkgs inputs themeId;
        inherit (self.lib) colourSchemes;
        module = self.homeModules.firefox;
      };
      tests.firefox-profile-setup = import ./_tests.nix {
        inherit
          pkgs
          inputs
          extensions
          ;
        module = self.homeModules.firefox;
        firefoxProfileSetup = config.packages.firefox-profile-setup;
        orgCaptureExtension = config.packages.org-capture-extension;
      };
    };

  # Policies go here rather than into home-manager's programs.firefox.policies:
  # Firefox reads /etc/firefox/policies/policies.json in place of the policies
  # built into the package, so on a machine with this module home-manager's
  # would be ignored.
  flake.nixosModules.firefox =
    {
      lib,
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
          policies = {
            # Firefox updates them from addons.mozilla.org.
            ExtensionSettings = lib.mapAttrs' (
              _: ext:
              lib.nameValuePair ext.id {
                installation_mode = "force_installed";
                install_url = "https://addons.mozilla.org/firefox/downloads/latest/${ext.amoSlug}/latest.xpi";
              }
            ) (lib.filterAttrs (_: ext: ext ? amoSlug) extensions);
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
      inherit (config.programs.firefox) profilesPath;
      json = (pkgs.formats.json { }).type;
      profilesDir =
        if lib.hasPrefix "/" profilesPath then
          profilesPath
        else
          "${config.home.homeDirectory}/${profilesPath}";
      baseSettings = frameSettings // {
        "xpinstall.signatures.required" = false;
        "browser.aboutConfig.showWarning" = false;
        "browser.newtabpage.enabled" = false;
        "browser.search.suggest.enabled" = true;
        "browser.sessionstore.restore_on_demand" = true;
        "browser.sessionstore.restore_pinned_tabs_on_demand" = false;
        "browser.startup.homepage" = "about:blank";
        "browser.startup.page" = 3;
        "browser.tabs.closeWindowWithLastTab" = false;
        "browser.tabs.hoverPreview.enabled" = true;
        "browser.urlbar.suggest.searches" = true;
        "devtools.chrome.enabled" = true;
        "devtools.debugger.prompt-connection" = false;
        "devtools.debugger.remote-enabled" = true;
        "extensions.autoDisableScopes" = 0;
        # Otherwise Firefox marks an extension's storage as migrated when it
        # installs it, and never imports the storage.js that
        # firefox-profile-setup wrote into a new profile. Uninstalling an
        # extension then leaves its storage in the profile.
        "extensions.webextensions.keepStorageOnUninstall" = true;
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
        "svg.context-properties.content.enabled" = true;
        "toolkit.tabbox.switchByScrolling" = false;
        "ui.key.chromeAccess" = 3; # Ctrl-Shift
        "ui.key.contentAccess" = 5; # Alt-Shift
        "ui.key.menuAccessKey" = -1;
      };
    in
    {
      key = "swan-lake-common.modules.home.firefox";

      imports = [
        # stylix.fonts supplies the font settings.
        self.homeModules.stylix
        {
          options.programs.firefox.profiles = lib.mkOption {
            type = lib.types.attrsOf (
              lib.types.submodule (
                { name, config, ... }:
                {
                  options.colourScheme = lib.mkOption {
                    type =
                      let
                        colour = lib.types.strMatching "#[0-9a-fA-F]{6}";
                        scheme = lib.types.submodule {
                          options.name = lib.mkOption {
                            type = lib.types.str;
                            description = "The theme's name in Firefox.";
                          };
                          options.palette = lib.mkOption {
                            type = lib.types.attrsOf colour;
                            default = { };
                            description = "The scheme's colours by name.";
                          };
                          options.roles = lib.mapAttrs (
                            _: description:
                            lib.mkOption {
                              type = colour;
                              inherit description;
                            }
                          ) theme.roles;
                        };
                      in
                      lib.types.coercedTo (lib.types.enum (lib.attrNames self.lib.colourSchemes)) (
                        n: self.lib.colourSchemes.${n}
                      ) scheme;
                    default = "zenburn";
                    description = ''
                      The profile's colours: a name in `lib.colourSchemes`, or
                      a scheme. The profile gets an extension that
                      applies a theme generated from it, installed in that
                      profile only.
                    '';
                  };
                  config.extensions.packages = [
                    (theme.package pkgs {
                      id = themeId name;
                      inherit (config.colourScheme) name roles;
                    })
                  ];
                }
              )
            );
          };
        }
      ];

      # Extends home-manager's profile submodule, so the base applies to
      # profiles that consumers declare too.
      options.programs.firefox.profiles = lib.mkOption {
        type = lib.types.attrsOf (
          lib.types.submodule {
            options.extensionShortcuts = lib.mkOption {
              type = lib.types.submodule {
                options = lib.mapAttrs (
                  name: _:
                  lib.mkOption {
                    type = lib.types.attrsOf (lib.types.nullOr lib.types.str);
                    default = { };
                    description = "Shortcuts of ${name}'s commands, by command name; null disables one.";
                  }
                ) extensions;
              };
              default = { };
              description = ''
                Extension keyboard shortcuts that `firefox-profile-setup <profile>`
                writes into the profile. Commands left out keep what the profile has.
              '';
            };
            options.toolbar = {
              navBar = lib.mkOption {
                type = lib.types.listOf lib.types.str;
                description = ''
                  The nav-bar's buttons in order: extension names for their buttons,
                  Firefox widget ids (such as `urlbar-container`) for the rest, and
                  `spring`, `spacer` or `separator`. `firefox-profile-setup <profile>`
                  moves them there; buttons not listed stay where they are.
                '';
              };
              unpinned = lib.mkOption {
                type = lib.types.listOf (lib.types.enum (lib.attrNames extensions));
                description = "Extensions whose buttons stay in the extensions panel, in order.";
              };
            };
            options.extensionStorage = lib.mkOption {
              type = lib.types.submodule {
                options = lib.mapAttrs (
                  name: _:
                  lib.mkOption {
                    type = lib.types.attrsOf json;
                    default = { };
                    description = "storage.local keys of ${name}.";
                  }
                ) (lib.filterAttrs (_: ext: ext.writableStorage or false) extensions);
              };
              default = { };
              description = ''
                storage.local keys that `firefox-profile-setup <profile>` merges
                into the profile, by extension: objects are merged recursively,
                other values replaced, undeclared keys kept. A leaf
                `{ _secretFile = "/path"; }` is the file's content without its
                trailing newline, read when the helper runs; a key whose secret
                file cannot be read is skipped.
              '';
            };
            config = {
              userChrome = lib.mkDefault (builtins.readFile ./userChrome.css);
              extensions.packages = [
                self.packages.${pkgs.stdenv.hostPlatform.system}.org-capture-extension
              ];
              settings = lib.mapAttrs (_: lib.mkDefault) baseSettings;
              extensionShortcuts = lib.mapAttrs (_: lib.mapAttrs (_: lib.mkDefault)) defaultShortcuts;
              toolbar = lib.mapAttrs (_: lib.mkDefault) defaultToolbar;
            };
          }
        );
      };

      # Firefox reads managed storage from native manifests in ~/.mozilla, even
      # with the profiles in ~/.config/mozilla; it applies to every profile and
      # the extension cannot change it.
      options.programs.firefox.extensionManagedStorage = lib.mkOption {
        type = lib.types.submodule {
          options = lib.mapAttrs (
            name: _:
            lib.mkOption {
              type = lib.types.attrsOf json;
              default = { };
              description = "storage.managed keys of ${name}.";
            }
          ) extensions;
        };
        default = { };
        description = "storage.managed contents of the extensions, by extension name.";
      };

      options.programs.firefox.profileSetupSpec = lib.mkOption {
        type = lib.types.package;
        internal = true;
        readOnly = true;
        description = "The firefox-profile-setup spec of every profile.";
      };

      config = {
        impermanence.local-directories = [ ".config/mozilla/firefox" ];

        # Sidebery marks the title of a window while its panel is open;
        # userChrome.css matches this zero-width space.
        programs.firefox.extensionManagedStorage.sidebery.settings = {
          markWindow = lib.mkDefault true;
          markWindowPreface = lib.mkDefault (builtins.fromJSON ''"\u200b"'');
        };
        # Sidebery takes its colours from the profile's theme. Its active
        # panel button would be outlined in the scheme's accent (tab_line);
        # keep its own subtle outline. Its top bar would share the toolbar
        # colour with the gap around it; halfway between body and toolbar
        # sets it apart in any scheme. Managed storage is shared by every
        # profile, so this CSS names no colours.
        programs.firefox.extensionManagedStorage.sidebery.sidebarCSS = lib.mkDefault ''
          #root[data-toolbar-color-scheme="dark"] {
            --nav-btn-active-shadow: inset 0 0 0 1px #ffffff12, 0 1px 3px 0 #00000036;
          }
          #root .NavigationBar {
            background-color: color-mix(in srgb, var(--frame-bg) 50%, var(--toolbar-bg));
            box-shadow: none;
          }
        '';

        home.file = lib.mapAttrs' (
          name: data:
          lib.nameValuePair ".mozilla/managed-storage/${extensions.${name}.id}.json" {
            text = builtins.toJSON {
              name = extensions.${name}.id;
              description = "${name} settings";
              type = "storage";
              inherit data;
            };
          }
        ) (lib.filterAttrs (_: data: data != { }) config.programs.firefox.extensionManagedStorage);

        programs.firefox.profileSetupSpec = pkgs.writeText "firefox-profile-setup.json" (
          builtins.toJSON {
            profiles = lib.mapAttrs (_: profile: {
              dir = "${profilesDir}/${profile.path}";
              extensions = lib.mapAttrs (name: commands: {
                inherit (extensions.${name}) id;
                inherit commands;
              }) (lib.filterAttrs (_: commands: commands != { }) profile.extensionShortcuts);
              storage = lib.mapAttrs (name: values: {
                inherit (extensions.${name}) id;
                inherit values;
              }) (lib.filterAttrs (_: values: values != { }) profile.extensionStorage);
              toolbar =
                let
                  widget = name: if extensions ? ${name} then widgetId extensions.${name}.id else name;
                in
                {
                  nav-bar = map widget profile.toolbar.navBar;
                  unified-extensions-area = map widget profile.toolbar.unpinned;
                  # userChrome.css hides the tab strip; this takes its buttons
                  # off the nav-bar, and declaring it keeps Firefox from
                  # restoring its defaults.
                  TabsToolbar = [
                    "tabbrowser-tabs"
                    "new-tab-button"
                    "alltabs-button"
                  ];
                };
            }) config.programs.firefox.profiles;
          }
        );

        home.packages = [
          (pkgs.writeShellScriptBin "firefox" ''
            exec firefox-devedition "$@"
          '')
          (pkgs.writeShellScriptBin "x-www-browser" ''
            exec firefox-devedition "$@"
          '')
          (pkgs.writeShellScriptBin "firefox-profile-setup" ''
            exec ${
              lib.getExe self.packages.${pkgs.stdenv.hostPlatform.system}.firefox-profile-setup
            } --spec ${config.programs.firefox.profileSetupSpec} "$@"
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
