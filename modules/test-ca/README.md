# Test CA

`ca.pem` and `ca-key.pem` are a CA for tests only. The private key is
committed on purpose and is public: nothing outside a test may trust this
CA.

A test that generates its own CA at build time can end up trusting the wrong
one. `security.pki.certificateFiles` copies the CA into the system's CA bundle,
and the bundle keeps no reference to the derivation that made the CA. So the
garbage collector can delete that derivation's output while the bundle stays.
A rebuild then gives the same store path with new random keys, and the old
bundle no longer trusts the certificates. A committed CA has one fixed store
path, so every bundle built from it trusts every certificate it signs.

`common.lib.testCA` (`default.nix`):

- `cert`: the CA certificate, for `security.pki.certificateFiles`.
- `issue { pkgs, name, sans ? [ "DNS:${name}" ], days ? 36500 }`: a
  derivation that generates a new key and a certificate signed by this CA:
  `key.pem`, `cert.pem`, and `fullchain.pem` (the certificate, then the CA).
  The key is new on every build, which is safe because the CA stays the same.

To replace the CA, generate a new one:

```
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -sha256 -days 36500 \
  -keyout ca-key.pem -out ca.pem -subj "/CN=Swan Lake test CA (key public, tests only)" \
  -addext "basicConstraints=critical,CA:TRUE" -addext "keyUsage=critical,keyCertSign,cRLSign"
```
