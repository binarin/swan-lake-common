# lock-entry writes and checks the flake.lock entries of our own flakes and
# merges the locks of two branches, without evaluating Nix. A forge runs it as
# a git merge driver (tools/lock-entry/README.md).
{ ... }:
{
  perSystem =
    { pkgs, self', ... }:
    let
      inherit (pkgs) lib;
      src = ../tools/lock-entry;
    in
    {
      packages.lock-entry = pkgs.rustPlatform.buildRustPackage {
        pname = "lock-entry";
        version = "0.1.0";
        src = lib.fileset.toSource {
          root = src;
          fileset = lib.fileset.unions [
            (src + "/Cargo.toml")
            (src + "/Cargo.lock")
            (src + "/src")
            (src + "/tests/cli.rs")
          ];
        };
        cargoLock.lockFile = src + "/Cargo.lock";
        # The build runs the unit tests in src/; tests.lock-entry runs the
        # integration tests in tests/.
        cargoTestFlags = [ "--bins" ];
        nativeBuildInputs = [ pkgs.makeWrapper ];
        postInstall = ''
          wrapProgram "$out/bin/lock-entry" --prefix PATH : ${lib.makeBinPath [ pkgs.gitMinimal ]}
        '';
        meta = {
          description = "Write, check and merge flake.lock entries from local git repositories";
          mainProgram = "lock-entry";
          platforms = lib.platforms.linux;
        };
      };

      tests.lock-entry = self'.packages.lock-entry.overrideAttrs (old: {
        cargoTestFlags = [
          "--test"
          "*"
        ];
        nativeCheckInputs = (old.nativeCheckInputs or [ ]) ++ [
          pkgs.gitMinimal
          pkgs.nix
          pkgs.rustfmt
          pkgs.clippy
        ];
        preCheck = ''
          cargo fmt --check
          cargo clippy --all-targets -- -D warnings
        '';
      });

      tests.lock-entry-forgejo =
        pkgs.runCommand "lock-entry-forgejo-test"
          {
            nativeBuildInputs = [
              pkgs.forgejo
              pkgs.git
              pkgs.nix
              pkgs.python3
              self'.packages.lock-entry
            ];
          }
          ''
            python3 ${src + "/tests/forgejo.py"} | tee $out
          '';
    };
}
