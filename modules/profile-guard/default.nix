{ inputs, ... }:
let
  mkModule = markerDir: {
    key = "swan-lake-common.modules.systemManager.profile-guard";
    imports = [ (import ./_module.nix { inherit markerDir; }) ];
  };
in
{
  imports = [ inputs.flake-parts.flakeModules.modules ];

  # Refuses to activate a system-manager profile on a host that does not
  # accept it: the host must have `/nix/var/nix/accepted-profiles/<name>`,
  # where <name> is `swanLake.profileGuard.profileName`. A profile applied to
  # many hosts has no single hostname to compare with, and deploy-rs does not
  # tell the target which node it was aimed at, so the host holds the list of
  # what it accepts.
  #
  # It is a pre-activation assertion, which system-manager's `bin/activate`
  # and `bin/prepopulate` run before changing anything, so it catches every
  # tool: deploy-rs, `system-manager switch`, a bootstrap's direct
  # `bin/activate`. deploy-rs reaches it in every mode through
  # `lib.deployRs`'s `activate.systemManager`.
  #
  # Only the host's own marker lets a profile in; nothing in the profile or
  # in the deploy skips the guard. A bootstrap writes the marker before the
  # first activation; ../../docs/deploy-guards.md has the command for hosts
  # set up earlier.
  flake.modules.systemManager.profile-guard = mkModule "/nix/var/nix/accepted-profiles";

  perSystem =
    { pkgs, ... }:
    {
      checks = import ./_tests { inherit pkgs mkModule; };
    };
}
