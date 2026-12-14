{ ... }:
{
  perSystem =
    {
      pkgs,
      lib,
      self',
      ...
    }:
    let
      # The Emacs that my-emacs-nox is made from, with the Org of its package
      # set, so the command reads a runbook with the Org the owner's Emacs
      # uses. Nothing else is on its load path: no ghostel, no configuration.
      emacsPackages = pkgs.emacsPackagesFor pkgs.bleeding.emacs-nox;
      runbookEmacs = emacsPackages.emacsWithPackages (epkgs: [
        epkgs.org
        (epkgs.callPackage ../tools/runbook/package.nix { })
      ]);
    in
    {
      # The runbook command, for agents on any host: `runbook status`,
      # `runbook preview` and `runbook review` (tools/runbook/runbook-cli.el).
      packages.runbook = pkgs.writeShellApplication {
        name = "runbook";
        text = ''
          exec ${runbookEmacs}/bin/emacs --batch -Q -l runbook-cli -f runbook-cli-batch -- "$@"
        '';
        meta.description = "Read a runbook's state and settle its review points, without Emacs";
      };

      # The ghostel suite of tools/runbook, against its sources, in the Emacs
      # the configuration uses (it carries ghostel and the packaged runbook,
      # whose build runs the in-process suites). It runs real terminals,
      # which needs a pty; requiring runbook-ghostel first keeps it from
      # being skipped. It loads runbook-tests.el for its helpers, so a
      # selector keeps those tests out. Then a smoke test of the runbook
      # command as packaged, on a copy of the review demo, and of
      # `runbook check` on the authoring checks demo.
      tests.runbook =
        pkgs.runCommand "runbook-tests"
          {
            nativeBuildInputs = [
              self'.packages.my-emacs-nox
              self'.packages.runbook
              pkgs.jq
            ];
          }
          ''
            export HOME="$TMPDIR"
            (
              cd ${../tools/runbook}
              emacs --batch -Q -L . -L test \
                --eval "(require 'runbook-ghostel)" \
                -l test/runbook-ghostel-tests.el \
                --eval '(ert-run-tests-batch-and-exit "^runbook-ghostel-test-")'
            )

            book="$TMPDIR/books/demo.org"
            mkdir -p "$TMPDIR/books"
            cp ${../tools/runbook/examples/sl-337-demo.org} "$book"
            chmod u+w "$book"

            # Authoring checks: errors exit 1, warnings alone 0.
            bad=${../tools/runbook/examples/sl-391-bad.org}
            status=0
            runbook check "$bad" >"$TMPDIR/check.txt" || status=$?
            [ "$status" = 1 ] || { echo "check of sl-391-bad.org exited $status, not 1" >&2; exit 1; }
            diff -u - <(cut -d: -f1-2 "$TMPDIR/check.txt") <<'EOF'
            check-dev block 1: error undeclared-variable
            check-home block 1: warning quoted-variable
            copy-build block 1: error placeholder
            copy-build: error duplicate-id
            render-config block 1: warning long-block
            write-config block 1: warning no-expect
            EOF
            status=0
            runbook check "$bad" --json >"$TMPDIR/check.json" || status=$?
            [ "$status" = 1 ] || { echo "check --json of sl-391-bad.org exited $status, not 1" >&2; exit 1; }
            jq -e '.errors == 3 and .warnings == 3 and [.findings[] | .id + " " + .code] == [
                "check-dev undeclared-variable", "check-home quoted-variable",
                "copy-build placeholder", "copy-build duplicate-id",
                "render-config long-block", "write-config no-expect"]' "$TMPDIR/check.json" >/dev/null
            runbook check "$book" --json | jq -e '.errors == 0' >/dev/null

            runbook status "$book" | grep -qxF "$book: 0/8 done, next: phrase"
            runbook status "$book" --json |
              jq -e '.counts.total == 8 and .next == ["phrase"] and .problems == []' >/dev/null
            runbook preview "$book" | jq -e '.id == "phrase" and .input.sensitive' >/dev/null
            runbook preview "$book" primary-inspect@primary |
              jq -e '.review == "agent" and .row == "primary" and (.blocks[0].command | test("inspected"))' >/dev/null

            # Refusals write nothing and exit 1; usage errors exit 2.
            cp "$book" "$TMPDIR/before.org"
            status=0
            runbook review "$book" primary-inspect@primary --accept 2>/dev/null || status=$?
            [ "$status" = 1 ] || { echo "review of a TODO step exited $status, not 1" >&2; exit 1; }
            cmp "$book" "$TMPDIR/before.org"
            status=0
            runbook review "$book" primary-inspect@primary 2>/dev/null || status=$?
            [ "$status" = 2 ] || { echo "review without a verdict exited $status, not 2" >&2; exit 1; }

            # A review point that passed, settled by the agent.
            sed -i '0,/^\*\*\* TODO Inspect$/s//*** AGNT Inspect/' "$book"
            [ "$(runbook review "$book" primary-inspect@primary --accept)" = "primary-inspect@primary: AGNT -> DONE" ]
            grep -qx ':REVIEWED_BY: agent' "$book"
            runbook status "$book" --json |
              jq -e '[.steps[1].rows[0].steps[] | .status] == ["TODO", "DONE", "TODO"]' >/dev/null
            [ -z "$(find "$TMPDIR/books" -name '*.tmp')" ]
            touch "$out"
          '';
    };
}
