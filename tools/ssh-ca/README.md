# ssh-ca

Issues OpenSSH user and host certificates from the CAs in common's ssh-trust
registry (`modules/ssh-trust`). OpenSSH's `ssh-keygen -s` does the signing;
this tool plans, checks and validates around it.

## Workflows

```sh
# Everyday: fresh in-memory Ed25519 key, certified and added to $SSH_AUTH_SOCK.
ssh-ca session --ca hsm-yk-usb-c-5-nfc --ca-key ~/.ssh/id_ed25519_sk_rk \
  --policy manifest.json --cartesian server-a,server-b binarin,root

# Certify an existing public key; writes id_ed25519-cert.pub next to it.
ssh-ca sign ~/.ssh/id_ed25519.pub --ca hsm-tz-ca --ca-agent "$TREZOR_AGENT_SOCK" \
  --policy manifest.json --target server-a/binarin

# Exact principals, nothing inferred.
ssh-ca sign key.pub --ca hsm-tz-ca --ca-agent "$TREZOR_AGENT_SOCK" --principal custom

# Explicit principals beside targets: the certificate carries both.
ssh-ca session --ca hsm-yk-usb-c-5-nfc --ca-key ~/.ssh/id_ed25519_sk_rk \
  --policy manifest.json --principal custom --cartesian server-a,server-b binarin

# Host certificate, valid forever, for the names and addresses clients dial.
ssh-ca sign --host secrets/keys/machines/m.ssh_host_ed25519-key.public \
  --output secrets/keys/machines/m.ssh_host_ed25519-key-cert.pub \
  --ca hsm-tz-ca --ca-agent "$TREZOR_AGENT_SOCK" \
  --principal m --principal m.home.example --principal 192.168.2.10
```

The manifest is exported by the consumer flake (nixos-config:
`.#ssh-trust-manifest`). Without one, target mode needs `--default-principals`,
which assumes every target accepts `MACHINE--ACCOUNT` and knows nothing about
custom or legacy server policy.

## Host certificates

`sign --host` issues a host certificate (`ssh-keygen -h`) for one public key:

- Principals are exactly the `--principal` values, at least one; they must
  name the host as clients dial it (short name, FQDN, addresses), since ssh
  checks the name it was given against them. `--target`, `--cartesian`,
  `--policy`, `--default-principals` and `--allow-shared-principals` are
  refused with `--host`.
- The CA must carry the registry's `hostCa` role; user certificates still
  need `userCa`.
- Validity is always forever (`-V always:forever`); `--valid-for` is refused.
  Revocation is by `@revoked` lines in known_hosts (see `modules/ssh-host-trust`),
  not by expiry.
- The key id is `--key-id ID`, or by default
  `ssh-ca:CA:host:PRINCIPAL:FINGERPRINT`, with the first `--principal` as
  given and the subject key's SHA-256 fingerprint.
- The certificate goes to `--output FILE`, or by default OpenSSH's
  `NAME-cert.pub` beside the key (`KEY.pub` becomes `KEY-cert.pub`, any other
  name gets `-cert.pub` appended).
- Plan, confirmation, CA sources and post-signing validation are those of
  user certificates; the validation expects a host certificate valid forever.
  ssh-key cannot represent OpenSSH's `forever` (`valid before` = 2^64-1), so
  ssh-ca parses such a certificate with that field lowered, checks the
  signature over the bytes as issued, and writes the certificate as issued.

## Rules

- One subject and one certificate per run. The rules below on targets,
  manifests and validity are for user certificates. `--target` and each `--cartesian
  MACHINES ACCOUNTS` group are expanded separately and united; groups are never
  multiplied with each other. At most 256 targets.
- `--principal` values are certified as given and infer nothing. Combined with
  targets, the certificate carries the union of both; at most 256 principals.
- With a manifest, unknown targets fail. A target's scoped default principal
  is used; a target without one uses its first accepted principal, which is
  shared. Shared principals, and principals (explicit ones included) that
  manifest targets other than the requested ones also accept, need
  `--allow-shared-principals`. The certificate authorizes every host that
  accepts its principals; the target list and key id restrict nothing.
- `--plan` prints the plan and exits without touching a device, agent or file.
  Otherwise the plan is shown and must be confirmed (`--yes` for automation).
- The CA is identified by registry id. `--ca-key` must hold that public key;
  `--ca-agent` must list it. `--yubikey-serial` requires that `ykman list`
  shows that serial; other keys may be connected. A FIDO credential works only
  on the authenticator that created it, and OpenSSH signs on the device holding
  the handle file's credential, so the handle file (already matched to the
  expected CA) decides the device. Keys without a serial can only be chosen by
  their handle file. An agent cannot prove which device holds a key, so
  serial selection is only available with `--ca-key`. There is no fallback to
  another key, agent or device.
- The returned certificate is checked against the plan (type, CA, subject,
  principals, validity, key id, signature) before it is written or installed.
- `session` requires an existing destination agent (`--agent`, default
  `$SSH_AUTH_SOCK`) and adds the identity with an explicit lifetime, at most the
  certificate validity (default one week). The private key is never written to
  a file. The CA agent and the destination agent are separate options. Once the
  new identity is in, older certificates signed by the same CA are removed from
  that agent (plain keys and other CAs' certificates stay); `--keep-existing`
  keeps them.
- Public inputs and the certificate are staged in a private directory under
  `$XDG_RUNTIME_DIR`, removed (best effort) on normal exit, failure and Ctrl-C. A crash or
  SIGKILL can leave that public material behind until the runtime directory is
  cleaned. Deleting a certificate does not revoke it.
- PINs and touch prompts are OpenSSH's; the tool never takes a PIN.

## Status

Tested with disposable software CAs (Ed25519, ECDSA) and disposable
`ssh-agent`s, for user and host certificates. On hardware, signing with a
YubiKey resident key through `--ca-key` and `--yubikey-serial` works:
swan-lake's host certificates were issued so (`sign --host`, from
hsm-yk-usb-a-5-nfc-fixed, 2026-12-03), and OpenSSH clients accept them.
Signing through trezor-agent is not yet verified on hardware. trezor-agent
pads the integers of its ECDSA signatures with a redundant leading zero byte,
which OpenSSH accepts; ssh-ca re-encodes them minimally before validating and
keeps that canonical certificate. Resident-key recovery (`ssh-keygen -K`) is
not part of this tool.
