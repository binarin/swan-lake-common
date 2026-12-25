{ self, ... }:
{
  # Tools that only make sense on physical hardware: NICs, disks, sensors
  # and buses a VM or container does not have. A machine imports this module
  # to declare itself bare metal; nothing derives it. Later bare-metal-only
  # tools go here, not into modules every host imports.
  flake.nixosModules.bare-metal =
    { pkgs, ... }:
    {
      key = "swan-lake-common.modules.nixos.bare-metal";
      imports = [ self.nixosModules.kernel-host ];

      environment.systemPackages = with pkgs; [
        dmidecode
        ethtool
        hdparm
        lm_sensors
        mdadm
        nvme-cli
        pciutils
        smartmontools
        usbutils
      ];
    };
}
