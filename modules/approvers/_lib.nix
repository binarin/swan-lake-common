# Pure helpers over the approvers registry. Exported as `lib.approvers`.
# `sshTrust` is `lib.sshTrust`, which resolves `sshKey` entries.
{ lib, sshTrust }:
let
  inherit (builtins)
    attrNames
    isAttrs
    isString
    match
    stringLength
    toJSON
    ;

  registry = import ./_registry.nix;

  schema = "swan-lake-approvers";
  version = 1;

  algorithms = [
    "ES256"
    "EdDSA"
  ];

  entryFields = [
    "name"
    "description"
    "webauthn"
    "sshKey"
  ];
  webauthnFields = [
    "algorithm"
    "credentialId"
    "publicKeyCose"
  ];

  validName = s: isString s && match "[A-Za-z0-9][A-Za-z0-9._-]*" s != null;

  # Unpadded base64url: its alphabet only, and no length that leaves a
  # single character over (no whole byte).
  isBase64url = s: isString s && match "[A-Za-z0-9_-]+" s != null && lib.mod (stringLength s) 4 != 1;

  # One entry of the registry's format, checked, in the document's form.
  normalizeEntry =
    entry:
    let
      label = if isAttrs entry && isString (entry.name or null) then "`${entry.name}`" else toJSON entry;
      check = cond: msg: lib.assertMsg cond "approvers: entry ${label}: ${msg}";
      unknown = lib.subtractLists entryFields (attrNames entry);
      hasWebauthn = entry ? webauthn;
      hasSshKey = entry ? sshKey;
    in
    assert lib.assertMsg (isAttrs entry) "approvers: an entry is not an attribute set: ${toJSON entry}";
    assert check (unknown == [ ]) "unknown fields ${toJSON unknown}";
    assert check (validName (
      entry.name or null
    )) "`name` must be letters, digits, `.`, `_` and `-`, starting with a letter or digit";
    assert check (
      isString (entry.description or null) && entry.description != ""
    ) "`description` must be a non-empty string";
    assert check (hasWebauthn != hasSshKey) "needs exactly one of `webauthn` and `sshKey`";
    {
      inherit (entry) name description;
    }
    // lib.optionalAttrs hasWebauthn {
      webauthn =
        let
          w = entry.webauthn;
        in
        assert check (isAttrs w) "`webauthn` must be an attribute set";
        assert check (
          lib.sort lib.lessThan (attrNames w) == webauthnFields
        ) "`webauthn` must have exactly the fields ${toJSON webauthnFields}";
        assert check (isBase64url w.credentialId)
          "`webauthn.credentialId` must be base64url without padding";
        assert check (isBase64url w.publicKeyCose)
          "`webauthn.publicKeyCose` must be base64url without padding";
        assert check (lib.elem w.algorithm algorithms)
          "`webauthn.algorithm` must be one of ${toJSON algorithms}";
        {
          inherit (w) credentialId publicKeyCose algorithm;
        };
    }
    // lib.optionalAttrs hasSshKey {
      sshKey =
        assert check (isString entry.sshKey) "`sshKey` must be the id of a key in the ssh-trust registry";
        {
          id = entry.sshKey;
          inherit (sshTrust.key entry.sshKey) publicKey;
        };
    };

  # The document /etc/swan-lake/approvers.json holds, from a list of
  # entries in the registry's format: each checked, the names and WebAuthn
  # credential ids unique, sorted by name.
  mkDocument =
    entries:
    let
      normalized = map normalizeEntry entries;
      duplicates =
        values:
        attrNames (
          lib.filterAttrs (_: n: n > 1) (
            lib.foldl' (acc: v: acc // { ${v} = (acc.${v} or 0) + 1; }) { } values
          )
        );
      duplicateNames = duplicates (map (e: e.name) normalized);
      duplicateCredentials = duplicates (
        map (e: e.webauthn.credentialId) (lib.filter (e: e ? webauthn) normalized)
      );
    in
    assert lib.assertMsg (duplicateNames == [ ]) "approvers: duplicate names ${toJSON duplicateNames}";
    assert lib.assertMsg (
      duplicateCredentials == [ ]
    ) "approvers: WebAuthn credential ids registered more than once ${toJSON duplicateCredentials}";
    {
      inherit schema version;
      approvers = lib.sortOn (e: e.name) normalized;
    };
in
assert lib.assertMsg (registry.schemaVersion == 1) "approvers: unknown registry schemaVersion";
{
  inherit
    registry
    schema
    version
    algorithms
    normalizeEntry
    mkDocument
    ;

  # The registry's own entries, checked.
  entries = (mkDocument registry.approvers).approvers;
}
