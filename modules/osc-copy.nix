{ self, ... }:
let
  commonSelf = self;
in
{
  perSystem =
    { pkgs, self', ... }:
    let
      src = ../tools/osc-copy;
    in
    {
      # wl-copy and tmux are deliberately not runtime inputs: osc-copy uses
      # them only when the machine has them on PATH.
      packages.osc-copy = pkgs.writeShellApplication {
        name = "osc-copy";
        runtimeInputs = [ pkgs.coreutils ];
        text = builtins.readFile (src + "/osc-copy.sh");
        meta = {
          description = "Copy text to the clipboard via wl-copy, tmux or OSC 52, also from shells without a tty";
          mainProgram = "osc-copy";
        };
      };
      # The package's own build already runs shellcheck on osc-copy.
      checks.osc-copy =
        pkgs.runCommand "osc-copy-tests"
          {
            nativeBuildInputs = [
              pkgs.python3
              pkgs.shellcheck
            ];
          }
          ''
            shellcheck ${src + "/test-osc-copy.sh"}
            bash ${src + "/test-osc-copy.sh"} ${pkgs.lib.getExe self'.packages.osc-copy}
            touch $out
          '';
    };

  # osc-copy on PATH, for every machine: consumers add it to
  # home-manager.sharedModules.
  flake.homeModules.osc-copy =
    { pkgs, ... }:
    {
      key = "swan-lake-common.modules.home.osc-copy";
      home.packages = [ commonSelf.packages.${pkgs.stdenv.hostPlatform.system}.osc-copy ];
    };
}
