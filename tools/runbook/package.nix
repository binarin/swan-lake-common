# runbook-mode and the Lisp of the runbook command, for any Emacs package set.
# The ghostel runner, the only part that needs ghostel, is
# ghostel-package.nix.
{
  lib,
  trivialBuild,
}:
trivialBuild {
  pname = "runbook";
  version = "0.1.0";
  src = lib.fileset.toSource {
    root = ./.;
    fileset = lib.fileset.unions [
      ./runbook.el
      ./runbook-library.el
      ./runbook-matrix.el
      ./runbook-cli.el
      ./runbook-check.el
      ./test/runbook-tests.el
      ./test/runbook-matrix-tests.el
      ./test/runbook-cli-tests.el
      ./test/runbook-check-tests.el
      # runbook-check-tests.el checks every example.
      ./examples
    ];
  };
  turnCompilationWarningToError = true;

  # The in-process suites, against the compiled files, with a fake runner.
  # runbook-ghostel-tests.el runs real terminals: tests.runbook.
  doCheck = true;
  checkPhase = ''
    runHook preCheck
    HOME="$TMPDIR" emacs --batch -Q -L . -L test \
      -l test/runbook-tests.el \
      -l test/runbook-matrix-tests.el \
      -l test/runbook-cli-tests.el \
      -l test/runbook-check-tests.el \
      -f ert-run-tests-batch-and-exit
    runHook postCheck
  '';
}
