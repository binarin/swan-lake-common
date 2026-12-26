{ ... }:
{
  # The NVIDIA driver for CUDA on a headless machine: no X server or Wayland.
  # By default no framebuffer of nvidia-drm either, so the console stays on
  # whatever drives it at boot; with `consoleFramebuffer`, nvidia-drm takes
  # the console over from the firmware's framebuffer when it loads, for a
  # machine whose screen hangs off the NVIDIA GPU. The driver package is hardware.nvidia.package, its kernel
  # module and its userspace in one: anything that uses the GPU from outside
  # this system, such as a container given it, takes the userspace from that
  # option, so that both are the same version.
  #
  # GPUs the driver must leave alone are claimed by pci-stub at boot, by
  # their vendor:device IDs, before the NVIDIA module loads.
  flake.nixosModules.nvidia-compute =
    {
      config,
      lib,
      pkgs,
      ...
    }:
    let
      cfg = config.swanLake.nvidiaCompute;
    in
    {
      key = "swan-lake-common.modules.nixos.nvidia-compute";

      options.swanLake.nvidiaCompute = {
        enable = lib.mkEnableOption "the NVIDIA driver for compute, without a display server";
        package = lib.mkOption {
          type = lib.types.package;
          default = config.boot.kernelPackages.nvidiaPackages.production;
          defaultText = lib.literalExpression "config.boot.kernelPackages.nvidiaPackages.production";
          description = "The driver, for the system's kernel: hardware.nvidia.package.";
        };
        open = lib.mkOption {
          type = lib.types.bool;
          default = true;
          description = "Whether to use the open kernel module, which needs a Turing or newer GPU.";
        };
        consoleFramebuffer = lib.mkOption {
          type = lib.types.bool;
          default = false;
          description = ''
            Whether nvidia-drm provides the console's framebuffer (kernel
            modesetting with its fbdev), for a screen on the NVIDIA GPU.
          '';
        };
        stubbedPciIds = lib.mkOption {
          type = lib.types.listOf (lib.types.strMatching "[0-9a-f]{4}:[0-9a-f]{4}");
          default = [ ];
          example = [ "10de:1d01" ];
          description = ''
            vendor:device IDs of the PCI devices that pci-stub claims at
            boot, so that no other driver binds them.
          '';
        };
      };

      config = lib.mkIf cfg.enable (
        lib.mkMerge [
          {
            # Only the driver: videoDrivers selects it without
            # services.xserver.enable.
            services.xserver.videoDrivers = [ "nvidia" ];
            hardware.nvidia = {
              inherit (cfg) package open;
              modesetting.enable = cfg.consoleFramebuffer;
              nvidiaSettings = false;
              videoAcceleration = false;
            };
            # CUDA needs nvidia-uvm besides the driver itself.
            boot.kernelModules = [
              "nvidia"
              "nvidia_uvm"
            ];

            # The device nodes that udev makes when the modules load, made
            # here too: a unit ordered after this one finds them, where udev
            # gives no such point.
            systemd.services.nvidia-device-nodes = {
              description = "NVIDIA device nodes";
              wantedBy = [ "multi-user.target" ];
              after = [ "systemd-modules-load.service" ];
              path = [
                pkgs.gawk
                pkgs.nvidia-modprobe
              ];
              serviceConfig = {
                Type = "oneshot";
                RemainAfterExit = true;
              };
              script = ''
                nvidia-modprobe -c 255
                for info in /proc/driver/nvidia/gpus/*/information; do
                  nvidia-modprobe -c "$(awk '/^Device Minor:/ { print $NF }' "$info")"
                done
                nvidia-modprobe -u -c 0
              '';
            };
          }

          (lib.mkIf (cfg.stubbedPciIds != [ ]) {
            boot.initrd.kernelModules = [ "pci_stub" ];
            boot.kernelParams = [ "pci_stub.ids=${lib.concatStringsSep "," cfg.stubbedPciIds}" ];
          })
        ]
      );
    };
}
