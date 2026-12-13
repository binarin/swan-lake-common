{ self, ... }:
let
  commonSelf = self;
in
{
  perSystem =
    { pkgs, ... }:
    let
      src = ../tools/osc-copy;
    in
    {
      # wl-copy and tmux are deliberately not runtime inputs: osc-copy uses
      # them only when the machine has them on PATH. test-osc-copy.sh runs
      # after the default check phase's shellcheck of osc-copy.
      packages.osc-copy = pkgs.writeShellApplication {
        name = "osc-copy";
        runtimeInputs = [ pkgs.coreutils ];
        text = builtins.readFile (src + "/osc-copy.sh");
        derivationArgs = {
          nativeBuildInputs = [ pkgs.python3 ];
          postCheck = ''
            bash ${src + "/test-osc-copy.sh"} "$target"
          '';
        };
        meta = {
          description = "Copy text to the clipboard via wl-copy, tmux or OSC 52, also from shells without a tty";
          mainProgram = "osc-copy";
        };
      };
      # Lints the test script, which the package build runs.
      tests.osc-copy =
        pkgs.runCommand "osc-copy-tests"
          {
            nativeBuildInputs = [ pkgs.shellcheck ];
          }
          ''
            shellcheck ${src + "/test-osc-copy.sh"}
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
