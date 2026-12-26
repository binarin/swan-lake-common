# -*- mode: nix; eval: (rainbow-mode 1); -*-
{
  inputs,
  ...
}:
let
  emacsZenburnColors = (import ./colour-schemes/_zenburn.nix).palette;
in
{
  # flake.modules.<class>.<name>: zenburn is a `generic` module, imported by
  # NixOS and home-manager modules alike.
  imports = [ inputs.flake-parts.flakeModules.modules ];

  flake.modules.generic.zenburn =
    {
      config,
      lib,
      pkgs,
      ...
    }:
    {
      key = "swan-lake-common.modules.generic.zenburn";
      options = {
        zenburn = {
          colors = lib.mapAttrs (
            nm: val:
            lib.mkOption {
              default = val;
              type = lib.types.str;
              description = "Zenburn color ${nm}";
            }
          ) emacsZenburnColors;
          faces = lib.mapAttrs (
            _nm: val:
            with lib;
            with types;
            optionalAttrs (val ? "fg") {
              fg = mkOption {
                type = nullOr str;
                description = "Face foreground color - #XXXXXX";
                default = emacsZenburnColors."${val.fg}";
              };
            }
            // optionalAttrs (val ? "bold") {
              bold = mkOption {
                type = bool;
                description = "Is the face bold?";
                default = val.bold;
              };
            }
            // optionalAttrs (val ? "bg") {
              bg = mkOption {
                type = nullOr str;
                description = "Face background color - #XXXXXX";
                default = emacsZenburnColors."${val.bg}";
              };
            }
          );
          cssVars.text =
            with lib;
            pipe emacsZenburnColors [
              attrsToList
              (map ({ name, value }: "--zenburn_${name}: ${value};"))
              (lst: [ ":root {" ] ++ lst ++ [ "}\n" ])
              (concatStringsSep "\n")
              (
                css:
                mkOption {
                  type = types.str;
                  description = "CSS vars like --zenburn_bg_minus_1 as text";
                  default = css;
                }
              )
            ];
          cssVars.file = lib.mkOption {
            type =
              with lib.types;
              oneOf [
                path
                package
              ];
            default = pkgs.writeText "zenburn-colors.css" config.zenburn.cssVars.text;
          };
        };
      };
    };
}
