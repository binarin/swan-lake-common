# The default for a bare flake installable, not every output of its derivation.
# Mirrors InstallableFlake::toDerivedPaths in Nix 2.35.6 and the eval runner's
# Determinate fork. An explicit output selection takes precedence over meta.
d:
let
  listed =
    if d ? outputSpecified then
      if d.outputSpecified && d ? outputName then [ d.outputName ] else [ ]
    else
      assert builtins.isInt (d.meta.priority or 0);
      d.meta.outputsToInstall or [ ];
  names = if listed == [ ] then [ "out" ] else listed;
in
assert d.type or null == "derivation";
assert builtins.all (n: builtins.isString n && !builtins.hasContext n) names;
{
  inherit (d) drvPath;
  outputs = builtins.listToAttrs (
    map (name: {
      inherit name;
      value = d.${name}.outPath;
    }) names
  );
}
