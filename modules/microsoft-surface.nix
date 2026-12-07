{ inputs, ... }:
{
  flake.nixosModules.microsoft-surface =
    { ... }:
    {
      key = "swan-lake-common.modules.nixos.microsoft-surface";
      imports = [
        inputs.nixos-hardware.nixosModules.microsoft-surface-pro-intel
      ];

      # The stable surface kernel runs ahead of what ZFS supports.
      hardware.microsoft-surface.kernelVersion = "longterm";
    };
}
