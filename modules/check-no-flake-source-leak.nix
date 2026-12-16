# check-no-flake-source-leak: that a built system's closure does not hold
# the flake's own source tree, which a `${self}` (or `self.outPath`) in a
# module puts there: every commit then changes the system, and the whole
# repository is copied to the machine. Refer to single files or directories
# instead (`./file`, `builtins.path`).
#
# A `-source` store path of the closure is the flake's source when its
# flake.nix is the same as that of the flake in --flake DIR (default: the
# current directory, the checkout CI builds).
#
#   check-no-flake-source-leak [--flake DIR] STORE_PATH...
#   check-no-flake-source-leak [--flake DIR] --entry NAME STORE_PATH...
#
# With --entry, the STORE_PATHs are the outputs of the CI matrix entry NAME
# (modules/ci-matrix.nix), and only a system is checked: the entries
# deploy-*, nixos-config-*, system-config-* and home-config-*, and any other
# whose output is a NixOS system (a test's guest system, say). A deploy-rs
# profile is checked as the system its `activate` links to. CI runs it on
# every entry's output; consumers have it as `nix run
# .#check-no-flake-source-leak` through flakeModules.ci-matrix.
# Exit 1 means a confirmed leak; exit 2 means the check could not run.
{
  perSystem =
    { pkgs, ... }:
    {
      packages.check-no-flake-source-leak = pkgs.writeShellApplication {
        name = "check-no-flake-source-leak";
        # The nix-store on PATH, the one of the store being built in: a
        # bundled one may read another store database.
        runtimeInputs = [
          pkgs.coreutils
          pkgs.diffutils
          pkgs.gnugrep
          pkgs.gnused
        ];
        text = ''
          usage() {
            echo "usage: check-no-flake-source-leak [--flake DIR] STORE_PATH..." >&2
            echo "       check-no-flake-source-leak [--flake DIR] --entry NAME STORE_PATH..." >&2
            exit 2
          }

          flake=.
          entry=
          while [ $# -gt 0 ]; do
            case "$1" in
              --flake) [ $# -ge 2 ] || usage; flake=$2; shift 2 ;;
              --entry) [ $# -ge 2 ] || usage; entry=$2; shift 2 ;;
              --) shift; break ;;
              -*) usage ;;
              *) break ;;
            esac
          done
          [ $# -ge 1 ] || usage
          if [ ! -f "$flake/flake.nix" ]; then
            echo "check-no-flake-source-leak: $flake has no flake.nix" >&2
            exit 2
          fi

          if [ -n "$entry" ]; then
            systems=()
            for path in "$@"; do
              # A deploy-rs profile: its activate links into the system.
              if [ -e "$path/deploy-rs-activate" ] && [ -L "$path/activate" ]; then
                path=$(dirname "$(readlink "$path/activate")")
              fi
              case "$entry" in
                deploy-* | nixos-config-* | system-config-* | home-config-*) systems+=("$path") ;;
                *)
                  if [ -e "$path/nixos-version" ]; then
                    systems+=("$path")
                  else
                    echo "check-no-flake-source-leak: $entry is not a system, nothing to check ($path)"
                  fi
                  ;;
              esac
            done
            [ ''${#systems[@]} -gt 0 ] || exit 0
            set -- "''${systems[@]}"
          fi

          failed=0
          for store_path in "$@"; do
            if ! closure=$(nix-store -qR "$store_path"); then
              exit 2
            fi
            leaks=()
            while IFS= read -r src; do
              if [ -f "$src/flake.nix" ] && cmp -s "$src/flake.nix" "$flake/flake.nix"; then
                leaks+=("$src")
              fi
            done < <(grep -- '-source$' <<< "$closure" || true)

            if [ ''${#leaks[@]} -eq 0 ]; then
              echo "check-no-flake-source-leak: $store_path: its closure does not hold the flake's source"
              continue
            fi
            failed=1
            for src in "''${leaks[@]}"; do
              echo "check-no-flake-source-leak: $store_path: its closure holds the flake's source $src, referenced by:"
              grep -Fx -f <(nix-store -q --referrers "$src") <<< "$closure" | sed 's/^/    /' || true
            done
          done

          if [ "$failed" -ne 0 ]; then
            echo "check-no-flake-source-leak: the flake's own source must not be in a system's closure;"
            echo "check-no-flake-source-leak: refer to single files or directories (./file, builtins.path) instead of \''${self}."
            exit 1
          fi
        '';
      };
    };
}
