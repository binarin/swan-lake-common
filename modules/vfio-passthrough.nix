{ ... }:
{
  # PCI devices kept for VMs: vfio-pci claims them by vendor:device ID from
  # the initrd on, so that no host driver binds them, and an Incus VM gets
  # one with a `pci` (or `gpu`, for a GPU) device of its PCI address. Incus
  # finds the device already on vfio-pci and needs nothing else here.
  #
  # vfio-pci claims an ID only for devices that no driver has bound yet. A
  # host driver of the same kind of device that loads first, such as xhci_pci
  # in the initrd for the host's own USB, or nvme for the host's other
  # NVMe, would take it: `claimBefore` names those drivers, and modprobe
  # loads vfio-pci ahead of each of them. That does not help a driver built
  # into the kernel, which binds before any module loads.
  #
  # Every device of an IOMMU group goes to the VM together, so a device
  # shares its group only with devices that are claimed too (or with PCI
  # bridges); /sys/kernel/iommu_groups shows the groups. The IOMMU must be
  # on: AMD-Vi is by default once the firmware enables it, an Intel machine
  # adds intel_iommu=on.
  flake.nixosModules.vfio-passthrough =
    { config, lib, ... }:
    let
      cfg = config.swanLake.vfioPassthrough;
    in
    {
      key = "swan-lake-common.modules.nixos.vfio-passthrough";

      options.swanLake.vfioPassthrough = {
        pciIds = lib.mkOption {
          type = lib.types.listOf (lib.types.strMatching "[0-9a-f]{4}:[0-9a-f]{4}");
          default = [ ];
          example = [
            "1002:73bf"
            "1002:ab28"
          ];
          description = ''
            vendor:device IDs of the PCI devices that vfio-pci claims from
            the initrd on. Every device with one of these IDs is claimed,
            including any other card of the same model.
          '';
        };
        claimBefore = lib.mkOption {
          type = lib.types.listOf (lib.types.strMatching "[a-z0-9_]+");
          default = [ ];
          example = [
            "amdgpu"
            "xhci_pci"
          ];
          description = ''
            Kernel modules, by name, that would bind a device of `pciIds`:
            modprobe loads vfio-pci before each of them.
          '';
        };
      };

      config = lib.mkIf (cfg.pciIds != [ ]) {
        boot.initrd.kernelModules = [
          "vfio_pci"
          "vfio"
          "vfio_iommu_type1"
        ];
        boot.kernelParams = [ "vfio-pci.ids=${lib.concatStringsSep "," cfg.pciIds}" ];
        # In the initrd too: NixOS copies the system's modprobe.d/nixos.conf
        # there.
        boot.extraModprobeConfig = lib.concatMapStrings (
          module: "softdep ${module} pre: vfio-pci\n"
        ) cfg.claimBefore;
      };
    };
}
