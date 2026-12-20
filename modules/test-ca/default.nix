# The committed test CA (README.md): `common.lib.testCA.cert` for a test
# node's `security.pki.certificateFiles`, and `common.lib.testCA.issue`
# for a server certificate signed by it.
{ self, ... }:
let
  cert = ./ca.pem;
  key = ./ca-key.pem;

  issue =
    {
      pkgs,
      name,
      sans ? [ "DNS:${name}" ],
      days ? 36500,
    }:
    pkgs.runCommand "test-ca-${name}"
      {
        nativeBuildInputs = [ pkgs.openssl ];
        # The strict X.509 checks of OpenSSL 3 and of Python's default
        # context ask for the key identifiers and usages.
        ext = ''
          basicConstraints = critical, CA:FALSE
          keyUsage = critical, digitalSignature
          extendedKeyUsage = serverAuth, clientAuth
          subjectKeyIdentifier = hash
          authorityKeyIdentifier = keyid, issuer
          subjectAltName = ${pkgs.lib.concatStringsSep ", " sans}
        '';
        passAsFile = [ "ext" ];
      }
      ''
        mkdir $out
        openssl req -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes \
          -keyout $out/key.pem -out leaf.csr -subj ${pkgs.lib.escapeShellArg "/CN=${name}"}
        openssl x509 -req -in leaf.csr -CA ${cert} -CAkey ${key} -set_serial 0x$(openssl rand -hex 16) \
          -days ${toString days} -sha256 -extfile $extPath -out $out/cert.pem
        cat $out/cert.pem ${cert} >$out/fullchain.pem
      '';
in
{
  flake.lib.testCA = { inherit cert issue; };

  perSystem =
    { pkgs, ... }:
    {
      # The committed key is the certificate's, and an issued certificate
      # passes OpenSSL's strict checks for its names.
      tests.test-ca =
        let
          leaf = self.lib.testCA.issue {
            inherit pkgs;
            name = "test-ca-check";
            sans = [
              "DNS:test-ca-check"
              "IP:192.0.2.1"
            ];
          };
        in
        pkgs.runCommand "test-ca-check" { nativeBuildInputs = [ pkgs.openssl ]; } ''
          [ "$(openssl pkey -in ${key} -pubout)" = "$(openssl x509 -in ${cert} -noout -pubkey)" ]
          [ "$(openssl pkey -in ${leaf}/key.pem -pubout)" = "$(openssl x509 -in ${leaf}/cert.pem -noout -pubkey)" ]
          openssl verify -x509_strict -purpose sslserver -CAfile ${cert} ${leaf}/cert.pem
          openssl verify -x509_strict -verify_hostname test-ca-check -CAfile ${cert} ${leaf}/cert.pem
          openssl verify -x509_strict -verify_ip 192.0.2.1 -CAfile ${cert} ${leaf}/cert.pem
          ! openssl verify -x509_strict -verify_hostname other -CAfile ${cert} ${leaf}/cert.pem
          openssl verify -x509_strict -CAfile ${cert} -untrusted ${leaf}/fullchain.pem ${leaf}/fullchain.pem
          touch $out
        '';
    };
}
