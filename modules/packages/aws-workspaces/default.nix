{ ... }:
{
  # The Amazon WorkSpaces client in an FHS environment. A package only, no
  # overlay: nixpkgs has an aws-workspaces of its own.
  perSystem =
    { pkgs, ... }:
    {
      packages.aws-workspaces = pkgs.callPackage ./_package.nix { };
    };
}
