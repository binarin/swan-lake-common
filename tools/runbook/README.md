# runbook

`runbook-mode` runs a procedure written as an Org file step by step, and
writes what happened back into the file. The file holds both the procedure
and its state, so a human in Emacs and an agent reading the file see the
same thing.

- `runbook.el`: the minor mode, step resolution, preview, results and logs.
- `runbook-ghostel.el`: the default runner, a fresh interactive
  [ghostel](https://github.com/dakra/ghostel) terminal per run, on the
  Emacs host or over TRAMP on another.
- `runbook-library.el`: data-only calls and same-file noweb expansion.
- `runbook-matrix.el`: row and step discovery, the status grid and its links.
- `runbook-cli.el`: the `runbook` command (`status`, `preview`, `review`,
  `check`), for agents on any host, in `emacs --batch`.
- `runbook-check.el`: `runbook check`, the authoring checks.
- `package.nix`: the Emacs package of all but the runner;
  `ghostel-package.nix`: the ghostel runner, which alone needs ghostel.
  The `runbook` command is `packages.runbook` (`modules/runbook.nix`).
- `examples/sl-337-demo.org`: a review point and the `runbook` command.
- `examples/sl-391-bad.org`: a badly written runbook, for `runbook check`.
- `examples/sl-336-demo.org`: a four-key matrix; no hardware needed.
- `examples/demo.org`: a four-step demo.
- `examples/sl-335-demo.org`: variables, `:extract`, an input step, a
  manual step and a step on another host.
- `test/`: ERT suites. The package build runs `runbook-tests.el`,
  `runbook-matrix-tests.el`, `runbook-cli-tests.el` and
  `runbook-check-tests.el`;
  `runbook-ghostel-tests.el`, which runs real terminals, and a smoke test of
  the `runbook` command are `nix build .#legacyPackages.x86_64-linux.tests.runbook`.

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
| on a step's src block or `#+CALL` line | `C-c C-c` | preview running only that block |
| on a step's heading | `C-c C-c` | preview running all its blocks in order |
| on a step's block or heading | `C-u C-c C-c` | the same, out of order: ahead of unfinished earlier steps |
| preview | `RET` | run it (re-checks the file first); for a manual step, copy its commands |
| on an input step's heading | `C-c C-c` | ask for its value, fill its slot, mark it `DONE` |
| on a checkbox of a manual step without blocks | `C-c C-c` | tick it; the last one marks the step `DONE` |
| on an item of a list of values `:extract` found | `C-c C-c` | pick it (or, when picked, drop it) |
| `*runbook result*` | `C-c C-c` / `C-c C-k` | finish a manual step as done / as failed |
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

With variables, a `:where` and `:extract` it shows those too:

```
check-pin — Check the key has a PIN    attempt 1
on myhost:/home/me/ ← :WHERE: ~/ on "Find the key"
dev = /dev/hidraw3 ← :VAR-dev: on "Find the key", set by find-key
pin = •••• ← :VAR-pin+sensitive: on "Find the key", set by type-pin
  ▸ details

    fido2-token -I "$dev"
    → model into :VAR-model: on "Find the key"
  ▸ details
```

Long lines wrap in the preview, as in the terminal, with a wrapped command
line continuing under its own text. With several blocks each command has a
`block N` line above it. Defaults
are not shown (errexit on, not sensitive, the ghostel runner, the shell
of the block's language, the default place); a block that differs gets
one line such as `⚠ errexit off · sensitive` under its command, and
`⚠ changed since last run` when its text or a variable it gets changed
since the step last ran. A `:where` shows on the `on` line with where it
came from (`← :WHERE: ... on "Phase"`, `← #+PROPERTY: WHERE ...`,
`← :where ... on the block`); each variable the step gets has a line
`name = value ← slot`, a sensitive value as `••••`; each `:extract`
target a line `→ name into slot`. Reasons the run is refused,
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
  failed, `AGNT` waiting on the agent (a review point, or a placeholder
  the agent replaces), `DONE` done, `CNCL` skipped. A step holds one or more
  src blocks or same-file library calls, its commands in order, in `sh`, `bash`, `zsh` or `shell`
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
- **Review points**: `:REVIEW: agent` on a step, or on an ancestor (a
  phase, a matrix phase or row) or `#+PROPERTY: REVIEW agent` for the
  file, makes a run that passes leave the step `AGNT` instead of `DONE`,
  so the steps after it wait until the agent has read the output and
  settled it with `runbook review` (below); `C-u C-c C-c` still runs
  ahead. A run that fails is `FAIL` as usual. Only runs are gated, not
  input or checklist steps. The preview says `review point`. The review
  records `:REVIEWED_BY: agent` and `:REVIEWED_AT:`; the next run clears
  both.
- **Errexit**: each block runs in its own shell with `set -euo pipefail`
  (bash, zsh, ksh) or `set -eu` (other shells, such as `sh`) before it, so
  it stops at its first failing command or unset variable. `:errexit no`
  on a block turns that off; the preview shows which applies.
- **Noweb**: `<<name>>` references to named blocks are always expanded,
  whatever `:noweb` says; the preview shows the expanded command.
- **Where**: by default the Emacs host, never the host of the file (a
  file opened over TRAMP still runs its blocks locally), in the
  runbook's own directory, or the home directory when the file is
  remote. A `:WHERE:` property on the step or an ancestor, or
  `#+PROPERTY: WHERE` for the file, names another place, the nearest
  winning; a `:where` header argument on a block wins over them. The
  blocks of one step run in one terminal, so they must name the same
  place. `HOST:DIR` is `DIR` on `HOST` over ssh (`/ssh:HOST:DIR`; `HOST:`
  alone is the home directory there); a TRAMP file name (`/sudo::/etc`,
  multi-hop) is used as is; any other value is a directory on the Emacs
  host, relative to the default one. Nothing in it is expanded: `$` is
  refused. A remote run is a ghostel terminal over TRAMP: the driver
  script goes to a file on that host that only you can read, and removes
  itself when it starts; `bash` and the blocks' shells must be there.
- **`:expect`**: checks the output (the text the terminal showed) must pass, all
  of them. A bare string means `contains`. Arguments are Lisp strings, so
  a regexp backslash is written twice.
  - `contains "text"`, `not_contains "text"`
  - `regex "^v[0-9]+"` (an Emacs regexp)
  - `lines 3`, `lines ">=1"` (non-empty lines; `=`, `<`, `<=`, `>`, `>=`)
- **`:sensitive t`**: the output is never stored, neither in the file nor
  in a log; only the exit code and the expect verdict are.
- **`:nocheck CODE[,CODE]`**: silences those warnings of `runbook check`
  (below) on the block; nothing else reads it.
- Header arguments may also come from `:header-args:` properties.

### Variables

Runbook variables are plain shell variables. A `:VAR-x:` property on a
heading, or `#+PROPERTY: VAR-x` for the file, declares `x` with the
value after it. A step sees those on its own heading, its ancestors and
the file, the nearest winning, as Babel's `:header-args:` do; nothing
passes between sibling steps. Names are lowercase shell names: `:VAR-X:`,
`:VAR-sl_tmp:` and other suffixes than `+sensitive` are refused for the
steps that see them.

A step gets the variables its commands mention (`$x`, `${x...}`, also
inside single quotes). The runner sets them before each command, as
`x=value` assignments quoted with `shell-quote-argument`; the terminal
shows those lines above the command, with sensitive values masked, and
the log starts with them. The shell gets the real values through its
environment (not its command line), as plain, unexported variables.
`:var` is reserved for library parameters; `:dir` is refused.

- **Slots**: a declaration left empty (`:VAR-dev:`) is a slot, filled by
  a step: an `:extract` block or an input step writes into the nearest
  declaration of the name that it sees; with none the step is refused.
  Declare the slot on a heading above both the producer and the steps
  that use it (the phase, or the file). An empty slot is unresolved: a
  step using it is refused, even with `C-u`. A shell assignment does not
  fill a runbook slot; leave the name undeclared if it is only a shell
  local. A run fills its slots again. The slot records the step that
  filled it in `:SET_BY-x:` (for the file `#+PROPERTY: SET_BY-x`), and the
  preview says so (`set by find-key`).
  A variable filled by a step is there for the steps after it, not for
  the step's own blocks.
- **`:extract (dev "^\\(/dev/hidraw[0-9]+\\)")`**: a block header
  argument of Lisp lists, one per variable, as `:expect` takes them.
  The value is what group 1 matched, else the whole match, in the
  output as the terminal showed it; letter case counts. It runs when the
  block passed otherwise, also on a `:sensitive` block, from the output
  in memory, whose slots must then be sensitive. Several distinct values
  are written under the block's results as a single-select checkbox list
  (`#+attr_runbook: :extract dev`, then `- [ ] value` items); the slot
  stays empty until one is ticked with `C-c C-c`, and a `completing-read`
  offered right away ticks it. No match fails the block (`extract: no
  match for dev`) and asks for a value; typing one fills the slot and
  counts the block as passed. For a sensitive slot several values are
  not listed: the step fails and the prompt offers them.
- **Input steps**: a step heading with `:INPUT: name` (or
  `name+sensitive`) and no src block. `C-c C-c` asks for the value
  (`read-string`, or `read-passwd` when sensitive), fills the slot and
  marks the step `DONE`; cancelling leaves it as it was. The input and
  its slot must agree on being sensitive.
- **Sensitive values**: a slot declared `:VAR-x+sensitive:` shows `••••`
  in the file once filled; the value is kept on the Emacs host in
  `$XDG_RUNTIME_DIR/runbook/<hash of the file name>/vars` (mode 0600), so
  an agent reading the file can't see it, and it is gone after a reboot:
  the step then says which step to run again. A value an author writes
  into `:VAR-x+sensitive:` is only masked on display. Sensitive values
  show as `••••` in the preview, the log's variables and the terminal's
  echo of the command; only the shell gets them. Wherever a sensitive
  value of 4 or more characters appears in output, `#+RESULTS:` and the
  log show `••••` instead. Block hashes cover sensitive values salted
  with a secret kept next to them.
- **Generated**: `sl_tmp` is a directory on the Emacs host,
  `$XDG_RUNTIME_DIR/runbook/<hash>/tmp/`, the same for every step and
  attempt of the runbook, created when a step using it runs and removed
  once every step is `DONE` or `CNCL`, or by `M-x runbook-clean-tmp`. A
  step on another host can't use it. In a matrix, `sl_row` is the row's
  ID and `sl_tmp` a private subdirectory for that row (`tmp/<row-id>/`).
  Outside a matrix a step using `sl_row` is refused.

### Library calls

Put named shell blocks under `* Library :library:`. Nothing there is a
step, even under a heading with a TODO keyword. A call has its own step
heading and ID; the library gets no results or attempts:

```org
* TODO Inspect the fixture
:PROPERTIES:
:ID: inspect-fixture
:VAR-key: demo-key
:END:
#+CALL: inspect(label=$key) :expect contains "demo-key"

* Library :library:
#+name: inspect
#+begin_src sh :var label="fixture" :expect contains "fixture"
printf '%s\n' "$label"
#+end_src
```

Preview with `C-c C-c` on the call or heading. `e` or `RET` on the
library name visits its definition; `RET` on the command runs the
preview, after resolving it again. The preview shows the expanded shell
text, bindings and their sources; the runner supplies values as quoted
assignments, **not** substitutions into the command text. Only static
`<<name>>` source references within this file expand, including nested
references. No `<<name()>>`, external file or Library of Babel lookup.

- Write a `:var name=default` for each library parameter. Explicit
  `name=value` in the parentheses wins; otherwise the caller's nearest
  `:VAR-name:` declaration wins; only if none is declared does the
  default apply. An empty slot blocks the step even with `C-u`.
- A value is a double-quoted string (including `""`), a simple bare
  literal (`demo-key`, `42`, `/tmp`), or `$variable` / `${variable}`
  from the caller's runbook scope. Use quotes for punctuation or spaces.
  Names in a call must match declared parameters. No positional
  arguments, Babel table/block references, or evaluated expressions.
- Pass header overrides after the parentheses, e.g. `:expect lines 1`.
  A step's `:EXPECT:` property or `:header-args:` can also override the
  library's check. Sensitive slot bindings stay masked even when passed
  under a different name. A call **or** library marked `:sensitive t`
  suppresses output; setting it to `no` on the other cannot undo it.

### Matrix phases

Set `:MATRIX: t` in the phase drawer. Author one subheading per row with
its own stable, unique `:ID:`; put the TODO step headings and calls
under it. Row and cell IDs are slugs (ASCII letters, digits, `_`, `-`
or `.`, beginning with a letter, digit or `_`); step IDs remain unique
in the runbook. Row titles are for display and need not be unique. Steps
inherit the row's variables just like any other ancestor's.

Steps wait for unfinished predecessors in their **own** row, not for
peer rows. A later phase waits for every authored cell to be `DONE` or
`CNCL` (a keyword on a row does not complete or skip its children).
`C-u C-c C-c` lists the unfinished steps it would bypass; it doesn't
bypass malformed calls, missing variables, or an empty row at the
phase boundary. Empty rows do not hold up their peers.

Place this dynamic block directly in the matrix phase, before the rows:

```org
#+begin: runbook-grid
#+end:
```

The mode maintains it on run, manual TODO change, edit and revert. Its
columns are the step titles in first appearance order: titles must be
unique within a row, but rows need not have identical steps. Each linked
state uses the same face as its heading's TODO keyword. Click it or use
`C-c C-o` to jump to the exact heading **without running** it. A dash
means not authored, not skipped. The grid reads heading
states, not fresh command hashes: editing a library doesn't reset completed
cells. A retry resolves the current command. Logs are `<id>@<row>.log`,
with the previous attempt retained as `<id>@<row>.N.log`.

### The manual runner

`:RUNNER: manual` on a step, an ancestor or `#+PROPERTY: RUNNER manual`
(or `:runner manual` on its blocks) is for steps Emacs can't run: a
browser, another device, hardware. The blocks of one step use one
runner. `RET` in the preview copies the commands, after their variables'
assignments with the real values, to the kill ring, and opens
`*runbook result*` where the preview was. Run them, paste the output
there if you like, then `C-c C-c` to finish the step as done or
`C-c C-k` as failed (killing the buffer fails it too). `:expect` and
`:extract` judge the pasted text; with either, an empty paste is
refused. A manual run writes no `:EXIT:`; its log says it was by hand.

A manual step without a src block is a checklist: `- [ ]` items in its
body, ticked with `C-c C-c`; the step is `NEXT` while some are ticked
and `DONE` once all are.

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
  command after noweb expansion, its language (which picks the shell), its
  errexit line and the names and values of its variables
  (`3f2a1b9c=DONE 9d0e11aa=FAIL`), so a changed input makes the block
  `TODO` again. A block edited since
  its last run, a new one, or one a whole-step run did not reach reads as
  `TODO`; reordered blocks keep their states; states of blocks no longer
  in the step are dropped at the next write. Identical blocks share a
  state. A one-block step without `:BLOCKS:` (run before it was kept for
  one block) takes its block's state from its keyword. The preview shows
  each block's hash and latest state;
- the keyword becomes `FAIL` if the run failed or any block's latest state
  is `FAIL`, `DONE` once every block's latest state is `DONE` (`AGNT` at a
  review point), `NEXT` when some are, and `TODO` otherwise. So a step can be finished block by
  block: running only its second block leaves it `NEXT` until the others
  are done too. The
  keyword is recomputed only when a run ends, so editing a block of a
  `DONE` step leaves it `DONE` until its next run;
- `:EXIT:` holds the exit status of the last block that ran (128+N for a
  signal); `:VERDICT:` `pass` or `fail: ...` (`block N: ...` with several
  blocks) when a block that ran has `:expect` or `:extract`;
- the full output of the run goes to
  `FILE.d/<id>.log` next to the
  file (for `deploy.org`, `deploy.d/`), after the values of the variables
  the run passed, one section per block with its shell, exit, verdict
  and command; the previous attempt's log is kept as `<id>.N.log`. A run
  of sensitive blocks only writes no log.

The terminal takes input (PIN prompts, `read`), and blocks run with its
colours and `TERM`, which interactive prompts need. Results, logs and what
`:expect` and `:extract` see are the text the terminal showed between the
block's markers, taken from the terminal buffer, without colours. That is
best effort: output past the scrollback limit, before a screen clear or
on the alternate screen (full-screen programs) may be lost; a block whose
output must be kept `tee`s it to a file. Between blocks the terminal waits for Emacs to judge the block that ended
and type a go or stop token, which the terminal does not echo.

The buffer follows its file (`auto-revert-mode`, remote files too), reverts
before every write a run makes and saves right after. Plain Babel
evaluation is off in a runbook, so nothing runs where the file lives.

## The runbook command

`runbook` reads a runbook's state without Emacs, for an agent on any host;
it is `emacs-nox --batch -Q` with only runbook's Lisp and Org on its load
path, and the same resolution as the preview.

```sh
runbook status FILE [--json]
runbook preview FILE [ID[@ROW]]
runbook review FILE ID[@ROW] --accept | --reject REASON
runbook check FILE [--json]
```

- `status`: `n/m done` and the steps that are next (unfinished, not
  blocked, and not `FAIL` or `AGNT`), then a line per step
  (keyword, id, attempts, exit, verdict, review, blocker), a matrix phase
  as a grid of keywords with a line for each `NEXT`, `FAIL` or `AGNT`
  cell. `--json` gives `{file, counts, next, steps, variables,
  problems}`; a step has `id, target, title, phase, row, status, kind,
  attempts, exit, verdict, by_hand, review, reviewed_by, sensitive,
  where, blocked_by, problems, result_tail` (the last lines of its latest
  results), `log` and `logs_previous`; a matrix phase is `{matrix, id,
  phase, rows: [{row, title, vars, steps}]}`; `variables` are the
  declarations, with value, source and `set_by`.
- `preview`: what `runbook-resolve-step-at` says about the step, as JSON:
  commands with `<<noweb>>` and `#+CALL` resolved, where, variables with
  their sources, flags, blockers and problems. Without an id, the first
  step that is next. A cell is `ID@ROW` or its `ID`.
- `review`: the only write. It refuses a step that is not `AGNT`, and an
  `AGNT` step that is not a review point (no `:REVIEW: agent`, such as a
  placeholder stub); `--accept` makes it `DONE`, `--reject REASON` makes it `FAIL` and adds
  `Rejected in review by the agent [time]: REASON` under its properties.
  It writes a temporary file next to the runbook and renames it over it,
  after checking nothing else wrote the file meanwhile, so Emacs reverts
  the buffer to the whole new text.

- `check`: authoring mistakes, for the agent to run after each edit and
  before it says a runbook is ready. A line per finding, by line in the
  file: `ID[@ROW] block N: error|warning CODE: message` (`line N` for a
  heading that is no step: a phase, a row, the file); `--json` gives
  `{errors, warnings, findings: [{id, row, block, line, level, code,
  message}]}`. Errors make it exit 1, warnings alone 0. Library blocks
  are checked through the steps that call them or pull them in.

  | code | level | what |
  |---|---|---|
  | `problem` | error | what `status` and `preview` report: no `:ID:`, matrix rows, an unknown `#+CALL` or `:REVIEW:`, `:where`, mixed runners, declarations, ... (not blockers, not slots still empty) |
  | `undeclared-variable` | error | a lowercase `$x` or `${x}` that is no runbook variable in scope, not `sl_*`, and not assigned earlier in the block (`x=`, `for x in`, `read [-flags] x`, `local`, `export`, `declare`, `readonly`, `mapfile`, `printf -v`, `((x=...))`): the shell would get it unset |
  | `placeholder` | error | `<word>` outside quotes, `XXX`, `TODO`, `FIXME`, `CHANGEME`, `# ←` or a lone `...` argument in a command, or one of them in a `:VAR-x:` or `:WHERE:`/`:where` value; any but `<word>` in an `:expect` value; `<`, `<<`, `<<<`, `<(` and heredoc bodies are no `<word>` |
  | `duplicate-id` | error | a step outside a matrix row with the `:ID:` of an earlier one |
  | `displaced-step` | error | a step heading run into the text before it (`... text.** TODO Step` above a `:PROPERTIES:` drawer with an `:ID:`), which Org sees as no heading |
  | `bad-nocheck` | error | `:nocheck` naming no warning a block can silence |
  | `quoted-variable` | warning | an undeclared lowercase `$x` in single quotes or a quoted heredoc (`<<'EOF'`), left to whatever runs that text, usually a remote shell; not when that text assigns it |
  | `placeholder-quoted` | warning | a `<word>` in single or double quotes in a command (not in a `$(...)` there), or in an `:expect` value: a placeholder, or literal text such as `'<title>'` |
  | `empty-slot-assignment` | warning | a block assigns a declared slot that is still empty (`x=...` as a command of its own, not in a pipeline, subshell or `$(...)`) and reads `$x` after it: a shell assignment fills no slot, and the step is refused while the slot is empty; a warning, as an earlier step may fill it |
  | `long-block` | warning | a block of more than 5 non-blank lines, continuations and heredoc bodies included |
  | `manual-commands` | warning | several top-level commands in a block of a `:RUNNER: manual` step, whose copy has no errexit; a pipeline, `&&`/`\|\|` list or compound command is one |
  | `no-expect` | warning | a step whose last block has no `:expect`; not input or manual steps, steps of a Preconditions phase, or a last block with `:extract` |
  | `agnt-stub` | warning | an `AGNT` step without blocks: a phase checkpoint, the phase not written yet |
  | `long-phase` | warning | a phase with more than 7 steps (a matrix phase counts its columns) |
  | `first-phase` | warning | a first phase (top-level heading with steps) that is not Preconditions: its title's first word, or a `:preconditions:` tag |
  | `orphan-result` | warning | a `#+RESULTS:` marker no src block or `#+CALL` claims, by name or by position, left by a removed block; its text is not read |

  A block silences `quoted-variable`, `placeholder-quoted`,
  `empty-slot-assignment`, `long-block`, `manual-commands` and
  `no-expect` (its step's, as its last block) with `:nocheck CODE`;
  errors can never be silenced. The shell is scanned by a heuristic,
  quotes, escapes, `$(...)`, heredocs and compound commands included,
  never run. The check writes nothing and reads neither logs, results
  nor the sensitive store.

Values only the Emacs host has are never read: a sensitive value it
keeps is `"value": "••••", "masked": true, "resolvable_here": false`,
`sl_tmp` is `"generated": "emacs-host"`, and neither is a problem. A
block that gets one has no `hash` (it would differ from the Emacs host's);
its `state` is the one stored at its place. A step without a remote
`:WHERE:` runs on `"emacs-host"`, whose directories are not resolved
here. Logs are read from `FILE.d/` as they are. Exit status: 0 done, 1
refused (nothing written) or, for `check`, errors found, 2 usage error.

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

`examples/sl-335-demo.org` is a read-only, local discovery of FIDO2 keys
(it needs `fido2-token`, from `libfido2`):

```sh
cp tools/runbook/examples/sl-335-demo.org /tmp/sl-335-demo.org
emacsclient -n /tmp/sl-335-demo.org
```

`find-key` fills `dev` from `fido2-token -L` (with two keys plugged in,
pick one in the list or the prompt); `check-pin`'s preview shows
`dev = ... ← :VAR-dev: on "Find the key", set by find-key` and expects
`clientPin`; `touch-key` is a manual checklist; `type-passphrase` asks
for a value that stays `••••` in the file, the preview of
`show-values`, the terminal's echo, its results and its log. The last
step prints `hostname` over tramp-rpc on the host of `#+PROPERTY: WHERE`
at the top of the file, `/rpc:claude-nixos-config:/tmp` (change it to
any host you can reach). The first phase overrides it with
`:WHERE: ~/`, so its steps run here.

`examples/sl-337-demo.org` shows a review point and the `runbook`
command, best with the file on the agent's host, opened over TRAMP. Copy
it there (`~/runbooks/sl-337-demo/sl-337-demo.org`) and open
`/ssh:HOST:~/runbooks/sl-337-demo/sl-337-demo.org`. Type a phrase, then
run Identify and Inspect in both rows: the backup key's Inspect fails
(`FAIL`), the primary key's passes and stops at `AGNT`, so its Record
waits. On the agent's host, `runbook status FILE` and `--json` show both,
and `phrase` as `••••`, not resolvable there; `runbook preview FILE
primary-record@primary` shows it blocked by `primary-inspect (AGNT)`, its
`sl_tmp` generated on the Emacs host; neither cell is in `next`. `runbook
review FILE primary-inspect@primary --accept` settles the review, and
`primary-record@primary` is next. The buffer
reloads by itself, the grid shows `DONE`, and Record can run.

`examples/sl-391-bad.org` has one mistake per step, and is not to be
run. `nix run .#runbook -- check tools/runbook/examples/sl-391-bad.org`
prints six findings and exits 1: an undeclared `$devv`
(error), a single-quoted `$app_home` (warning), a `<host>` placeholder
(error), a duplicate `:ID:` (error), a block of 9 lines (warning) and a
step whose last block has no `:expect` (warning); `write-config`'s
6-line block is silenced by `:nocheck long-block`. `--json` gives the
same findings. `runbook check tools/runbook/examples/sl-337-demo.org`
exits 0: two warnings, no errors.

`examples/sl-336-demo.org` uses only fixture labels, local shell commands and
`sl_tmp`. Copy it to `/tmp/sl-336-demo.org` and open that copy with
`emacsclient -n`. Run Identify, Record and Check for each row. Backup's
Check intentionally fails, but you can finish both remaining rows. The
grid now has eleven `DONE` cells and one `FAIL`; preview Finish to see
its blocker. In the library's `check-key` block replace the indicated
`test` line, then retry **only** Backup's Check. Its previous log is
`/tmp/sl-336-demo.d/backup-check@backup.1.log`; the other rows still
have one attempt. Run Finish after the grid is all `DONE`.
