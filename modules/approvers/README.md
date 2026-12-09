# Approvers

The approvers are the keys whose signature lets a signed statement, such
as a deploy statement, through on a host. The list is
`_registry.nix`, which also has its entry format. Each entry is a WebAuthn
credential or a key of the ssh-trust registry.

- `lib.approvers`: the registry, checked (`entries`), and `mkDocument`,
  which checks a list of entries and makes the document below.
- `modules.nixos.approvers`: with `swanLake.approvers.enable`, renders
  `/etc/swan-lake/approvers.json` from the registry and
  `swanLake.approvers.extraApprovers` (a VM test's test approver, for
  example).

The checks refuse an entry with an unknown field, a bad name, an empty
description, both or neither of `webauthn` and `sshKey`, a value that is
not unpadded base64url, an algorithm other than ES256 and EdDSA, or an
`sshKey` that is not in the ssh-trust registry. Names, and WebAuthn
credential ids, are unique. They do not decode the COSE key: the verifier
does, and refuses a key whose algorithm is not the entry's.

## /etc/swan-lake/approvers.json

UTF-8 JSON on one line, then a newline. Object keys are sorted, approvers
by name, so the same list always gives the same bytes.

```json
{
  "approvers": [
    {
      "description": "YubiKey 5C NFC (USB-C, keychain)",
      "name": "yk-usb-c-5-nfc",
      "webauthn": {
        "algorithm": "ES256",
        "credentialId": "<base64url>",
        "publicKeyCose": "<base64url>"
      }
    },
    {
      "description": "Resident FIDO2 key on YubiKey 5C NFC",
      "name": "yk-usb-c-5-nfc-ssh",
      "sshKey": {
        "id": "hsm-yk-usb-c-5-nfc",
        "publicKey": "sk-ssh-ed25519@openssh.com AAAA..."
      }
    }
  ],
  "schema": "swan-lake-approvers",
  "version": 1
}
```

- `schema` is always `swan-lake-approvers`. `version` is 1; a change that
  a reader of this version would misread gets a new version.
- Each approver has `name`, `description` and exactly one of `webauthn`
  and `sshKey`.
- `webauthn`: `credentialId` and `publicKeyCose` (the COSE_Key) are
  base64url without padding, as WebAuthn gives them; `algorithm` is
  `ES256` or `EdDSA`.
- `sshKey`: `id` is the key's id in the ssh-trust registry, `publicKey`
  its public key as `TYPE BASE64`, without a comment, as in
  `authorized_keys` or, after a principal, an `allowed_signers` line.
