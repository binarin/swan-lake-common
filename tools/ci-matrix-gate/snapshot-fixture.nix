{
  inputs.common.url = "@common@";
  inputs.stack.url = "@stack@";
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
      value = "${stack.value}/${nested.value}";
    in
    {
      ciMatrix.${system}.package-frozen = pkgs.runCommand "matrix-gate-frozen" { inherit value; } ''
        echo "$value" > "$out"
      '';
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
      ];
      apps.${system}.check-no-flake-source-leak = common.apps.${system}.check-no-flake-source-leak;
    };
}
