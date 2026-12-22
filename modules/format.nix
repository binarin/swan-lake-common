# nixfmt as `nix fmt` and as checks.format, for common and its consumers.
let
  formatModule =
    { self, lib, ... }:
    {
      key = "swan-lake-common.modules.flake.format";

      perSystem =
        { pkgs, ... }:
        {
          formatter = pkgs.nixfmt-tree;

          checks.format = pkgs.nixfmt-tree.check (
            lib.cleanSourceWith {
              name = "nix-files";
              # Only the .nix files, so that a change to another file does not
              # rebuild the check.
              src = lib.sources.sourceFilesBySuffices self [ ".nix" ];
            }
          );
        };
    };
in
{
  imports = [ formatModule ];
  flake.flakeModules.format = formatModule;
}
