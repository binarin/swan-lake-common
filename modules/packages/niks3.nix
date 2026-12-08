{ inputs, ... }:
{
  # niks3, the S3-backed Nix binary cache's server and client, from the niks3
  # input. The overlay replaces nixpkgs' niks3 with it.
  perSystem =
    { inputs', ... }:
    {
      packages.niks3 = inputs'.niks3.packages.niks3;
    };

  flake.overlays.niks3 = final: _prev: {
    niks3 = inputs.niks3.packages.${final.stdenv.hostPlatform.system}.niks3;
  };
}
