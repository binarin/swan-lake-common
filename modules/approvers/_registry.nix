# The approvers: the keys whose signature lets a signed statement, such as
# a deploy statement, through on a host. The NixOS module renders this list
# (with a consumer's extra entries) as /etc/swan-lake/approvers.json, which
# the hosts check statements against (README.md has its format).
#
# Only public material belongs here. Each entry is an attribute set:
#
#   {
#     # Unique; letters, digits, `.`, `_` and `-`, starting with a letter
#     # or digit.
#     name = "yk-usb-c-5-nfc";
#     # Free text, not empty: which key this is.
#     description = "YubiKey 5C NFC (USB-C, keychain)";
#
#     # Exactly one of `webauthn` and `sshKey`.
#
#     # A WebAuthn credential under approve.binarin.info, made on the key
#     # with libfido2's `fido2-cred -M` and printed as this entry by
#     # swan-lake's `deploy-statement approver-entry` (swan-lake's
#     # docs/deploy-gitops.md, "Adding a key"). Both values are base64url
#     # without padding.
#     webauthn = {
#       credentialId = "...";
#       # The credential's public key, a COSE_Key.
#       publicKeyCose = "...";
#       # "ES256" or "EdDSA", the COSE key's algorithm.
#       algorithm = "ES256";
#     };
#
#     # Or an SSH key that signs with `ssh-keygen -Y sign`: the id of a key in
#     # modules/ssh-trust/_registry.nix.
#     sshKey = "hsm-yk-usb-c-5-nfc";
#   }
{
  schemaVersion = 1;

  approvers = [
    {
      name = "hsm-yk-usb-a-5-nfc-fixed";
      description = "YubiKey 5 NFC (USB-A, fixed)";
      webauthn = {
        credentialId = "2ShNBCy-EbQkxuAi4UJpYLZjgkiSrUz1i2ZpAqhICgvEH5yLGIWTcIo_CfMjMEXBrk39yNjCGW42cC7xV3sFXg";
        publicKeyCose = "pQECAyYgASFYIEua3ec9Cids-KW5ChsGhG7-mNxJxLplU6FHqUXiZXnoIlggXgaYt9lo-aOX2wDgbBNp1IbQNVIcHZ5MZ4CjqzlnHEg";
        algorithm = "ES256";
      };
    }
    {
      name = "hsm-security-a";
      description = "Security Key NFC by Yubico";
      webauthn = {
        credentialId = "GoflDJTcuBYnat1BVLcCOoEUMre2SrVA0f_aMjp-GW0tlPa5iZ6re1JSSD9Kj7de9T_gD84dm-150rOZ29tLAg";
        publicKeyCose = "pQECAyYgASFYIA2FrujMqeWxMtza_kwBKuL1trtkPzrie37BWBPlv7SkIlggJTqf0WmKSd3yi03UKvYJtuVIayTaGDGKH34PoIspvnk";
        algorithm = "ES256";
      };
    }
    {
      name = "hsm-yk-usb-a-5-nfc-keychain";
      description = "YubiKey 5 NFC (USB-A, keychain)";
      webauthn = {
        credentialId = "eIqeYp5wkBMeeDWbN2IclwnemIGGN30Q2lW2OYU_RgL7hB0AnLfDGg6HcrQ81U_Ie1UGdFzAEQdKqfmyewyUEw";
        publicKeyCose = "pQECAyYgASFYIEDWeoKuoapA5idj0uyJ1ftxA2bJFp3oXTG20n6lHz_3IlggbA4ZCxZCsVs_2aN9zENaHQKhAHnlrfoO2Gh6mVLmCIQ";
        algorithm = "ES256";
      };
    }
    {
      name = "hsm-yk-usb-c-5-nfc";
      description = "YubiKey 5C NFC (USB-C, keychain)";
      webauthn = {
        credentialId = "ubgT94TBLRRNAlqh7eQE3tSrF2pMkhVorOmMtbOp0iQ7w2mqK38kzMVXkfcDGtKbJcKowsQbKW17qoXQGyhCRg";
        publicKeyCose = "pQECAyYgASFYIKI_3x9vLiNXGWYRz45nzTRtsdDX4cnIDAlcM-kPyBCmIlgggFQnu79bAXIXXSm3Jj7pRXQ6zCP-wjzsozD6oXSlFm4";
        algorithm = "ES256";
      };
    }
  ];
}
