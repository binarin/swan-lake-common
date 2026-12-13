{ ... }:
{
  perSystem =
    { pkgs, self', ... }:
    let
      inherit (pkgs) lib;
      src = ../tools/secretctl;
      # The committed PGP public keys (checked by tests.pgp-keys).
      pgpKeys = ../keys/pgp;
    in
    {
      packages.secretctl = pkgs.rustPlatform.buildRustPackage {
        pname = "secretctl";
        version = "0.1.0";
        src = lib.fileset.toSource {
          root = src;
          fileset = lib.fileset.unions [
            (src + "/Cargo.toml")
            (src + "/Cargo.lock")
            (src + "/src")
            (src + "/tests")
          ];
        };
        cargoLock.lockFile = src + "/Cargo.lock";
        # The build runs the unit tests in src/ (secretctl has no library
        # target); tests.secretctl runs the integration tests in tests/.
        cargoTestFlags = [ "--bins" ];
        nativeBuildInputs = [ pkgs.makeWrapper ];
        # Prefixed, not replaced: gpg, gpg-agent and age plugins (for example
        # age-plugin-yubikey) still come from the caller's PATH. age-keygen and
        # ssh-keygen generate the keys of `machine add`. SECRETCTL_PGP_KEYS
        # names the committed PGP public keys that secretctl offers to import
        # into the caller's keyring; a caller's own value wins.
        postInstall = ''
          wrapProgram "$out/bin/secretctl" --prefix PATH : ${
            lib.makeBinPath [
              pkgs.git
              pkgs.sops
              pkgs.age
              pkgs.openssh
            ]
          } --set-default SECRETCTL_PGP_KEYS ${pgpKeys}
        '';
        meta = {
          description = "Recipient-policy driven sops encryption for a secrets tree";
          mainProgram = "secretctl";
          platforms = lib.platforms.linux;
        };
      };
      # secretctl's integration tests (tests/), fmt and clippy; the unit tests
      # run in the build of secretctl.
      tests.secretctl = self'.packages.secretctl.overrideAttrs (old: {
        cargoTestFlags = [
          "--test"
          "*"
        ];
        # The integration tests drive real sops, age, age-keygen and
        # ssh-keygen with throwaway age identities, and gpg with throwaway
        # GNUPGHOMEs for the PGP keyring check and import.
        nativeCheckInputs = (old.nativeCheckInputs or [ ]) ++ [
          pkgs.git
          pkgs.sops
          pkgs.age
          pkgs.openssh
          pkgs.gnupg
          pkgs.rustfmt
          pkgs.clippy
        ];
        preCheck = ''
          cargo fmt --check
          cargo clippy --all-targets -- -D warnings
        '';
      });
    };
}
