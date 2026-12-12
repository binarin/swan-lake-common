# runbook

`runbook-mode` runs a procedure written as an Org file step by step, and
writes what happened back into the file. The file holds both the procedure
and its state, so a human in Emacs and an agent reading the file see the
same thing.

- `runbook.el`: the minor mode, step resolution, preview, results and logs.
- `runbook-ghostel.el`: the default runner, a fresh interactive
  [ghostel](https://github.com/dakra/ghostel) terminal per run.
- `examples/demo.org`: a four-step demo.
- `test/`: ERT suites, run by `nix build .#legacyPackages.x86_64-linux.tests.runbook`.

## Turning it on

It is never on for every Org file. A runbook asks for it in its first line:

```org
# -*- mode: org; mode: runbook -*-
```

or `M-x runbook-mode` turns it on in the current buffer. The Emacs
configuration (`modules/binarin/emacs`) installs the package and autoloads
the mode (`user-lisp/b-runbook.el`).

## Keys

| Where | Key | Does |
|---|---|---|
| on a step's src block | `C-c C-c` | preview running only that block |
| on a step's heading | `C-c C-c` | preview running all its blocks in order |
| on a step's block or heading | `C-u C-c C-c` | the same, out of order: ahead of unfinished earlier steps |
| preview | `RET` | run it (re-checks the file first) |
| in the step, while its preview shows on another frame | `RET` | run it, as `RET` in the preview does |
| preview, on `<<ref>>` in the details | `RET` / `e` | jump to that block |
| preview | `e` | jump to the block at point |
| preview | `TAB` / `S-TAB` | show or hide the details at point / all details |
| preview | `q` | cancel, back to the runbook |
| start of a step heading | `n` / `p` | next / previous unfinished step (speed keys) |
| finished terminal | `n` | close it, back to the runbook, on to the next unfinished step |
| finished terminal | `q` | close it, back to the runbook |

Preview and terminal share one buffer, `*runbook*`, in one window. It is
shown with `display-buffer` and `runbook-display-action` as its ordinary
action, so an entry for `*runbook*` in `display-buffer-alist` wins; the
default reuses a window already showing `*runbook*` on any visible frame,
else pops up a window. The owner's configuration (`b-runbook.el`) sends it
where `*compilation*` goes: the dedicated output frame.

Focus depends on where the preview lands. On the runbook's own frame its
window is selected, so `RET`, `e`, `TAB` and `q` reach it; `q` closes it and
goes back to the runbook. On another frame (such as the output frame) the
focus stays in the runbook, where `RET` (anywhere in the previewed step,
while the preview is visible; elsewhere `RET` stays Org's) runs it too.
Either way the terminal gets the input focus when the run starts, on
whatever frame it is. When the run ends nothing moves; `n` or `q` in the
terminal close it and give the focus back to the runbook's window and frame.

The preview shows what runs and where, and little else:

```
check-host — Check where commands run    attempt 2
on myhost:/tmp/
  ▸ details

    printf 'running on %s in %s\n' "$(uname -n)" "$PWD"
  ▸ details
```

Long lines wrap in the preview, as in the terminal, with a wrapped command
line continuing under its own text. With several blocks each command has a
`block N` line above it. Defaults
are not shown (errexit on, not sensitive, the ghostel runner, the shell
of the block's language); a block that differs gets one line such as
`⚠ errexit off · sensitive` under its command. Reasons the run is refused,
such as an unfinished earlier step that blocks it, are always shown
(`✗ blocked by step ...`, one line each); a preview made with `C-u C-c C-c`
says `⚠ OUT OF ORDER: runs before unfinished ...` instead, and `RET` runs
it. A status set by hand shows as a `status DONE (by hand; ...)` line.
The rest is folded under `▸ details`: for the step, where the directory
came from and the runner; for each block, its
`:expect`, its latest state and hash, its shell and errexit line, and
`expanded from <<name>> (heading, line N)` for its references. A run puts
its terminal where the preview was;
a new preview or run replaces an old terminal (its output is in
`#+RESULTS:` and the log). While a step runs, `C-c C-c` is refused.

Nothing moves on its own. When a run ends the terminal stays open with a
footer such as `DONE · exit 0 · expect pass  —  n: next step, q: close`;
the step's keyword, properties, results and heading summary update, but
point and folding in the runbook stay as they are. A done step folds when
you leave it: `n` (in the terminal, which also closes it, or at its
heading), or running another step. Opening a runbook folds it to its pace once: headings shown, the
current step open; `M-x runbook-pace` does that again.

## File format

```org
#+TODO: TODO NEXT FAIL AGNT | DONE CNCL

* Phase heading (no keyword: not a step)
** TODO Imperative step title
:PROPERTIES:
:ID: stable-step-id
:END:
Why this step exists.
#+begin_src bash :expect contains "ok" lines ">=1"
some-command --flag
#+end_src
```

- A **step** is a heading with a status keyword and a unique `:ID:`. The
  keywords are those of the Emacs configuration: `TODO` not started,
  `NEXT` the current step (running, or some of its blocks done), `FAIL`
  failed, `AGNT` waiting on the agent at a review point (reserved for
  review points), `DONE` done, `CNCL` skipped. A step holds one or more
  src blocks, its commands in order, in `sh`, `bash`, `zsh` or `shell`
  (the latter runs `shell-file-name`). Steps run in document order: every
  earlier step not `DONE` or `CNCL` (so `TODO`, `NEXT`, `FAIL`, `AGNT`)
  blocks a step until it is run, fixed by hand or set to `CNCL`; headings
  without a keyword (phases) don't block. `C-u C-c C-c` runs a step out of
  order on purpose. The mode sets these keywords itself; the `#+TODO` line
  keeps them for other tools.
- **Set by hand**: changing a step's keyword in Emacs (`C-c C-t`, `S-<right>`,
  speed keys: anything through `org-todo`) records `:SET_BY: hand` and
  `:SET_AT:` with a timestamp; the next run clears both. The heading
  summary and the preview then say e.g. `DONE (by hand; last run failed,
  exit 1)` when the last run disagrees. Edits to the file outside Emacs
  (an agent's) and typing over the keyword are not recorded.
- **`:new:`**: the agent tags steps it adds late `:new:`; the runner drops
  the tag when the step first runs. The configuration gives the tag a
  face (`b-org.el`); runbook-mode falls back to `warning`.
- **Errexit**: each block runs in its own shell with `set -euo pipefail`
  (bash, zsh, ksh) or `set -eu` (other shells, such as `sh`) before it, so
  it stops at its first failing command or unset variable. `:errexit no`
  on a block turns that off; the preview shows which applies.
- **Noweb**: `<<name>>` references to named blocks are always expanded,
  whatever `:noweb` says; the preview shows the expanded command.
- **Where**: always the Emacs host, never the host of the file (a file
  opened over TRAMP still runs its blocks locally). The directory is the
  runbook's own directory, or the home directory when the file is remote.
- **`:expect`**: checks the output (without terminal escapes) must pass, all
  of them. A bare string means `contains`. Arguments are Lisp strings, so
  a regexp backslash is written twice.
  - `contains "text"`, `not_contains "text"`
  - `regex "^v[0-9]+"` (an Emacs regexp)
  - `lines 3`, `lines ">=1"` (non-empty lines; `=`, `<`, `<=`, `>`, `>=`)
- **`:sensitive t`**: the output is never stored, neither in the file nor
  in a log; only the exit code and the expect verdict are.
- Header arguments may also come from `:header-args:` properties.

A run covers all blocks of a step, or one of them. All blocks run in one
terminal, in order, and the run stops at the first block that fails: one
that exits non-zero, or whose `:expect` does not hold. A run sets the step
to `NEXT` and bumps `:ATTEMPTS:` (once per run, whatever it covers). When
it ends:

- every block that ran gets its own `#+RESULTS:`: the last 20 lines of its
  output (`runbook-results-lines`), or a note for a sensitive block; a
  whole-step run removes the results of blocks it did not reach;
- `:BLOCKS:` holds each block's latest state, `DONE`,
  `FAIL` or `TODO`, keyed by a short hash of what the block runs: its
  command after noweb expansion, its language (which picks the shell) and
  its errexit line (`3f2a1b9c=DONE 9d0e11aa=FAIL`). A block edited since
  its last run, a new one, or one a whole-step run did not reach reads as
  `TODO`; reordered blocks keep their states; states of blocks no longer
  in the step are dropped at the next write. Identical blocks share a
  state. A one-block step without `:BLOCKS:` (run before it was kept for
  one block) takes its block's state from its keyword. The preview shows
  each block's hash and latest state;
- the keyword becomes `FAIL` if the run failed or any block's latest state
  is `FAIL`, `DONE` once every block's latest state is `DONE`, `NEXT` when
  some are, and `TODO` otherwise. So a step can be finished block by
  block: running only its second block leaves it `NEXT` until the others
  are done too. The
  keyword is recomputed only when a run ends, so editing a block of a
  `DONE` step leaves it `DONE` until its next run;
- `:EXIT:` holds the exit status of the last block that ran (128+N for a
  signal); `:VERDICT:` `pass` or `fail: ...` (`block N: ...` with several
  blocks) when a block that ran has `:expect`;
- the full output of the run, without terminal escapes, goes to
  `FILE.d/<id>.log` next to the
  file (for `deploy.org`, `deploy.d/`), one section per block with its
  shell, exit, verdict and command; the previous attempt's log is kept as
  `<id>.N.log`. A run of sensitive blocks only writes no log.

The terminal takes input (PIN prompts, `read`). The run gets `NO_COLOR=1`
and `CLICOLOR=0`, so tools that honour them print no colours; `TERM` stays
the terminal's, which interactive prompts need. Between blocks the terminal waits for Emacs to judge the block that ended
and type a go or stop token, which the terminal does not echo.

The buffer follows its file (`auto-revert-mode`, remote files too), reverts
before every write a run makes and saves right after. Plain Babel
evaluation is off in a runbook, so nothing runs where the file lives.

`:where`, `:dir`, `:var` and `:runner` other than `ghostel` are refused for
now.

## Demo

Runs write into the file and next to it, so work on a copy:

```sh
cp tools/runbook/examples/demo.org /tmp/demo.org
emacsclient -n /tmp/demo.org
```

Run the steps with `C-c C-c` and `RET`, and go on with `n` in the terminal
once a run has ended: the first reads a passphrase in the terminal, the
second passes its `:expect` (its preview shows the command with
`<<report-host>>` expanded, and a dim line saying where that came from). The third has three blocks: run
it from its heading and it stops at the second block; fix it as its text
says and run it again. The fourth fails its `:expect`; edit it as its text
says and run it again: `:ATTEMPTS:` becomes 2 and
`/tmp/demo.d/wait-ready.1.log` keeps the first attempt. Opening the
file over TRAMP (`/ssh:HOST:/tmp/demo.org`) still runs the blocks on the
Emacs host; the second step prints which host that is.
