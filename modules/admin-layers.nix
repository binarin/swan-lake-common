{ self, inputs, ... }:
let
  # On the system PATH so that they work for root, through sudo and for users
  # without a home of their own.
  adminBasePackages =
    pkgs:
    let
      commonPkgs = self.packages.${pkgs.stdenv.hostPlatform.system};
    in
    with pkgs;
    [
      # Processes
      htop
      btop
      psmisc
      lsof
      strace
      # Disks and filesystems
      dysk
      duf
      ncdu
      file
      tree
      # Network
      tcpdump
      traceroute
      dig
      doggo
      curl
      socat
      # Text and data
      jq
      ripgrep
      fd
      bat
      less
      # Sessions
      tmux
      git
      rsync
      # Nix
      commonPkgs.nix-store-edit
      commonPkgs.tramp-rpc-server
      nix-tree
      nvd
    ];

  # Tools that need a kernel of the host's own: not for containers.
  # Not bpftrace: its llvm/clang closure is about 2 GB.
  kernelHostPackages =
    pkgs: with pkgs; [
      iotop
      iftop
      sysstat
      perf
      cryptsetup
      parted
      gptfdisk
    ];
in
{
  imports = [ inputs.flake-parts.flakeModules.modules ];

  # Every NixOS machine, service guests included.
  flake.nixosModules.admin-base =
    {
      config,
      lib,
      pkgs,
      ...
    }:
    {
      key = "swan-lake-common.modules.nixos.admin-base";

      environment.systemPackages = adminBasePackages pkgs;
      environment.enableAllTerminfo = true;

      # Capability wrappers in /run/wrappers/bin for users other than root;
      # tcpdump's only for the pcap group.
      programs.tcpdump.enable = true;
      programs.traceroute.enable = true;

      programs.fzf = {
        keybindings = true;
        fuzzyCompletion = true;
      };
      programs.zoxide.enable = true;
      programs.direnv = {
        enable = true;
        # Without a nix daemon there is nothing for nix-direnv to cache.
        nix-direnv.enable = lib.mkDefault config.nix.enable;
      };

      security.sudo.wheelNeedsPassword = lib.mkDefault false;
      security.pam.loginLimits = [
        {
          domain = "*";
          type = "-";
          item = "nofile";
          value = "131072";
        }
      ];

      services.dbus.implementation = lib.mkDefault "broker";

      # A forced import skips ZFS's check that no other host has the pool
      # imported; networking.hostId must match the root pool's instead.
      boot.zfs.forceImportRoot = lib.mkDefault false;

      # Above mkDefault, which service modules such as ClickHouse's use for a
      # zone of their own.
      time.timeZone = lib.mkOverride 999 "Europe/Amsterdam";

      nix.gc = lib.mkIf config.nix.enable {
        # Servers only: a desktop keeps its generations until its user
        # collects them.
        automatic = lib.mkDefault (!config.services.graphical-desktop.enable);
        dates = lib.mkDefault "weekly";
        options = lib.mkDefault "--delete-older-than 30d";
      };

      # The packages that a switch adds, removes or changes, before it
      # switches. A diff that fails must not stop the switch.
      system.preSwitchChecks.update-diff = lib.mkIf config.nix.enable ''
        incoming="''${1-}"
        if [[ -e /run/current-system && -e "$incoming" ]]; then
          echo "--- diff to current-system"
          ${lib.getExe pkgs.nvd} --nix-bin-dir=${config.nix.package}/bin diff /run/current-system "$incoming" || true
          echo "---"
        fi
      '';
    };

  # Bare metal and VMs, not containers: imported explicitly, not detected.
  flake.nixosModules.kernel-host =
    { pkgs, ... }:
    {
      key = "swan-lake-common.modules.nixos.kernel-host";
      imports = [ self.nixosModules.admin-base ];

      environment.systemPackages = kernelHostPackages pkgs;
      programs.iotop.enable = true;
      programs.iftop.enable = true;
    };

  # The same tools on a system-manager host, minus curl and git: its PATH
  # comes before /usr/bin, and the host's own use its CA bundle and git
  # configuration. No capability wrappers.
  flake.modules.systemManager.admin-base =
    { lib, pkgs, ... }:
    {
      key = "swan-lake-common.modules.systemManager.admin-base";
      environment.systemPackages = lib.subtractLists [
        pkgs.curl
        pkgs.git
      ] (adminBasePackages pkgs);
    };

  flake.modules.systemManager.kernel-host =
    { pkgs, ... }:
    {
      key = "swan-lake-common.modules.systemManager.kernel-host";
      imports = [ self.modules.systemManager.admin-base ];
      environment.systemPackages = kernelHostPackages pkgs;
    };
}
