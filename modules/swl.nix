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
      # Cargo.toml's version stays 0.0.0: `swl --version` names swl's change
      # number and time instead.
      version = (builtins.fromTOML (builtins.readFile (src + "/Cargo.toml"))).package.version;
      # What packages.swl sets as SWL_CHANGE_NUMBER and SWL_CHANGE_TIMESTAMP,
      # bumped by hand; nothing from common's commit, so that a bump of common
      # leaves swl's store paths as they are.
      change =
        let
          v = import (src + "/version.nix");
        in
        assert lib.assertMsg (
          lib.isInt v.changeNumber && v.changeNumber > 0
        ) "tools/swl/version.nix: changeNumber must be a positive integer";
        assert lib.assertMsg (
          builtins.match "[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}Z" v.changeTimestamp != null
        ) "tools/swl/version.nix: changeTimestamp must be YYYY-MM-DDTHH:MM:SSZ (UTC)";
        {
          number = toString v.changeNumber;
          timestamp = v.changeTimestamp;
        };
      # The files of tools/swl/tests/ that check the bundled agent documents'
      # text, not swl's code: tests.swl-lint runs them, so that they fail
      # early but never the build of swl.
      swlLintTestFiles = [ "agent_documents" ];
      # The other files of tools/swl/tests/ by area, each area a CI matrix
      # entry test-swl-<area>, so that runners take them in parallel. Each
      # entry compiles swl anew, so an area holds several files, with the
      # areas' run times roughly even. Every file must be in exactly one
      # area or in swlLintTestFiles.
      swlIntegrationTestAreas =
        let
          areas = {
            land = [
              "land"
              "train"
            ];
            bump = [
              "bump"
              "experiment"
              "fork"
              "promote"
            ];
            status = [
              "ci_log"
              "forge_reads"
              "github_reads"
              "ls"
              "status"
            ];
            workspace = [
              "agent_hooks"
              "chain"
              "force_pushed"
              "hook"
              "landing"
              "repo_env"
              "start"
              "version"
              "views"
              "workspace_location"
              "ws_add"
              "ws_clone"
              "ws_prune"
              "ws_remove"
            ];
          };
          testFiles = lib.sort lib.lessThan (
            map (lib.removeSuffix ".rs") (
              lib.attrNames (
                lib.filterAttrs (name: type: type == "regular" && lib.hasSuffix ".rs" name) (
                  builtins.readDir (src + "/tests")
                )
              )
            )
          );
          inAreas = lib.sort lib.lessThan (lib.concatLists (lib.attrValues areas ++ [ swlLintTestFiles ]));
          inNoArea = lib.subtractLists inAreas testFiles;
          notInTests = lib.subtractLists testFiles inAreas;
          inSeveralAreas = lib.unique (lib.filter (f: lib.count (g: g == f) inAreas > 1) inAreas);
        in
        assert lib.assertMsg (inAreas == testFiles) ''
          modules/swl.nix: swlIntegrationTestAreas and swlLintTestFiles must name each file of tools/swl/tests/ once.
          In tests/ but in no area: ${toString inNoArea}
          In an area but not in tests/: ${toString notInTests}
          In several areas: ${toString inSeveralAreas}'';
        areas;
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
        # The build runs the unit tests in src/ (swl has no library target);
        # the tests.swl-<area> entries run the integration tests in tests/.
        cargoTestFlags = [ "--bins" ];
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
        meta = meta // {
          description = "${meta.description} (without its change number)";
        };
      };
      # swl as it is used: a wrapper around swl-unwrapped, rebuilt cheaply when
      # tools/swl/version.nix changes. `swl --version` names that change by
      # its number and time.
      # SWL_SELF is the wrapper itself, which `swl env` pins, so that the
      # workspace's wrappers and `swl status` see the change number too.
      packages.swl =
        pkgs.runCommand "swl-${version}"
          {
            nativeBuildInputs = [ pkgs.makeWrapper ];
            passthru.unwrapped = self'.packages.swl-unwrapped;
            inherit meta version;
          }
          ''
            makeWrapper ${lib.getExe self'.packages.swl-unwrapped} $out/bin/swl \
              --set SWL_CHANGE_NUMBER ${lib.escapeShellArg change.number} \
              --set SWL_CHANGE_TIMESTAMP ${lib.escapeShellArg change.timestamp} \
              --set SWL_SELF $out/bin/swl
          '';
      apps.swl = mkApp self'.packages.swl;
      tests = {
        # That the wrapper's `swl --version` names the change number and time of
        # tools/swl/version.nix.
        swl-wrapper =
          let
            expected = "swl change ${change.number} (${change.timestamp})";
          in
          pkgs.runCommand "swl-wrapper-test" { } ''
            actual=$(${lib.getExe self'.packages.swl} --version)
            if [ "$actual" != ${lib.escapeShellArg expected} ]; then
              echo "swl --version printed '$actual', not "${lib.escapeShellArg expected} >&2
              exit 1
            fi
            touch $out
          '';
        # cargo fmt and clippy over every target of swl, then the tests of
        # swlLintTestFiles: the checks of the agent documents' text.
        swl-lint = self'.packages.swl-unwrapped.overrideAttrs (old: {
          name = "swl-lint";
          nativeBuildInputs = (old.nativeBuildInputs or [ ]) ++ [
            pkgs.rustfmt
            pkgs.clippy
          ];
          buildPhase = ''
            runHook preBuild
            cargo fmt --check
            cargo clippy --all-targets -- -D warnings
            cargo test ${lib.concatMapStringsSep " " (testFile: "--test ${testFile}") swlLintTestFiles}
            runHook postBuild
          '';
          doCheck = false;
          installPhase = "touch $out";
        });
      }
      # swl's integration tests (tests/), one entry swl-<area> per area of
      # swlIntegrationTestAreas; the unit tests run in the build of
      # swl-unwrapped.
      // lib.mapAttrs' (
        area: testFiles:
        lib.nameValuePair "swl-${area}" (
          self'.packages.swl-unwrapped.overrideAttrs (old: {
            name = "swl-${area}-tests";
            cargoTestFlags = lib.concatMap (testFile: [
              "--test"
              testFile
            ]) testFiles;
            # The tests drive real git and nix on throwaway local flakes, with a
            # store in the build directory, and serve a fake forge API on
            # 127.0.0.1. In the sandbox swl is not in /nix/store (no GC root is
            # made) and direnv is absent; the tests that need it fake it. The
            # tests of `swl hook` run its function in zsh and bash.
            nativeCheckInputs = (old.nativeCheckInputs or [ ]) ++ [
              pkgs.git
              pkgs.nix
              pkgs.zsh
              pkgs.bash
            ];
            preCheck = ''
              export SWL_TEST_NIX_STORE=$TMPDIR/swl-test-store
            '';
          })
        )
      ) swlIntegrationTestAreas;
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
