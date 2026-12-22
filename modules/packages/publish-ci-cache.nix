{ lib, ... }:
{
  perSystem =
    { config, pkgs, ... }:
    let
      audit = pkgs.writers.writePython3Bin "publish-ci-cache-audit" {
        flakeIgnore = [ "E501" ];
      } (builtins.readFile ../../tools/publish-ci-cache/git_crypt_audit.py);

      # A repository tree: secret.bin is a git-crypt file, ciphertext unless
      # plain.
      tree =
        name: plain:
        pkgs.runCommand name { } ''
          mkdir $out
          printf '{ outputs = _: { }; }\n' > $out/flake.nix
          printf 'secret.bin filter=git-crypt diff=git-crypt\n' > $out/.gitattributes
          ${
            if plain then
              "printf 'plaintext\\n' > $out/secret.bin"
            else
              "printf '\\000GITCRYPT\\000abcdefghijklrest' > $out/secret.bin"
          }
          printf 'notes\n' > $out/README
        '';
      locked = tree "audit-locked-tree" false;
      unlocked = tree "audit-unlocked-tree" true;
      plainOutput = pkgs.runCommand "audit-plain-output" { } ''
        mkdir -p $out/share
        printf 'built\n' > $out/share/file
      '';
      sealedFile = pkgs.runCommand "audit-sealed-file" { } ''
        printf '\000GITCRYPT\000abcdefghijklrest' > $out
      '';
      sealedOutput = pkgs.runCommand "audit-sealed-output" { } ''
        mkdir -p $out/etc
        ln -s ${sealedFile} $out/etc/secret
      '';
    in
    {
      packages.publish-ci-cache = pkgs.writeShellApplication {
        name = "publish-ci-cache";
        runtimeInputs = [
          audit
          pkgs.curl
          pkgs.git
          pkgs.jq
        ];
        text = builtins.readFile ../../tools/publish-ci-cache/publish.sh;
      };

      tests.publish-ci-cache-warm =
        pkgs.runCommand "publish-ci-cache-warm-test"
          {
            nativeBuildInputs = [
              pkgs.bash
              pkgs.coreutils
              pkgs.findutils
              pkgs.git
              pkgs.gnugrep
              pkgs.gnused
              pkgs.shellcheck
            ];
          }
          ''
            export HOME=$TMPDIR
            shellcheck ${../../tools/publish-ci-cache/test-warm.sh}
            bash ${../../tools/publish-ci-cache/test-warm.sh} ${lib.getExe config.packages.publish-ci-cache} ${locked}
            touch $out
          '';

      # The audit's refusals, on fixture trees; nix-store is a stand-in that
      # answers --requisites from $REQUISITES/<name>.
      tests.publish-ci-cache-audit =
        pkgs.runCommand "publish-ci-cache-audit-test"
          {
            nativeBuildInputs = [
              audit
              pkgs.git
            ];
          }
          ''
            set -euo pipefail
            export HOME=$TMPDIR
            refuses() { if "$@" 2> err; then echo "accepted: $*" >&2; exit 1; fi; cat err; }

            mkdir bin requisites
            cat > bin/nix-store <<'EOF'
            #!${pkgs.runtimeShell}
            cat "$REQUISITES/$(basename "''${@: -1}")"
            EOF
            chmod +x bin/nix-store
            export PATH=$PWD/bin:$PATH REQUISITES=$PWD/requisites

            cp -r ${locked} repo && chmod -R u+w repo && cd repo
            git init -q && git add -A
            git -c user.name=t -c user.email=t@t commit -qm fixture
            [ "$(publish-ci-cache-audit count)" = 1 ]

            publish-ci-cache-audit checkout
            GIT_CRYPT_KEY=x refuses publish-ci-cache-audit checkout
            mkdir .git/git-crypt && refuses publish-ci-cache-audit checkout && rmdir .git/git-crypt
            git config filter.git-crypt.smudge true
            refuses publish-ci-cache-audit checkout
            git config --unset filter.git-crypt.smudge
            cp ${unlocked}/secret.bin secret.bin && refuses publish-ci-cache-audit checkout
            cp ${locked}/secret.bin secret.bin && chmod u+w secret.bin

            publish-ci-cache-audit source ${locked}
            refuses publish-ci-cache-audit source ${unlocked}
            refuses publish-ci-cache-audit source ${plainOutput}

            printf '%s\n' ${plainOutput} > $REQUISITES/$(basename ${plainOutput})
            printf '%s\n' ${sealedOutput} ${sealedFile} > $REQUISITES/$(basename ${sealedOutput})
            printf '%s\n' ${plainOutput} ${locked} > $REQUISITES/$(basename ${locked})
            kept=$(printf '%s\n' ${plainOutput} ${sealedOutput} | publish-ci-cache-audit closure)
            [ "$kept" = ${plainOutput} ]
            printf '%s\n' ${plainOutput} ${locked} | refuses publish-ci-cache-audit closure
            touch $out
          '';
    };
}
