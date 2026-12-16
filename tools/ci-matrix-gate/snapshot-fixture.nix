{
  inputs.common.url = "@common@";
  inputs.stack.url = "@stack@";
  inputs.stack.inputs.leaf.inputs.back.follows = "stack";
  inputs.nested.follows = "stack/leaf";
  outputs =
    {
      self,
      common,
      stack,
      nested,
    }:
    let
      system = "x86_64-linux";
      pkgs = common.inputs.nixpkgs.legacyPackages.${system};
      fixture = builtins.pathExists ./demo.jwe;
      ifd = pkgs.writeText "matrix-gate-frozen-ifd" "true";
      value =
        "${stack.value}/${nested.value}"
        + (if fixture && import ifd then "/" + builtins.readFile ./demo.jwe else "");
    in
    {
      ciMatrix.${system} = {
        package-frozen = pkgs.runCommand "matrix-gate-frozen" { inherit value; } ''
          echo "$value" > "$out"
        '';
      }
      // common.inputs.nixpkgs.lib.optionalAttrs fixture {
        nixos-config-leak = pkgs.runCommand "matrix-gate-frozen-leak" { } ''
          mkdir -p "$out"
          echo '${self}' > "$out/source-path"
        '';
      };
      ciMatrixGateView.${system} = {
        sourcePath = toString self.outPath;
        dirtyRev = self.dirtyRev or null;
        matrix = self.ciMatrix.${system};
      };
      ciMatrixLabels.${system} = [
        {
          name = "package-frozen";
          label = "fixture:package-frozen";
        }
      ]
      ++ common.inputs.nixpkgs.lib.optional fixture {
        name = "nixos-config-leak";
        label = "fixture:nixos-config-leak";
      };
      apps.${system}.check-no-flake-source-leak = common.apps.${system}.check-no-flake-source-leak;
    };
}
