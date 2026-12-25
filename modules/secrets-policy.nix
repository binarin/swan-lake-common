{ self, ... }:
{
  # `common.lib.secretsPolicyCheck { inherit pkgs; secrets = ./secrets; }` is a
  # consumer's test for its secretctl tree (keys/ and values/).
  #
  # Fails while any file under secrets/values is plaintext or its sops
  # recipients differ from the marker policy; fix with `secretctl encrypt`.
  # Also fails while a PGP recipient has no committed public key in
  # common's keys/pgp (which the secretctl package points at), so that
  # encrypting for it works on any host. Needs no keys: --dry-run only
  # reads public sops metadata and never runs gpg.
  flake.lib.secretsPolicyCheck =
    { pkgs, secrets }:
    pkgs.runCommand "secrets-policy"
      {
        nativeBuildInputs = [ self.packages.${pkgs.stdenv.hostPlatform.system}.secretctl ];
        # A path copied into the store keeps the marker symlinks as symlinks.
        inherit secrets;
      }
      ''
        # The sandbox source is not a Git checkout, so pass the root
        # explicitly; copying it to ./secrets keeps listed paths readable.
        cp -a "$secrets" secrets
        secretctl encrypt --dry-run --root secrets secrets/values
        touch "$out"
      '';

  # The check on a tree with an admin marker and nothing to encrypt.
  perSystem =
    { pkgs, ... }:
    {
      tests.secrets-policy-lib = self.lib.secretsPolicyCheck {
        inherit pkgs;
        secrets = pkgs.runCommand "secrets-policy-fixture" { nativeBuildInputs = [ pkgs.age ]; } ''
          mkdir -p $out/keys/admin $out/values
          # age 1.4 makes hybrid post-quantum keys by default, which the policy refuses.
          age-keygen -pq=false 2>/dev/null | age-keygen -y >$out/keys/admin/admin.age-key
          ln -s ../keys/admin/admin.age-key $out/values/admin.age-key
        '';
      };
    };
}
