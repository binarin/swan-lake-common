# runbook

`runbook-mode` runs a procedure written as an Org file step by step, and
writes what happened back into the file. The file holds both the procedure
and its state, so a human in Emacs and an agent reading the file see the
same thing.

- `runbook.el`: the minor mode, step resolution, preview, results and logs.
- `runbook-ghostel.el`: the default runner, a fresh interactive
  [ghostel](https://github.com/dakra/ghostel) terminal per run.
- `examples/demo.org`: a four-step demo.
- `test/`: ERT suites, run by `nix build .#checks.x86_64-linux.runbook`.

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
| preview | `RET` | run it (re-checks the file first) |
| preview | `e` | jump to the block at point, or to the `<<ref>>` at point |
| preview | `q` | cancel |
| start of a step heading | `n` / `p` | next / previous unfinished step (speed keys) |
| finished terminal | `q` | close it |

`M-x runbook-pace` folds the file back to its pace: headings shown, the
current step open, done steps folded with a summary on the heading.

## File format

```org
#+TODO: TODO RUN FAIL | DONE SKIP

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

- A **step** is a heading with one of the keywords `TODO RUN FAIL DONE
  SKIP` and a unique `:ID:`. It holds one or more src blocks, its commands
  in order, in `sh`, `bash`, `zsh` or `shell` (the latter runs
  `shell-file-name`). Steps run in document order: a step in `FAIL` or
  `RUN` blocks every later step until it is re-run, fixed by hand or set
  to `SKIP`. The mode sets these keywords itself; the `#+TODO` line keeps
  them for other tools.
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
to `RUN` and bumps `:ATTEMPTS:` (once per run, whatever it covers). When
it ends:

- every block that ran gets its own `#+RESULTS:`: the last 20 lines of its
  output (`runbook-results-lines`), or a note for a sensitive block; a
  whole-step run removes the results of blocks it did not reach;
- with several blocks, `:BLOCKS:` holds each block's latest state, `DONE`,
  `FAIL` or `TODO`, keyed by a short hash of what the block runs: its
  command after noweb expansion, its language (which picks the shell) and
  its errexit line (`3f2a1b9c=DONE 9d0e11aa=FAIL`). A block edited since
  its last run, a new one, or one a whole-step run did not reach reads as
  `TODO`; reordered blocks keep their states; states of blocks no longer
  in the step are dropped at the next write. Identical blocks share a
  state. The preview shows each block's hash and latest state;
- the keyword becomes `FAIL` if the run failed or any block's latest state
  is `FAIL`, `DONE` once every block's latest state is `DONE`, and `TODO`
  otherwise. So a step can be finished block by block: running only its
  second block leaves it `TODO` until the others are done too. The
  keyword is recomputed only when a run ends, so editing a block of a
  `DONE` step leaves it `DONE` until its next run;
- `:EXIT:` holds the exit status of the last block that ran (128+N for a
  signal); `:VERDICT:` `pass` or `fail: ...` (`block N: ...` with several
  blocks) when a block that ran has `:expect`;
- the full raw output of the run goes to `FILE.d/<id>.log` next to the
  file (for `deploy.org`, `deploy.d/`), one section per block with its
  shell, exit, verdict and command; the previous attempt's log is kept as
  `<id>.N.log`. A run of sensitive blocks only writes no log.

The terminal opens in a side window and takes input (PIN prompts, `read`).
It closes when every block of the run passed and stays open otherwise.
Between blocks the terminal waits for Emacs to judge the block that ended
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

Run the steps with `C-c C-c` and `RET`: the first reads a passphrase in the
terminal, the second passes its `:expect`. The third has three blocks: run
it from its heading and it stops at the second block; fix it as its text
says and run it again. The fourth fails its `:expect`; edit it as its text
says and run it again: `:ATTEMPTS:` becomes 2 and
`/tmp/demo.d/wait-ready.1.log` keeps the first attempt. Opening the
file over TRAMP (`/ssh:HOST:/tmp/demo.org`) still runs the blocks on the
Emacs host; the second step prints which host that is.
