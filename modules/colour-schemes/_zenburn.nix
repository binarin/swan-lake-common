# -*- mode: nix; eval: (rainbow-mode 1); -*-
# Zenburn as in zenburn-emacs (zenburn-theme.el). Each role follows the
# face Emacs uses for the matching surface, named in its comment, except
# the backgrounds: they go from lighter outside to darker inside, the
# toolbar on the default background and the sidebars and fields below it,
# which suits sites in dark mode, darkest of all.
let
  # With `#` so that rainbow-mode recognizes them; `-`/`+` are spelt
  # `_minus_`/`_plus_` so that the names work as attribute names everywhere.
  palette = {
    "fg_minus_1" = "#656555";
    "fg_minus_05" = "#989890";
    "fg" = "#DCDCCC";
    "fg_plus_1" = "#FFFFEF";
    "fg_plus_2" = "#FFFFFD";
    "bg_minus_2" = "#000000";
    "bg_minus_1" = "#2B2B2B";
    "bg_minus_08" = "#303030";
    "bg_minus_05" = "#383838";
    "bg" = "#3F3F3F";
    "bg_plus_05" = "#494949";
    "bg_plus_1" = "#4F4F4F";
    "bg_plus_2" = "#5F5F5F";
    "bg_plus_3" = "#6F6F6F";
    "red_minus_6" = "#6C3333";
    "red_minus_5" = "#7C4343";
    "red_minus_4" = "#8C5353";
    "red_minus_3" = "#9C6363";
    "red_minus_2" = "#AC7373";
    "red_minus_1" = "#BC8383";
    "red" = "#CC9393";
    "red_plus_1" = "#DCA3A3";
    "red_plus_2" = "#ECB3B3";
    "orange" = "#DFAF8F";
    "yellow_minus_2" = "#D0BF8F";
    "yellow_minus_1" = "#E0CF9F";
    "yellow" = "#F0DFAF";
    "green_minus_5" = "#2F4F2F";
    "green_minus_4" = "#3F5F3F";
    "green_minus_3" = "#4F6F4F";
    "green_minus_2" = "#5F7F5F";
    "green_minus_1" = "#6F8F6F";
    "green" = "#7F9F7F";
    "green_plus_1" = "#8FB28F";
    "green_plus_2" = "#9FC59F";
    "green_plus_3" = "#AFD8AF";
    "green_plus_4" = "#BFEBBF";
    "cyan" = "#93E0E3";
    "blue_plus_3" = "#BDE0F3";
    "blue_plus_2" = "#ACE0E3";
    "blue_plus_1" = "#94BFF3";
    "blue" = "#8CD0D3";
    "blue_minus_1" = "#7CB8BB";
    "blue_minus_2" = "#6CA0A3";
    "blue_minus_3" = "#5C888B";
    "blue_minus_4" = "#4C7073";
    "blue_minus_5" = "#366060";
    "magenta" = "#DC8CC3";
  };
in
{
  name = "Zenburn";
  inherit palette;
  roles = with palette; {
    frame = bg_minus_1; # darker inside: Sidebery's body
    frameText = fg; # tab-bar-tab-inactive
    toolbar = bg; # default
    toolbarText = green_plus_1; # mode-line
    icons = green_plus_1; # mode-line
    attention = orange; # mode-line-highlight
    accent = yellow; # link, minibuffer-prompt
    field = bg_minus_05; # between toolbar and frame
    fieldFocus = bg; # default
    fieldBorder = bg; # default: no visible border
    text = fg; # default
    selection = bg_minus_1; # region
    selectionText = fg; # region keeps the default foreground
    hover = bg_minus_05; # highlight, the mouse-face
    pressed = bg_plus_1; # custom-button-pressed
    tabSelected = bg; # tab-bar-tab
    sidebar = bg; # default
    sidebarHighlight = bg_minus_05; # hl-line
    sidebarHighlightText = fg; # hl-line keeps the default foreground
    popup = bg_plus_1; # tooltip, company-tooltip, corfu-default
    popupHighlight = bg_minus_1; # company-tooltip-selection, corfu-current
    border = bg_plus_3; # window-divider
    separator = bg_plus_3; # window-divider
    contentSeparator = bg; # default: no line under the toolbar
    page = bg; # default
  };
}
