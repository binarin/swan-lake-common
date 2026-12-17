{
  perSystem =
    { pkgs, ... }:
    {
      packages.publish-ci-cache = pkgs.writeShellApplication {
        name = "publish-ci-cache";
        runtimeInputs = [
          pkgs.curl
          pkgs.jq
        ];
        text = builtins.readFile ../../tools/publish-ci-cache/publish.sh;
      };
    };
}
