# runbook's ghostel runner, the default `runbook-run-function', for any Emacs
# package set that has ghostel. RUNBOOK is package.nix built in that set.
{
  lib,
  trivialBuild,
  ghostel,
  runbook,
}:
trivialBuild {
  pname = "runbook-ghostel";
  version = "0.1.0";
  src = lib.fileset.toSource {
    root = ./.;
    fileset = ./runbook-ghostel.el;
  };
  packageRequires = [
    ghostel
    runbook
  ];
  turnCompilationWarningToError = true;
}
