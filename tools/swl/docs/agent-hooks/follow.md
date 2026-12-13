# Following status and ls

## `swl status [<workspace>|<consumer>#<MR>] --follow`, `swl ls --follow`

They read again every `--interval` seconds (default 10, at least 1) what
`swl status` (or `swl ls`) reads, and show what changed as CI, a mirror
and the forge move. Read-only: they act on nothing, take no land or bump
lock and write nothing, so agents may run them, also while the owner's
lander (`swl land`) runs. `--no-fetch` reads as without `--follow`, but under
`ls --no-fetch` a row `unknown` only as the forge is not read waits for
anyone (rerun without it), not nobody. `ls --local` does not follow.

- On a terminal: the status tree (for `ls`, its listing) redrawn in
  place, a log of the changes below it, until Ctrl-C or `--timeout`
  seconds. `--until-settled` stops it once nothing can move on its own:
  no row waits for `nobody` (an `unknown` row counts as waiting for
  nobody, as `status` shows it).
- Without a terminal (a pipe, an agent's shell): `--until-settled` is
  implied, with a deadline of 3600 seconds unless `--timeout`. A line per
  row at the start, then one per change of a row's stage or of whom it
  waits for, or a row new or gone; at the end the status (or listing) as
  last read.

```
swl status: swan-lake-common@lib: CI pending, waits: nobody, next: wait for CI
swl status: swan-lake-common@lib: CI green, waits: owner, next: merge swan-lake-common#1 (after 3m05s)
```

A look that fails is tried again at the next interval; three in a row,
or one still failing at the deadline, fail the run (exit 2). A first look
that fails is not tried again (exit 2). A followed workspace that is gone
(landed or removed) ends `status --follow` at once, exit 0, as
`swl land` takes it.

## Exit status

When it stops by itself (settled, or at the deadline), the most
actionable of all rows (for `ls`, every workspace's rows):
- 0: nothing waits (landed, or no MR needed), or the workspace is gone;
- 3: a row waits for the owner (over 4 and 5);
- 4: a row waits for anyone, you;
- 5: the deadline came while a row waited for nobody: rerun later;
- 2: an error.

Ctrl-C just stops. Without `--follow`, `status` and `ls` exit 0.

```
swl status SL-0123-foo --follow | cat    # waits for CI, then 0, 3 or 4
```
