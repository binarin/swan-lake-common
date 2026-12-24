{
  self,
  lib,
  ...
}:
{
  # niri from unstable with two patches, beside nixpkgs' niri: the compositor
  # of the niri module below, and the niri that the home modules' scripts run
  # `niri msg` with, so they speak its IPC.
  flake.overlays.niri-patched =
    final: prev:
    lib.optionalAttrs (prev ? bleeding) {
      # from unstable to get 26.04
      niri-patched = final.bleeding.niri.overrideAttrs (prevAttrs: {
        patches = prevAttrs.patches ++ [
          # my experimental patch for tile coords exposure
          (final.fetchpatch {
            url = "https://github.com/binarin/niri/commit/8845282c78d1c2742c0adf53bdfadbf5d87e503d.patch";
            hash = "sha256-qQ8CPDIHUzX5cGAsdTiyC3vSjyfyDYjOROQ0K9NgZRg=";
          })
          # https://github.com/niri-wm/niri/pull/3910
          (final.fetchpatch {
            url = "https://github.com/niri-wm/niri/commit/164c9575cdb37ee8e57951eea7dac3ce957579c2.patch";
            hash = "sha256-at6S/DeGwdhsJ+zicSFezE71/KbiNo8FMTsZ6hVYN9c=";
          })
        ];
      });
    };

  flake.nixosModules.niri =
    {
      pkgs,
      lib,
      config,
      ...
    }:
    let
      # wrapper script for `binPath` since the option type is `path`
      niriSession = lib.getExe (
        pkgs.writeShellScriptBin "niriSession" ''
          ${lib.getExe config.programs.niri.package} --session
        ''
      );
    in
    {
      key = "swan-lake-common.modules.nixos.niri";

      imports = [
        self.nixosModules.gui
        self.nixosModules.wayland
        self.nixosModules.swayidle
      ];

      programs.niri.enable = true;
      programs.niri.package = lib.mkDefault pkgs.niri-patched;

      # Route the file chooser to the gtk portal (classic GtkFileChooser with
      # XDG dirs + bookmarks) instead of gnome's Nautilus/GTK4 picker. The niri
      # module keys FileChooser routing off useNautilus; ScreenCast stays on
      # gnome (required for niri screencast) regardless.
      programs.niri.useNautilus = false;

      environment.systemPackages = with pkgs; [
        # Things used by the default config
        alacritty
        fuzzel

        # automatically started if installed
        xwayland-satellite
      ];

      services.gnome.gcr-ssh-agent.enable = false;

      programs.uwsm = {
        enable = true;
        waylandCompositors = {
          niri = {
            prettyName = "niri";
            comment = "niri compositor managed by UWSM";
            binPath = niriSession;
          };
        };
      };
    };

  # niri's config.kdl is linked from the swan-lake-common checkout, so edits
  # apply at once: the configuration names that checkout `swan-lake-common` in
  # home.localCheckoutLinks.checkouts (null: the store copy). config.kdl
  # includes three files from its directory: dynamic-binds.kdl, which niri-desk
  # writes, dynamic-outputs.kdl, the outputs' settings, which the
  # configuration provides, and meeting-recorder.kdl, which the
  # meeting-recorder module writes. Mod+Semicolon runs `sshmenu`, which the
  # configuration provides too.
  #
  # niri refuses a config whose plain include is missing, and the live checkout
  # can move ahead of the home-manager generation: include files that may be
  # absent with `include optional=true`.
  flake.homeModules.niri =
    {
      config,
      pkgs,
      lib,
      ...
    }:
    {
      key = "swan-lake-common.modules.home.niri";

      imports = [
        self.homeModules.wayland
        self.homeModules.fuzzel
        self.homeModules.waybar
        self.homeModules.swaync
        self.homeModules.wl-kbptr
        self.homeModules.swayidle
        self.homeModules.niri-desk
        self.homeModules.desk-tracker
        self.homeModules.meeting-recorder
        self.homeModules.wprintidle
        self.homeModules.herdr-slice
        self.homeModules.bt-headset-mic
      ];

      config = {
        programs.herdr-slice.enable = lib.mkDefault true;
        services.bt-headset-mic.enable = lib.mkDefault true;

        # Without a checkout configured, config.kdl comes from the store.
        home.localCheckoutLinks.checkouts.swan-lake-common = lib.mkOptionDefault null;
        home.localCheckoutLinks.files."${lib.removePrefix "${config.home.homeDirectory}/" config.xdg.configHome}/niri/config.kdl" =
          {
            checkout = "swan-lake-common";
            source = "modules/niri/config.kdl";
            fallback = ./config.kdl;
          };

        home.activation.niri-config-materialize = lib.hm.dag.entryAfter [ "reconcileLocalCheckoutLinks" ] ''
          run touch ${config.xdg.configHome}/niri/dynamic-binds.kdl
        '';

        # KDE's kbuildsycoca needs an applications.menu to index .desktop files.
        # Since we run niri (not Plasma), there's no default menu file.
        # XDG_MENU_PREFIX is set to "nirisession-" by the session, so we provide
        # a minimal menu that includes all .desktop files from XDG_DATA_DIRS.
        xdg.configFile."menus/nirisession-applications.menu".text = ''
          <!DOCTYPE Menu PUBLIC "-//freedesktop//DTD Menu 1.0//EN"
           "http://www.freedesktop.org/standards/menu-spec/1.0/menu.dtd">
          <Menu>
            <Name>Applications</Name>
            <DefaultAppDirs/>
            <DefaultDirectoryDirs/>
            <Include><All/></Include>
            <DefaultLayout>
              <Merge type="menus"/>
              <Merge type="files"/>
            </DefaultLayout>
            <DefaultMergeDirs/>
          </Menu>
        '';

        xdg.portal.extraPortals = [
          pkgs.kdePackages.kwallet
          pkgs.kdePackages.xdg-desktop-portal-kde
          pkgs.kdePackages.polkit-kde-agent-1
        ];
      };
    };
}
