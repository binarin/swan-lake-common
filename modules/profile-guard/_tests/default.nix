{ pkgs, mkModule }:
let
  inherit (pkgs) lib;

  # Relative, so the scripts below look for their markers in the directory
  # they run in, a fresh one per case.
  markerDir = "accepted-profiles";

  # system-manager's `system-manager.preActivationAssertions`, stubbed with
  # its own shape: the tests need no system-manager input.
  eval =
    profileGuard:
    (lib.evalModules {
      modules = [
        (mkModule markerDir)
        {
          options.system-manager.preActivationAssertions = lib.mkOption {
            type = lib.types.attrsOf (
              lib.types.submodule (
                { name, ... }:
                {
                  options = {
                    enable = lib.mkEnableOption "the assertion";
                    name = lib.mkOption {
                      type = lib.types.str;
                      default = name;
                    };
                    script = lib.mkOption { type = lib.types.str; };
                  };
                }
              )
            );
            default = { };
          };
          config.swanLake = { inherit profileGuard; };
        }
      ];
    }).config.system-manager.preActivationAssertions;

  throws = v: !(builtins.tryEval (builtins.deepSeq v v)).success;

  assertionFor = profileName: eval { inherit profileName; };

  cases = {
    adds-an-enabled-assertion = {
      actual = lib.mapAttrs (_: a: a.enable) (assertionFor "b-db-k");
      expected.profileGuard = true;
    };
    assertion-carries-the-name = {
      actual =
        map (name: lib.hasPrefix "marker=${markerDir}/${name}\n" (assertionFor name).profileGuard.script)
          [
            "b-db-k"
            "Host_1.v2"
          ];
      expected = [
        true
        true
      ];
    };
    missing-name-fails = {
      actual = throws (eval { }).profileGuard.script;
      expected = true;
    };
    invalid-names-fail = {
      actual = map (name: throws (assertionFor name).profileGuard.script) [
        ""
        "a b"
        "a/b"
        "../a"
        "a;b"
        "a'b"
        "a$b"
        "ä"
      ];
      expected = map (_: true) (lib.range 1 8);
    };
  };

  failures = lib.filterAttrs (_: c: c.actual != c.expected) cases;

  # As system-manager's `bin/preActivationAssertions` runs the script.
  guard =
    profileName:
    pkgs.writeShellScript "profile-guard-${profileName}" ''
      set -ou pipefail
      (
        set +e
        ${(assertionFor profileName).profileGuard.script}
      )
    '';
in
assert lib.assertMsg (failures == { }) ''
  profile-guard: unexpected evaluation result
  ${builtins.toJSON failures}
'';
{
  profile-guard =
    pkgs.runCommand "profile-guard-check"
      {
        nativeBuildInputs = [ pkgs.shellcheck ];
      }
      ''
        set -euo pipefail
        shellcheck ${guard "alpha"}

        # Runs `guard` in a fresh directory, after `setup` there.
        check() {
          local expect=$1 guard=$2 setup=$3 dir out status
          dir=$(mktemp -d)
          (cd "$dir" && eval "$setup")
          status=0
          out=$(cd "$dir" && "$guard" 2>&1) || status=$?
          echo "--- $expect after '$setup':"
          echo "$out"
          case $expect in
            accept)
              test "$status" = 0
              ;;
            refuse)
              test "$status" != 0
              grep -qF "profile guard: refusing to activate the profile '$4'" <<<"$out"
              grep -qF "run 'sudo install -D -m 0644 /dev/null ${markerDir}/$4' on this host" <<<"$out"
              ;;
          esac
        }

        alpha=${guard "alpha"}
        beta=${guard "beta"}
        dot=${guard "."}

        check refuse "$alpha" : alpha
        check refuse "$alpha" "mkdir ${markerDir}" alpha
        check refuse "$alpha" "mkdir ${markerDir} && touch ${markerDir}/beta" alpha
        check refuse "$alpha" "mkdir -p ${markerDir}/alpha" alpha
        check refuse "$dot" "mkdir ${markerDir}" .
        check accept "$alpha" "mkdir ${markerDir} && touch ${markerDir}/alpha"
        check accept "$alpha" "mkdir ${markerDir} && touch ${markerDir}/alpha ${markerDir}/beta"
        check accept "$beta" "mkdir ${markerDir} && touch ${markerDir}/alpha ${markerDir}/beta"

        # The printed command (run as root here, so without sudo) accepts the
        # profile, the marker directory included.
        (
          cd "$(mktemp -d)"
          refusal=$("$alpha" 2>&1) && exit 1
          command=$(sed -n "s/.* run 'sudo \(install [^']*\)' on this host.*/\1/p" <<<"$refusal")
          test -n "$command"
          $command
          "$alpha"
        )

        echo "${toString (builtins.length (builtins.attrNames cases))} evaluation cases passed" > $out
      '';
}
