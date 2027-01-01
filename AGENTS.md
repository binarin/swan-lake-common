Before changing swan-lake-common, run `swl agent-hooks show-document overview`
and follow it; planning and ticket-only work does not need it. Never make
worktrees by hand, edit `flake.lock`, push to master, or merge.

For changes under modules/binarin/emacs, run `./scripts/test-emacs.sh`
(byte-compiles everything, warnings as errors; CI's byte-compile job) as
well as `nix build .#my-emacs-nox` (the ERT suites). Each catches what
the other misses.

For changes under modules/binarin/emacs/_niri-awareness, build
`.#legacyPackages.x86_64-linux.tests.emacs-niri-awareness` (unit tests),
and run its integration tests against a nested niri as docs/EMACS.org says.
