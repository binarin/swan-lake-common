{ ... }:
{
  perSystem =
    { pkgs, ... }:
    {
      # keys/pgp holds the armored public keys of the PGP recipients of the
      # secrets trees, one <FINGERPRINT>.asc per key; secretctl offers them
      # for import into a keyring that lacks them. Every file must be exactly
      # one public key (no secret material) whose primary fingerprint is the
      # file name and that gpg considers usable for encryption, the same
      # checks secretctl makes before an import.
      checks.pgp-keys =
        pkgs.runCommand "pgp-keys"
          {
            nativeBuildInputs = [ pkgs.gnupg ];
            keys = ../keys/pgp;
          }
          ''
            export GNUPGHOME="$(mktemp -d)"
            found=0
            for key in "$keys"/*; do
              name="$(basename "$key")"
              fingerprint="''${name%.asc}"
              if [[ $name != *.asc || ! $fingerprint =~ ^([0-9A-F]{40}|[0-9A-F]{64})$ ]]; then
                echo "$name: expected <FINGERPRINT>.asc with an upper-case hex fingerprint" >&2
                exit 1
              fi
              gpg --batch --with-colons --show-keys -- "$key" >listing
              awk -F: -v name="$name" -v fingerprint="$fingerprint" '
                $1 == "pub" || $1 == "sec" {
                  keys++
                  pending = 1
                  encrypt = $12 ~ /E/ && $2 !~ /^[eri]$/
                }
                $1 == "sec" || $1 == "ssb" { secret = 1 }
                $1 == "sub" || $1 == "ssb" { pending = 0 }
                $1 == "fpr" && pending { primary = $10; pending = 0 }
                END {
                  if (keys != 1) problem = "expected exactly one PGP key, found " keys + 0
                  else if (secret) problem = "contains secret key material"
                  else if (primary != fingerprint) problem = "primary key fingerprint " primary " does not match the file name"
                  else if (!encrypt) problem = "has no usable encryption (sub)key"
                  if (problem != "") { print name ": " problem > "/dev/stderr"; exit 1 }
                }
              ' listing
              found=$((found + 1))
            done
            if [[ $found == 0 ]]; then
              echo "no keys in keys/pgp" >&2
              exit 1
            fi
            echo "$found PGP public key(s) checked"
            touch "$out"
          '';
    };
}
