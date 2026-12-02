{ self, lib, ... }:
let
  commonSelf = self;
  mkApp = package: {
    type = "app";
    meta.description = "Swan Lake cross-repo workspaces, manifests and CI checks";
    program = "${package}/bin/swl";
  };
in
{
  perSystem =
    { pkgs, self', ... }:
    let
      inherit (pkgs) lib;
      src = ../tools/swl;
      # The paths below tools/swl that swl is built from.
      srcPaths = lib.importJSON (src + "/src-fileset.json");
      # lastModifiedDate is YYYYMMDDHHMMSS, in UTC; swl shows it to the minute.
      commitTime =
        d:
        "${builtins.substring 0 4 d}-${builtins.substring 4 2 d}-${builtins.substring 6 2 d} ${builtins.substring 8 2 d}:${builtins.substring 10 2 d}";
      # Cargo.toml's version stays 0.0.0: `swl --version` names the commit
      # by its time and rev instead.
      version = (builtins.fromTOML (builtins.readFile (src + "/Cargo.toml"))).package.version;
      # What packages.swl sets as SWL_COMMIT and SWL_COMMIT_DATE; empty when
      # common has no rev or time. A dirty tree gives HEAD's time.
      commit = commonSelf.shortRev or commonSelf.dirtyShortRev or "";
      date = lib.optionalString (commonSelf ? lastModifiedDate) (commitTime commonSelf.lastModifiedDate);
      meta = {
        description = "Swan Lake cross-repo workspaces: checkouts, input overrides, nix/nh/deploy shims, manifests and CI checks";
        mainProgram = "swl";
        platforms = lib.platforms.linux;
      };
    in
    {
      # The compiled swl, from its fileset only: it is rebuilt when swl's own
      # sources change, not on every commit of common.
      packages.swl-unwrapped = pkgs.rustPlatform.buildRustPackage {
        pname = "swl-unwrapped";
        inherit version;
        src = lib.fileset.toSource {
          root = src;
          fileset = lib.fileset.unions (map (p: src + "/${p}") srcPaths);
        };
        cargoLock.lockFile = src + "/Cargo.lock";
        # swl runs git for worktrees and status, and curl for the forge API.
        # It is not wrapped with a PATH: the shim must find the caller's
        # nix, nh and deploy, and the generated wrappers exec swl by its
        # store path. From the caller's PATH come nix, for `swl env` to make
        # the workspace's GC root of this store path; and direnv, optional,
        # for `swl start` to allow the consumers' .envrc. swl never runs fj:
        # the commands that need the forge's login (`status`, `start`,
        # `publish`, `land`, `bump`) read it from fj's keys.json.
        env.SWL_GIT = lib.getExe pkgs.git;
        env.SWL_CURL = lib.getExe pkgs.curl;
        # The tests drive real git and nix on throwaway local flakes, with a
        # store in the build directory, and serve a fake forge API on
        # 127.0.0.1. In the sandbox swl is not in /nix/store (no GC root is
        # made) and direnv is absent; the tests that need it fake it. The
        # tests of `swl hook` run its function in zsh and bash.
        nativeCheckInputs = [
          pkgs.git
          pkgs.nix
          pkgs.zsh
          pkgs.bash
        ];
        preCheck = ''
          export SWL_TEST_NIX_STORE=$TMPDIR/swl-test-store
        '';
        meta = meta // {
          description = "${meta.description} (without the commit of common)";
        };
      };
      # swl as it is used: a wrapper around swl-unwrapped, rebuilt cheaply on
      # every commit of common. `swl --version` names that commit by its time
      # and rev: a dirty tree gives the `-dirty` rev; a tree without a rev,
      # `(unknown)`.
      # SWL_SELF is the wrapper itself, which `swl env` pins, so that the
      # workspace's wrappers and `swl status` see the rev too.
      packages.swl =
        pkgs.runCommand "swl-${version}"
          {
            nativeBuildInputs = [ pkgs.makeWrapper ];
            passthru.unwrapped = self'.packages.swl-unwrapped;
            inherit meta version;
          }
          ''
            makeWrapper ${lib.getExe self'.packages.swl-unwrapped} $out/bin/swl \
              --set SWL_COMMIT ${lib.escapeShellArg commit} \
              --set SWL_COMMIT_DATE ${lib.escapeShellArg date} \
              --set SWL_SELF $out/bin/swl
          '';
      apps.swl = mkApp self'.packages.swl;
      # That the wrapper's `swl --version` names common's commit time and rev.
      checks.swl-wrapper =
        let
          expected =
            if commit == "" then
              "swl (unknown)"
            else
              "swl ${lib.optionalString (date != "") "${date} "}(${commit})";
        in
        pkgs.runCommand "swl-wrapper-test" { } ''
          actual=$(${lib.getExe self'.packages.swl} --version)
          if [ "$actual" != ${lib.escapeShellArg expected} ]; then
            echo "swl --version printed '$actual', not "${lib.escapeShellArg expected} >&2
            exit 1
          fi
          touch $out
        '';
      checks.swl = self'.packages.swl-unwrapped.overrideAttrs (old: {
        nativeCheckInputs = old.nativeCheckInputs ++ [
          pkgs.rustfmt
          pkgs.clippy
        ];
        preCheck = old.preCheck + ''
          cargo fmt --check
          cargo clippy --all-targets -- -D warnings
        '';
      });
    };

  # Consumer-facing app, imported by flakeModules.default: `nix run .#swl --
  # check` and `nix run .#swl -- ci env` in a consumer's CI, with the swl of
  # the consumer's locked common. A default, so a consumer's own app of the
  # same name wins.
  flake.flakeModules.swl = { ... }: {
    key = "swan-lake-common.modules.flake.swl";
    perSystem = { system, ... }: {
      apps.swl = lib.mapAttrsRecursive (_: lib.mkDefault) (mkApp commonSelf.packages.${system}.swl);
    };
  };

  # swl on PATH, for the machines where Swan Lake changes are made, and its
  # shell function in zsh and bash, which changes to the new workspace after
  # `swl start`.
  flake.homeModules.swl =
    { pkgs, ... }:
    {
      key = "swan-lake-common.modules.home.swl";
      home.packages = [ commonSelf.packages.${pkgs.stdenv.hostPlatform.system}.swl ];
      programs.zsh.initContent = ''
        eval "$(swl hook zsh)"
      '';
      programs.bash.initExtra = ''
        eval "$(swl hook bash)"
      '';
    };
}
