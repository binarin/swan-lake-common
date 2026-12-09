{
  pkgs,
  inputs,
  module,
}:
let
  hm = inputs.home-manager.lib.homeManagerConfiguration {
    inherit pkgs;
    modules = [
      module
      {
        _module.args.osConfig.services.graphical-desktop.enable = false;
        home.username = "tester";
        home.homeDirectory = "/home/tester";
        home.stateVersion = "26.05";
        programs.man.enable = false;
        programs.git.settings.user = {
          name = "Default Tester";
          email = "tester@example.org";
        };
        swanLake.git.remoteIdentities = [
          {
            remoteUrl = "**/widgets**";
            name = "Example Org Tester";
            email = "tester@example-org.example";
          }
        ];
      }
    ];
  };
in
pkgs.runCommand "git-remote-identities" { nativeBuildInputs = [ pkgs.git ]; } ''
  set -eu
  export HOME=$PWD/home
  mkdir -p "$HOME/.config/git"
  cp ${hm.config.home-files}/.config/git/config "$HOME/.config/git/config"

  identity() { # repository, remote URL or "", expected "name <email>"
    git init -q "$1"
    [ -z "$2" ] || git -C "$1" remote add origin "$2"
    actual="$(git -C "$1" config user.name) <$(git -C "$1" config user.email)>"
    [ "$actual" = "$3" ] || { echo "$1: '$actual' != '$3'"; exit 1; }
  }
  identity matching https://forge.example.org/example-org/widgets.git "Example Org Tester <tester@example-org.example>"
  identity matching-ssh git@forge.example.org:example-org/widgets.git "Example Org Tester <tester@example-org.example>"
  identity other https://forge.example.org/example-org/gadgets.git "Default Tester <tester@example.org>"
  identity no-remote "" "Default Tester <tester@example.org>"
  touch $out
''
