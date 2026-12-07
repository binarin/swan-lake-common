{
  # binarin's groups on a workstation, and QMK keyboard access.
  flake.nixosModules.binarin-workstation =
    { ... }:
    {
      key = "swan-lake-common.modules.nixos.binarin-workstation";

      users.users.binarin.extraGroups = [
        "dialout"
        "docker"
        "i2c"
        "libvirtd"
        "lxd"
        "networkmanager"
        "plugdev" # QMK
        "transmission"
        "tss" # for TPM2
        "users"
        "vboxusers"
        "video"
        "wheel"
        "wireshark"
      ];

      hardware.keyboard.qmk.enable = true;
    };

  # binarin's workstation home, the part that is not desktop-specific: the git
  # identity, persisted state and a second ssh agent. It goes with
  # impermanence, git and the CLI modules (ai-tools, direnv, interactive-cli,
  # gnupg, binarin-nix-dev, age-encryption), which the configuration imports
  # itself: it decides where their merged lists go.
  flake.homeModules.binarin-workstation =
    { lib, pkgs, ... }:
    {
      key = "swan-lake-common.modules.home.binarin-workstation";

      programs.git = {
        settings.user = {
          name = "Alexey Lebedeff";
          email = "binarin@binarin.info";
        };
      };

      impermanence.local-directories = [
        ".cache/nix"
        ".local/state/home-manager"
        ".local/state/nix"
        ".local/share/forgejo-cli"
      ];

      impermanence.persist-files = [
        {
          file = ".git-credentials";
          method = "symlink";
        }
      ];

      impermanence.persist-directories = [
        "personal-workspace"
        "org"
        "annex"
        "finance"
        ".ssh"
        ".local/share/gopass"
        ".config/gopass"
        ".config/qmk"
        ".config/swl"
      ];

      systemd.user.services.ssh-agent-alt-1 = {
        Install.WantedBy = [ "default.target" ];
        Unit = {
          Description = "SSH authentication agent - alternative no. 1";
          Documentation = "man:ssh-agent(1)";
        };
        Service = {
          ExecStart = "${lib.getExe' pkgs.openssh "ssh-agent"} -D -a %h/.ssh/ssh-agent-alt-1.socket";
          SuccessExitStatus = 2;
        };
      };
    };
}
