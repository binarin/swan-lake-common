{ self, ... }:
{
  flake.nixosModules.binarin-nix-dev =
    {
      config,
      lib,
      pkgs,
      ...
    }:
    {
      key = "swan-lake-common.modules.nixos.binarin-nix-dev";
      environment.systemPackages = with pkgs; [
        nix-search-tv
      ];

      programs.nh = {
        enable = true;
        flake = lib.mkDefault "${config.users.users.binarin.home}/personal-workspace/swan-lake-umbrella/nixos-config";
      };

      programs.direnv.enableZshIntegration = lib.mkForce false;
      programs.direnv.enableBashIntegration = lib.mkForce false;

      # improve desktop responsiveness when updating the system
      nix.daemonCPUSchedPolicy = "idle";
    };

  flake.homeModules.binarin-nix-dev =
    {
      pkgs,
      config,
      ...
    }:
    {
      key = "swan-lake-common.modules.home.binarin-nix-dev";

      programs.nix-search-tv.enable = true;
      home.packages = [
        (pkgs.writeShellScriptBin "ns" (builtins.readFile ./nix-search-tv.sh))
        self.packages.${pkgs.stdenv.hostPlatform.system}.pin-nixpkgs-to-system
      ];
    };
}
