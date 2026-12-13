# `common` is swan-lake-common's flake: its system-manager input and its
# tramp-rpc-server package.
common:
{
  self,
  ...
}:
{
  flake.systemModules.bentos =
    {
      lib,
      pkgs,
      nixosModulesPath,
      ...
    }:
    {
      key = "swan-lake-common.systemModules.bentos";

      disabledModules = [
        "${common.inputs.system-manager}/nix/modules/upstream/nixpkgs"
      ];

      imports = [
        self.systemModules.sysctl
        self.systemModules.nix-path
        self.systemModules.compat
        self.systemModules.yum-packages

        "${common.inputs.system-manager}/nix/modules/upstream/nixpkgs/userborn.nix"
        "${common.inputs.system-manager}/nix/modules/upstream/nixpkgs/users-groups.nix"

        (nixosModulesPath + "/misc/meta.nix")
        (nixosModulesPath + "/misc/ids.nix")
        (nixosModulesPath + "/services/system/userborn.nix")
        (nixosModulesPath + "/system/build.nix")
      ];

      config = {
        system-manager.allowAnyDistro = true;

        services.graphical-desktop.enable = lib.mkDefault false;
        impermanence.enable = lib.mkDefault false;
        services.userborn.enable = false;

        environment.systemPackages = with pkgs; [
          system-manager
          zsh
          common.packages.${pkgs.stdenv.hostPlatform.system}.tramp-rpc-server
        ];

        boot.kernel.sysctl = {
          "kernel.yama.ptrace_scope" = lib.mkDefault 0;
        };
      };

      options = {
        system.activationScripts.users = lib.mkOption {
          type = lib.types.str;
          default = "";
        };

        system.userActivationScripts = lib.mkOption {
          type = lib.types.attrsOf lib.types.unspecified;
          default = { };
        };
      };
    };
}
