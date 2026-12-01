{ ... }:
{
  perSystem =
    { pkgs, ... }:
    {
      # keys/pgp holds the armored public keys of the PGP recipients of the
      # secrets trees, one <FINGERPRINT>.asc per key; secretctl offers them
      # for import into a keyring that lacks them. Every file must be exactly
      # one public key (no secret material) whose primary fingerprint is the
      # file name and that gpg considers usable for encryption, with nothing
      # besides the key (no revocation certificate), the same checks
      # secretctl makes before an import. The result is cached while expiry
      # depends on the time: a key that has expired since the check ran still
      # passes it, and secretctl refuses it at runtime.
      checks.pgp-keys =
        pkgs.runCommand "pgp-keys"
          {
            nativeBuildInputs = [ pkgs.gnupg ];
            keys = ../keys/pgp;
          }
          ''
            export GNUPGHOME="$(mktemp -d)"
            shopt -s nullglob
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
              # One transferable public key: its public key packet first, then
              # only user IDs, user attributes, subkeys and signatures, none of
              # them a key revocation (gpg --import applies one to the key it
              # names, whichever that is).
              gpg --batch --list-packets -- "$key" >packets
              awk -v name="$name" '
                function fail(message) { if (problem == "") problem = message }
                /^:/ {
                  if (signature) fail("contains a signature packet without a class in gpg\047s listing")
                  signature = 0
                  packets++
                  packet = substr($0, 2)
                  sub(/:.*/, "", packet)
                  if (packets == 1) {
                    if (packet != "public key packet") fail("starts with a " packet ", not the public key packet")
                  } else if (packet == "signature packet") signature = 1
                  else if (packet !~ /^(user ID|attribute|public sub key) packet$/) fail("contains a " packet " besides the key")
                  next
                }
                signature && /^[ \t]*version / {
                  signature = 0
                  if ($0 ~ /, sigclass 0x20(,|$)/) fail("contains a key revocation signature (class 0x20)")
                  else if ($0 !~ /, sigclass /) fail("contains a signature packet without a class in gpg\047s listing")
                }
                END {
                  if (signature) fail("contains a signature packet without a class in gpg\047s listing")
                  if (packets == 0) fail("gpg --list-packets lists no packets")
                  if (problem != "") { print name ": " problem > "/dev/stderr"; exit 1 }
                }
              ' packets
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
