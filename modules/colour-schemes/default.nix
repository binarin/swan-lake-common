# Colour schemes by name: each a palette in full and the palette mapped to
# the roles of modules/firefox/_theme.nix.
{
  flake.lib.colourSchemes = {
    zenburn = import ./_zenburn.nix;
    catppuccin-mocha = import ./_catppuccin-mocha.nix;
  };
}
