{ inputs, ... }:
{
  imports = [ inputs.flake-parts.flakeModules.modules ];

  # sshd defaults on top of the ssh-trust modules, for NixOS and system-manager
  # hosts alike, and the legacy shared principals existing certificates rely on.
  flake.modules.generic.sshd-policy =
    { lib, ... }:
    {
      key = "swan-lake-common.modules.generic.sshd-policy";

      config = {
        services.openssh.settings.PermitRootLogin = lib.mkDefault "prohibit-password";
        swanLake.sshTrust.enable = true;
        swanLake.sshTrust.accounts.root.extraPrincipals = lib.mkDefault [ "root" ];
      };
    };
}
