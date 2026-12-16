{
  inputs.common.url = "@common@";
  outputs =
    { self, common }:
    let
      system = "x86_64-linux";
      pkgs = common.inputs.nixpkgs.legacyPackages.${system};
      mk = name: pkgs.runCommand "matrix-gate-@nonce@-${name}";
      both =
        mk "both"
          {
            outputs = [
              "out"
              "dev"
            ];
          }
          ''
            mkdir -p "$out" "$dev"
          '';
      other = mk "other" { } ''
        mkdir -p "$out"
      '';
      selected = builtins.fromJSON (builtins.readFile ./entries.json);
      entries = {
        package-default = both;
        package-explicit = both.dev // {
          meta.outputsToInstall = [ "out" ];
        };
        package-meta = both // {
          meta.outputsToInstall = [ "dev" ];
        };
        package-multi = both // {
          meta.outputsToInstall = [
            "out"
            "dev"
          ];
        };
        package-cold = mk "cold" { } ''
          mkdir -p "$out"
        '';
        package-fixture = mk "fixture-bytes" { fixtureBytes = builtins.readFile ./demo.jwe; } ''
          mkdir -p "$out"
        '';
        package-ifd =
          if import (pkgs.writeText "matrix-gate-@nonce@-ifd" "true") then other else throw "IFD";
        package-forged = both // {
          out = both.out // {
            inherit (other) outPath;
          };
        };
        nixos-config-leak = mk "leak" { } ''
          mkdir -p "$out"
          echo '${self}' > "$out/source-path"
        '';
      };
    in
    {
      ciMatrixGateView.${system} = {
        sourcePath = toString self.outPath;
        dirtyRev = self.dirtyRev or null;
        matrix = self.ciMatrix.${system};
      };
      ciMatrix.${system} = builtins.listToAttrs (
        map (name: {
          inherit name;
          value = entries.${name};
        }) selected
      );
      ciMatrixLabels.${system} = map (name: {
        inherit name;
        label = "fixture:${name}";
      }) selected;
      apps.${system}.check-no-flake-source-leak =
        if builtins.pathExists ./checker-override then
          {
            type = "app";
            program = "${pkgs.coreutils}/bin/true";
          }
        else
          common.apps.${system}.check-no-flake-source-leak;
    };
}
