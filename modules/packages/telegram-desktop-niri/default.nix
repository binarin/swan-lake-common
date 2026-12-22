let
  # telegram-desktop-tray-remap behind a launcher that first brings the
  # Telegram window to the focused niri workspace. Its own derivation over the
  # patched Telegram, so changing the launcher never rebuilds Telegram. The gui
  # home module installs it.
  packageFn =
    {
      symlinkJoin,
      writeShellApplication,
      telegram-desktop-tray-remap,
      niri-patched,
      jq,
    }:
    let
      telegram = telegram-desktop-tray-remap;
      launcher = writeShellApplication {
        name = "Telegram";
        runtimeInputs = [
          niri-patched
          jq
        ];
        runtimeEnv.TELEGRAM_BIN = "${telegram}/bin/Telegram";
        text = builtins.readFile ./telegram.sh;
      };
    in
    symlinkJoin {
      name = "telegram-desktop-niri-${telegram.version}";
      paths = [ telegram ];
      postBuild = ''
        rm -r $out/bin
        mkdir $out/bin
        ln -s ${launcher}/bin/Telegram $out/bin/Telegram
        ln -s ${launcher}/bin/Telegram $out/bin/telegram-desktop

        # With DBusActivatable, launchers and xdg-open activate the running
        # instance over D-Bus and never run Exec, so the window stays put.
        desktop=share/applications/org.telegram.desktop.desktop
        rm $out/$desktop
        sed -e "/^DBusActivatable=/d" \
          -e "s|^TryExec=Telegram$|TryExec=$out/bin/Telegram|" \
          -e "s|^Exec=Telegram -- |Exec=$out/bin/Telegram -- |" \
          -e "s|^Exec=Telegram -quit$|Exec=${telegram}/bin/Telegram -quit|" \
          ${telegram}/$desktop > $out/$desktop

        service=share/dbus-1/services/org.telegram.desktop.service
        rm $out/$service
        sed "s|^Exec=.*|Exec=$out/bin/Telegram|" ${telegram}/$service > $out/$service
      '';
      inherit (telegram) meta;
    };
in
{
  perSystem =
    { pkgs, ... }:
    {
      packages.telegram-desktop-niri = pkgs.callPackage packageFn { };
    };

  flake.overlays.telegram-desktop-niri = final: _prev: {
    telegram-desktop-niri = final.callPackage packageFn { };
  };
}
