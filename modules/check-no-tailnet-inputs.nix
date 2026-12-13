# Every input in flake.lock must be fetchable without the tailnet, because
# consumers shared with people outside it lock common's nested inputs too. CI
# runs `nix run .#check-no-tailnet-inputs -- flake.lock`
# (.forgejo/workflows/check.yaml and pr.yaml, job no-tailnet-inputs).
{ ... }:
{
  perSystem =
    { pkgs, self', ... }:
    {
      packages.check-no-tailnet-inputs = pkgs.writeShellApplication {
        name = "check-no-tailnet-inputs";
        runtimeInputs = [ pkgs.jq ];
        text = ''
          if [ $# -ne 1 ]; then
            echo "usage: check-no-tailnet-inputs <flake.lock>" >&2
            exit 2
          fi
          # Every string attribute of a node's locked and original reference:
          # url for git and tarball inputs, host and owner for github-like ones.
          bad=$(jq -r '
            .nodes | to_entries[] | .key as $node
            | ("locked", "original") as $ref
            | (.value[$ref] // {}) | to_entries[]
            | select((.value | type) == "string" and (.value | contains("ts.net")))
            | "\($node): \($ref).\(.key) = \(.value)"
          ' "$1")
          if [ -n "$bad" ]; then
            echo "$1 has inputs on a tailnet (ts.net) URL, which only the tailnet can fetch:" >&2
            printf '%s\n' "$bad" >&2
            exit 1
          fi
          echo "$1: $(jq '.nodes | length' "$1") nodes, none on a tailnet (ts.net) URL"
        '';
      };

      tests.check-no-tailnet-inputs =
        let
          lockWith = zwanenzangRef: {
            version = 7;
            root = "root";
            nodes = {
              root.inputs = {
                nixpkgs = "nixpkgs";
                zwanenzang = "zwanenzang";
              };
              nixpkgs = {
                locked = {
                  type = "github";
                  owner = "NixOS";
                  repo = "nixpkgs";
                  rev = "0000000000000000000000000000000000000000";
                };
                original = {
                  type = "github";
                  owner = "NixOS";
                  repo = "nixpkgs";
                };
              };
              zwanenzang = zwanenzangRef;
            };
          };
          githubRef = {
            locked = {
              type = "github";
              owner = "example";
              repo = "zwanenzang";
              rev = "1111111111111111111111111111111111111111";
            };
            original = {
              type = "github";
              owner = "example";
              repo = "zwanenzang";
            };
          };
          tailnetUrl = "https://forge.example.ts.net/example/zwanenzang";
          tailnetRef = {
            locked = {
              type = "git";
              url = tailnetUrl;
              rev = "1111111111111111111111111111111111111111";
            };
            original = {
              type = "git";
              url = tailnetUrl;
            };
          };
          originalOnlyRef = githubRef // {
            original = tailnetRef.original;
          };
          toFile = name: lock: pkgs.writeText "${name}.lock" (builtins.toJSON lock);
        in
        pkgs.runCommand "check-no-tailnet-inputs-test"
          {
            nativeBuildInputs = [ self'.packages.check-no-tailnet-inputs ];
          }
          ''
            check-no-tailnet-inputs ${toFile "github" (lockWith githubRef)}

            expect_rejected() {
              if check-no-tailnet-inputs "$1" 2>err; then
                echo "accepted $1" >&2
                exit 1
              fi
              cat err
              grep -qF "zwanenzang: $2.url = ${tailnetUrl}" err
              if grep -q '^nixpkgs:' err; then
                echo "flagged nixpkgs" >&2
                exit 1
              fi
            }
            expect_rejected ${toFile "tailnet" (lockWith tailnetRef)} locked
            expect_rejected ${toFile "tailnet" (lockWith tailnetRef)} original
            expect_rejected ${toFile "original-only" (lockWith originalOnlyRef)} original
            if grep -q ': locked\.' err; then echo "flagged a github locked reference" >&2; exit 1; fi

            if check-no-tailnet-inputs; then echo "accepted no lock file" >&2; exit 1; fi
            touch $out
          '';
    };
}
