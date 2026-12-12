{ ... }:
{
  perSystem =
    { pkgs, self', ... }:
    {
      # The ERT suites of tools/runbook, against its sources, in the Emacs
      # the configuration uses (it carries ghostel and the packaged runbook).
      # The ghostel suite runs real terminals, which needs a pty; requiring
      # runbook-ghostel first keeps it from being skipped.
      tests.runbook =
        pkgs.runCommand "runbook-tests"
          {
            nativeBuildInputs = [ self'.packages.my-emacs-nox ];
          }
          ''
            export HOME="$TMPDIR"
            cd ${../tools/runbook}
            emacs --batch -Q -L . -L test \
              --eval "(require 'runbook-ghostel)" \
              -l test/runbook-tests.el \
              -l test/runbook-matrix-tests.el \
              -l test/runbook-ghostel-tests.el \
              -f ert-run-tests-batch-and-exit
            touch "$out"
          '';
    };
}
