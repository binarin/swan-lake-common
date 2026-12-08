{ ... }:
{
  # klaude <ssh-host> [claude-args...]: claude with its HTTP(S) traffic going
  # through an SSH SOCKS tunnel to the host (privoxy in between).
  perSystem =
    { pkgs, ... }:
    {
      packages.klaude = pkgs.callPackage ./_package.nix { };
    };

  flake.overlays.klaude = final: _prev: {
    klaude = final.callPackage ./_package.nix { };
  };
}
