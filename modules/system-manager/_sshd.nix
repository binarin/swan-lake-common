# `common` is swan-lake-common's flake: its ssh-trust and sshd-policy modules.
common:
{ ... }:
{
  flake.systemModules.sshd =
    { lib, ... }:
    {
      key = "swan-lake-common.systemModules.sshd";

      imports = [
        common.modules.systemManager.ssh-trust
        common.modules.generic.sshd-policy
      ];

      config = {
        services.openssh.enable = true;
        services.openssh.openFirewall = false;
        services.openssh.authorizedKeysInHomedir = false;

        systemd.services."ssh-system-manager".aliases = lib.mkForce [ ];
      };
    };
}
