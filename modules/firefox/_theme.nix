# A Firefox theme from a colour scheme's roles. Each scheme maps its own
# palette to the roles (modules/colour-schemes); `keys` maps the roles to
# the theme keys Firefox reads, the same for every scheme. Keys left out
# fall back to Firefox's defaults.
{
  roles = {
    frame = "window background behind the tab strip";
    frameText = "text on the frame";
    toolbar = "toolbars, and the gaps around the page and the sidebar";
    toolbarText = "toolbar text";
    icons = "toolbar icons";
    attention = "icons asking for attention";
    accent = "focus rings, the selected tab's line, loading indicators";
    field = "the address bar";
    fieldFocus = "the address bar while focused";
    fieldBorder = "the address bar's border";
    text = "text in fields, the sidebar, popups and new tab page";
    selection = "the background of selected text in fields";
    selectionText = "selected text in fields";
    hover = "a hovered toolbar button";
    pressed = "a pressed toolbar button";
    tabSelected = "the selected tab";
    sidebar = "built-in sidebar panels";
    sidebarHighlight = "the selected row in a sidebar";
    sidebarHighlightText = "text in the selected row in a sidebar";
    popup = "menus, panels and the address bar's results";
    popupHighlight = "the selected row in a popup";
    border = "borders of popups and the sidebar";
    separator = "separators between toolbar items";
    contentSeparator = "lines between the toolbars and the page";
    page = "the new tab page";
  };

  keys = {
    frame = "frame";
    frame_inactive = "frame";
    tab_background_text = "frameText";
    toolbar = "toolbar";
    toolbar_text = "toolbarText";
    icons = "icons";
    icons_attention = "attention";
    toolbar_field = "field";
    toolbar_field_text = "text";
    toolbar_field_focus = "fieldFocus";
    toolbar_field_text_focus = "text";
    toolbar_field_border = "fieldBorder";
    toolbar_field_border_focus = "accent";
    toolbar_field_highlight = "selection";
    toolbar_field_highlight_text = "selectionText";
    toolbar_field_separator = "separator";
    toolbar_vertical_separator = "separator";
    toolbar_top_separator = "contentSeparator";
    toolbar_bottom_separator = "contentSeparator";
    button_background_hover = "hover";
    button_background_active = "pressed";
    tab_selected = "tabSelected";
    tab_text = "text";
    tab_line = "accent";
    tab_loading = "accent";
    tab_background_separator = "separator";
    sidebar = "sidebar";
    sidebar_text = "text";
    sidebar_highlight = "sidebarHighlight";
    sidebar_highlight_text = "sidebarHighlightText";
    sidebar_border = "border";
    popup = "popup";
    popup_text = "text";
    popup_border = "border";
    popup_highlight = "popupHighlight";
    popup_highlight_text = "text";
    ntp_background = "page";
    ntp_card_background = "popup";
    ntp_text = "text";
  };

  # An unsigned extension in home-manager's extensions.packages layout that
  # applies the theme with theme.update. A static theme would not do:
  # Firefox 163 installs every sideloaded theme disabled, and
  # extensions.activeThemeID selects only a built-in one.
  package =
    pkgs:
    {
      id,
      name,
      roles,
    }:
    let
      inherit (import ./_theme.nix) keys;
      colors = builtins.mapAttrs (_: role: roles.${role}) keys;
      background = builtins.path {
        path = ./_theme-background.js;
        name = "background.js";
      };
      manifest = {
        manifest_version = 2;
        name = "${name} theme";
        version = "1.0";
        browser_specific_settings.gecko.id = id;
        permissions = [ "theme" ];
        background.scripts = [
          "theme.js"
          "background.js"
        ];
      };
    in
    pkgs.runCommand "firefox-theme-${id}"
      {
        nativeBuildInputs = [ pkgs.zip ];
        passthru = {
          addonId = id;
          inherit colors;
        };
      }
      ''
        cp ${pkgs.writeText "manifest.json" (builtins.toJSON manifest)} manifest.json
        echo ${pkgs.lib.escapeShellArg "const theme = ${builtins.toJSON { inherit colors; }};"} > theme.js
        cp ${background} background.js
        dir=$out/share/mozilla/extensions/{ec8030f7-c20a-464f-9b0e-13a3a9e97384}
        mkdir -p "$dir"
        TZ=UTC touch -t 198001010000 manifest.json theme.js background.js
        TZ=UTC zip -X -q "$dir/${id}.xpi" manifest.json theme.js background.js
      '';
}
