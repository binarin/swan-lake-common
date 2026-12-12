# runbook-mode and its ghostel runner, for any Emacs package set that has
# ghostel.
{
  lib,
  trivialBuild,
  ghostel,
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
      ./runbook-ghostel.el
    ];
  };
  packageRequires = [ ghostel ];
  turnCompilationWarningToError = true;
}
