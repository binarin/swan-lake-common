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
    ];
  };
  turnCompilationWarningToError = true;
}
