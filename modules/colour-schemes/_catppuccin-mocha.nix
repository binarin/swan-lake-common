# -*- mode: nix; eval: (rainbow-mode 1); -*-
# Catppuccin Mocha (github.com/catppuccin/palette). The roles follow
# Catppuccin's Firefox port (github.com/catppuccin/firefox, main.js) with
# mauve as its accent, and the style guide (catppuccin/catppuccin,
# docs/style-guide.md) where the port sets nothing.
let
  palette = {
    rosewater = "#f5e0dc";
    flamingo = "#f2cdcd";
    pink = "#f5c2e7";
    mauve = "#cba6f7";
    red = "#f38ba8";
    maroon = "#eba0ac";
    peach = "#fab387";
    yellow = "#f9e2af";
    green = "#a6e3a1";
    teal = "#94e2d5";
    sky = "#89dceb";
    sapphire = "#74c7ec";
    blue = "#89b4fa";
    lavender = "#b4befe";
    text = "#cdd6f4";
    subtext1 = "#bac2de";
    subtext0 = "#a6adc8";
    overlay2 = "#9399b2";
    overlay1 = "#7f849c";
    overlay0 = "#6c7086";
    surface2 = "#585b70";
    surface1 = "#45475a";
    surface0 = "#313244";
    base = "#1e1e2e";
    mantle = "#181825";
    crust = "#11111b";
  };
  accent = palette.mauve;
in
{
  name = "Catppuccin Mocha";
  inherit palette;
  roles = with palette; {
    frame = crust;
    frameText = text;
    toolbar = base;
    toolbarText = text;
    icons = accent;
    attention = accent;
    inherit accent;
    field = mantle;
    fieldFocus = base;
    fieldBorder = base;
    inherit text;
    selection = accent;
    selectionText = base;
    hover = surface0; # style guide: surface elements
    pressed = overlay0;
    tabSelected = base;
    sidebar = base;
    sidebarHighlight = accent;
    sidebarHighlightText = crust;
    popup = base;
    popupHighlight = overlay0;
    border = surface0; # not the port's accent: a mauve frame around every sidebar draws the eye
    separator = surface0;
    contentSeparator = base;
    page = crust;
  };
}
