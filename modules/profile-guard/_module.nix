# The system-manager profile guard: the profile names itself, the host lists
# the profiles it accepts, one empty root-owned file each in `markerDir`.
#
# `markerDir` is fixed by ./default.nix; only the tests point it elsewhere.
{ markerDir }:
{ config, lib, ... }:
let
  inherit (config.swanLake.profileGuard) profileName;
in
{
  options.swanLake.profileGuard.profileName = lib.mkOption {
    type = lib.types.strMatching "[A-Za-z0-9._-]+";
    example = "b-db-k";
    description = ''
      This profile's name. The profile activates only on hosts that accept
      it, by having the file `/nix/var/nix/accepted-profiles/<name>`.
    '';
  };

  # system-manager runs every pre-activation assertion in a subshell with
  # `set +e`, so a refusal has to exit by itself. It needs no tool from PATH.
  config.system-manager.preActivationAssertions.profileGuard = {
    enable = true;
    script = ''
      marker=${lib.escapeShellArg "${markerDir}/${profileName}"}

      # A regular file, not just any path: the names `.` and `..` would
      # otherwise be accepted by the marker directory itself or its parent.
      # A missing directory refuses as a missing file does.
      if [ ! -f "$marker" ]; then
        echo "profile guard: refusing to activate the profile '${profileName}': this host does not accept it ($marker is missing)."
        echo "To accept it on purpose, run 'sudo install -D -m 0644 /dev/null $marker' on this host, then deploy again."
        exit 1
      fi
    '';
  };
}
