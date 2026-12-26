# Each profile gets the extension with its own generated theme, installed
# in that profile only, with its scheme's colours.
{
  pkgs,
  inputs,
  module,
  colourSchemes,
  themeId,
}:
let
  inherit (pkgs) lib;
  custom = colourSchemes.zenburn // {
    name = "Custom";
    roles = colourSchemes.zenburn.roles // {
      toolbar = "#123456";
    };
  };
  # Each profile's scheme as declared (null: the default) and the toolbar
  # colour it should get.
  profiles = {
    dev-edition-default = {
      scheme = null;
      toolbar = colourSchemes.zenburn.roles.toolbar;
    };
    work = {
      id = 1;
      scheme = "catppuccin-mocha";
      toolbar = colourSchemes.catppuccin-mocha.roles.toolbar;
    };
    "odd name" = {
      id = 2;
      scheme = custom;
      toolbar = "#123456";
    };
  };

  hm = inputs.home-manager.lib.homeManagerConfiguration {
    inherit pkgs;
    modules = [
      module
      {
        options.impermanence.local-directories = lib.mkOption {
          type = lib.types.listOf lib.types.str;
          default = [ ];
        };
        config = {
          _module.args.osConfig.services.graphical-desktop.enable = false;
          home.username = "tester";
          home.homeDirectory = "/home/tester";
          home.stateVersion = "26.05";
          programs.man.enable = false;
          programs.firefox.profiles = lib.mapAttrs (
            _: p:
            lib.optionalAttrs (p ? id) { inherit (p) id; }
            // lib.optionalAttrs (p.scheme != null) { colourScheme = p.scheme; }
          ) profiles;
        };
      }
    ];
  };
  firefoxCfg = hm.config.programs.firefox;
  file =
    name: leaf:
    hm.config.home.file."${firefoxCfg.profilesPath}/${firefoxCfg.profiles.${name}.path}/${leaf}".source;

  checkProfile =
    name: p:
    let
      id = themeId name;
      others = map themeId (lib.attrNames (lib.removeAttrs profiles [ name ]));
    in
    ''
      echo ${lib.escapeShellArg name}
      ext=${file name "extensions"}
      unzip -p "$ext"/${lib.escapeShellArg "${id}.xpi"} manifest.json > manifest.json
      [ "$(jq -r .browser_specific_settings.gecko.id manifest.json)" = ${lib.escapeShellArg id} ]
      unzip -p "$ext"/${lib.escapeShellArg "${id}.xpi"} theme.js \
        | sed -n 's/^const theme = \(.*\);$/\1/p' > theme.json
      [ "$(jq -r .colors.toolbar theme.json)" = ${lib.escapeShellArg p.toolbar} ]
      for other in ${lib.escapeShellArgs others}; do
        [ ! -e "$ext/$other.xpi" ] || { echo "$other is installed in ${name}"; exit 1; }
      done
    '';
in
pkgs.runCommand "firefox-profile-themes-test"
  {
    nativeBuildInputs = [
      pkgs.jq
      pkgs.unzip
    ];
  }
  ''
    set -euo pipefail
    ${lib.concatStrings (lib.mapAttrsToList checkProfile profiles)}
    touch $out
  ''
