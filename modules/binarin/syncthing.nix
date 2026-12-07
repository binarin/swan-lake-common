{ self, ... }:
{
  # Syncthing for binarin. The consumer sets the GUI password file
  # (services.syncthing.guiCredentials.passwordFile) and the devices and
  # folders.
  flake.homeModules.syncthing =
    { ... }:
    {
      key = "swan-lake-common.modules.home.syncthing";

      imports = [
        self.homeModules.impermanence
      ];

      impermanence.persist-directories = [
        ".local/state/syncthing"
      ];

      impermanence.persist-files = [
        ".config/syncthingtray.ini"
      ];

      services.syncthing = {
        enable = true;
        # tray.enable = true;
        guiCredentials.username = "binarin";
      };
    };
}
