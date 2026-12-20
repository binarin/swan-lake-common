Before changing swan-lake-common, run `swl agent-hooks show-document overview`
and follow it; planning and ticket-only work does not need it. Never make
worktrees by hand, edit `flake.lock`, push master or `swan-lake-current`, or
land, merge or promote.

For changes under modules/binarin/emacs, run `./scripts/test-emacs.sh`
(byte-compiles everything, warnings as errors; CI's byte-compile job) as
well as `nix build .#my-emacs-nox` (the ERT suites). Each catches what
the other misses.
