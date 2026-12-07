{ ... }:
{
  perSystem =
    { pkgs, ... }:
    {
      packages.nix-store-edit = pkgs.writeShellApplication {
        name = "nix-store-edit";
        runtimeInputs = with pkgs; [
          coreutils
          findutils
        ];
        text = builtins.readFile ./nix-store-edit.sh;
      };
    };
}
