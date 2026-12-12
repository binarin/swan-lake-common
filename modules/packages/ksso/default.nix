{ self, ... }:
let
  protectedVars = self.lib.systemdEnvProtected;
in
{
  # ksso <ssh-host> <kick-off-sso-command> <on-successful-auth-command>: runs
  # an SSO login on a remote host and opens its URL in the local Chrome,
  # tunnelling the callback port.
  perSystem =
    { pkgs, ... }:
    {
      packages.ksso = pkgs.callPackage ./_package.nix {
        inherit protectedVars;
        niri = pkgs.niri-patched;
      };
    };

  flake.overlays.ksso = final: _prev: {
    ksso = final.callPackage ./_package.nix {
      inherit protectedVars;
      niri = final.niri-patched;
    };
  };
}
