{ ... }:
{
  # Tools that only make sense on physical hardware: NICs, disks, sensors
  # and buses a VM or container does not have. A machine imports this module
  # to declare itself bare metal; nothing derives it. Later bare-metal-only
  # tools go here, not into modules every host imports.
  flake.nixosModules.bare-metal =
    { pkgs, ... }:
    {
      key = "swan-lake-common.modules.nixos.bare-metal";

      environment.systemPackages = with pkgs; [
        ethtool
        lm_sensors
        nvme-cli
        pciutils
        smartmontools
        usbutils
      ];
    };
}
