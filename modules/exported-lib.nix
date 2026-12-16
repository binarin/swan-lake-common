{
  inputs,
  self,
  lib,
  ...
}:
{
  options = {
    flake.lib = lib.mkOption {
      type = lib.types.lazyAttrsOf lib.types.raw;
      default = { };
      description = "Exported library helpers";
    };
  };
  config = {
    flake.lib.import-tree = inputs.import-tree;
    flake.lib.ciSnapshotDemoMarker = "sl-0541-stacked-pr-proof-6d3e2bf4";
  };
}
