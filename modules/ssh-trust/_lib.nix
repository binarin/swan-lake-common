# Pure helpers over the public key registry. Exported as `lib.sshTrust`.
{ lib }:
let
  inherit (lib)
    attrNames
    concatStringsSep
    filterAttrs
    groupBy
    isString
    mapAttrs
    sort
    ;

  registry = import ./_registry.nix;

  validName = s: isString s && builtins.match "[^[:space:],]+" s != null;

  normalizeKey =
    id: k:
    let
      fields = lib.splitString " " k.publicKey;
    in
    assert lib.assertMsg (
      builtins.length fields == 2
    ) "ssh-trust: key `${id}` publicKey must be exactly `TYPE BASE64`, keep comments in `comment`";
    {
      inherit id;
      inherit (k) publicKey;
      description = k.description or id;
      comment = k.comment or null;
      trust = {
        login = false;
        userCa = false;
        hostCa = false;
      }
      // (k.trust or { });
    };

  keys =
    let
      normalized = mapAttrs normalizeKey registry.keys;
      duplicates = filterAttrs (_: ids: builtins.length ids > 1) (
        lib.mapAttrs (_: map (k: k.id)) (groupBy (k: k.publicKey) (builtins.attrValues normalized))
      );
    in
    assert lib.assertMsg (
      duplicates == { }
    ) "ssh-trust: registry ids share key material: ${builtins.toJSON (builtins.attrValues duplicates)}";
    normalized;

  key = id: keys.${id} or (throw "ssh-trust: unknown key id `${id}`");

  # An authorized_keys / TrustedUserCaKeys line. The registry id is the
  # comment, so audit logs and files name the key the same way the registry does.
  keyLine = id: "${(key id).publicKey} ${id}";

  idsWithRole = role: sort lib.lessThan (attrNames (filterAttrs (_: k: k.trust.${role}) keys));

  # `TYPE BASE64` of an authorized_keys line, dropping options and comment.
  # Options may contain quoted spaces, so locate the key type instead of
  # counting fields.
  identityOf =
    line:
    let
      m = builtins.match "(.*[ ,])?((ssh|ecdsa|sk)-[^ ]+ [A-Za-z0-9+/=]+)( .*)?" line;
    in
    if m == null then throw "ssh-trust: cannot parse key line `${line}`" else builtins.elemAt m 1;

  idByIdentity = lib.listToAttrs (lib.mapAttrsToList (id: k: lib.nameValuePair k.publicKey id) keys);

  # Principal entries are either a bare principal name, or
  # `{ name; options; }` for an authorized_principals line with options,
  # such as `restrict,command="..."`.
  normalizePrincipal =
    p:
    let
      entry =
        if isString p then
          {
            name = p;
            options = null;
          }
        else
          {
            inherit (p) name;
            options = p.options or null;
          };
    in
    assert lib.assertMsg (validName entry.name)
      "ssh-trust: principal `${builtins.toJSON p}` must be a bare name without whitespace or commas; put options in `options`";
    entry;

  principalLine = p: if p.options == null then p.name else "${p.options} ${p.name}";

  # Direct key grants: a registry id, or `{ key = id; options = "..."; }`.
  normalizeDirectKey =
    g:
    if isString g then
      {
        key = (key g).id;
        options = null;
      }
    else
      {
        key = (key g.key).id;
        options = g.options or null;
      };

  directKeyLine = g: (lib.optionalString (g.options != null) "${g.options} ") + keyLine g.key;

  defaultPrincipal =
    machine: user:
    assert lib.assertMsg (validName machine) "ssh-trust: invalid machine name `${machine}`";
    assert lib.assertMsg (validName user) "ssh-trust: invalid account name `${user}`";
    "${machine}--${user}";

  # The registry as the signing CLI reads it.
  registryDocument = {
    schema = "swan-lake-ssh-trust-registry";
    version = 1;
    keys = mapAttrs (_: k: { inherit (k) publicKey description trust; }) keys;
  };

  # known_hosts host patterns for an IPv4 network: whole octets become `*`,
  # and the octet a prefix splits is enumerated (/22 gives `10.0.0.*` ..
  # `10.0.3.*`; /25 the 128 addresses; /32 the address). OpenSSH's `*`
  # matches any run of characters, dots included, so each wildcard stands for
  # one octet. The network address must have no host bits set.
  ipv4HostPatterns =
    { network, prefix }:
    let
      m = builtins.match "(0|[1-9][0-9]{0,2})\\.(0|[1-9][0-9]{0,2})\\.(0|[1-9][0-9]{0,2})\\.(0|[1-9][0-9]{0,2})" network;
      octets = map builtins.fromJSON m;
      whole = prefix / 8;
      split = prefix - whole * 8;
      # Addresses the split octet takes: 2^(8 - split).
      span = builtins.foldl' (n: _: n * 2) 1 (lib.range 1 (8 - split));
      fixed = map toString (lib.take whole octets);
      stars = n: lib.genList (_: "*") n;
      hostBitsClear =
        lib.all (o: o == 0) (lib.drop (whole + 1) octets)
        && (whole == 4 || lib.mod (builtins.elemAt octets whole) (if split == 0 then 256 else span) == 0);
    in
    assert lib.assertMsg (
      m != null && lib.all (o: o <= 255) octets
    ) "ssh-trust: `${toString network}` is not an IPv4 address";
    assert lib.assertMsg (
      builtins.isInt prefix && prefix >= 0 && prefix <= 32
    ) "ssh-trust: IPv4 prefix `${toString prefix}` is not between 0 and 32";
    assert lib.assertMsg hostBitsClear
      "ssh-trust: ${network}/${toString prefix} has host bits set; give the network address";
    if split == 0 then
      [ (concatStringsSep "." (fixed ++ stars (4 - whole))) ]
    else
      lib.genList (
        i:
        concatStringsSep "." (
          fixed ++ [ (toString (builtins.elemAt octets whole + i)) ] ++ stars (3 - whole)
        )
      ) span;

  # Host patterns for a network: `*.DOMAIN` for its domain and the address
  # patterns of `ipv4HostPatterns`. Either part may be left out; a tailnet is
  # `{ domain = "TAILNET.ts.net"; network = "100.64.0.0"; prefix = 10; }`.
  networkHostPatterns =
    {
      domain ? null,
      network ? null,
      prefix ? null,
    }:
    assert lib.assertMsg (
      domain != null || network != null
    ) "ssh-trust: networkHostPatterns needs a domain or a network";
    assert lib.assertMsg (
      (network == null) == (prefix == null)
    ) "ssh-trust: networkHostPatterns needs both network and prefix, or neither";
    assert lib.assertMsg (
      domain == null || validName domain
    ) "ssh-trust: invalid domain `${toString domain}`";
    lib.optional (domain != null) "*.${domain}"
    ++ lib.optionals (network != null) (ipv4HostPatterns {
      inherit network prefix;
    });

  # ssh looks a host up as `[HOST]:PORT` when the port is not 22, which a
  # plain pattern does not match; each plain pattern also gets its bracketed
  # form for any port. Already bracketed patterns are kept as they are.
  knownHostsPortPatterns =
    patterns:
    let
      bracketed = p: lib.hasPrefix "[" p || lib.hasPrefix "![" p;
      withPort = p: if lib.hasPrefix "!" p then "![${lib.removePrefix "!" p}]:*" else "[${p}]:*";
    in
    lib.unique (patterns ++ map withPort (lib.filter (p: !bracketed p) patterns));

  # known_hosts lines: `@cert-authority PATTERNS KEY ID` for each `hostCa`
  # key, the patterns with their port forms, and `@revoked * KEY` for each
  # revoked key (`TYPE BASE64`, options and comments dropped). A revoked
  # plain key also revokes every certificate of that key.
  hostCaKnownHostsLines =
    {
      hostPatterns,
      revokedKeys ? [ ],
    }:
    let
      patterns = knownHostsPortPatterns hostPatterns;
    in
    assert lib.assertMsg (
      hostPatterns != [ ]
    ) "ssh-trust: host CA trust needs at least one host pattern";
    assert lib.assertMsg (lib.all validName hostPatterns)
      "ssh-trust: host patterns ${builtins.toJSON hostPatterns} must be non-empty and without whitespace or commas";
    map (id: "@cert-authority ${concatStringsSep "," patterns} ${keyLine id}") (idsWithRole "hostCa")
    ++ map (k: "@revoked * ${k}") (lib.unique (map identityOf revokedKeys));

  manifestSchema = "swan-lake-ssh-trust-manifest";
  manifestVersion = 1;

  # Combine per-machine `swanLake.sshTrust.manifestEntry` values into the
  # versioned document the signing CLI consumes.
  mkManifest =
    entries:
    let
      byMachine = groupBy (e: e.machine) entries;
      dup = attrNames (filterAttrs (_: es: builtins.length es > 1) byMachine);
    in
    assert lib.assertMsg (
      dup == [ ]
    ) "ssh-trust: duplicate manifest machines: ${concatStringsSep ", " dup}";
    {
      schema = manifestSchema;
      version = manifestVersion;
      userCaKeys = map (id: {
        inherit id;
        inherit (key id) publicKey;
      }) (idsWithRole "userCa");
      machines = mapAttrs (_: es: (builtins.head es).accounts) byMachine;
    };
in
{
  inherit
    registry
    keys
    key
    keyLine
    identityOf
    idByIdentity
    normalizePrincipal
    principalLine
    normalizeDirectKey
    directKeyLine
    defaultPrincipal
    registryDocument
    ipv4HostPatterns
    networkHostPatterns
    knownHostsPortPatterns
    hostCaKnownHostsLines
    manifestSchema
    manifestVersion
    mkManifest
    ;

  loginKeyIds = idsWithRole "login";
  userCaKeyIds = idsWithRole "userCa";
  hostCaKeyIds = idsWithRole "hostCa";
  loginKeyLines = map keyLine (idsWithRole "login");
  userCaKeyLines = map keyLine (idsWithRole "userCa");
  hostCaKeyLines = map keyLine (idsWithRole "hostCa");
}
