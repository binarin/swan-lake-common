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

  approvers = [ ];
}
