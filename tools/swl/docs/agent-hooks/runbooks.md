# Runbooks

Project conventions for authors and reviewers, supplementary to the
runbooks skill. The operator should need only the runbook: put the actual
hosts, preconditions, commands and checks in it, not a pointer to this hook.

## Rules

- Blocks run on the owner's Emacs host, usually furfur, unless the runbook
  selects a different host. For remote execution in this environment use
  `:WHERE: /rpc:host:/absolute/directory` on a phase or step (or a file-wide
  `#+PROPERTY: WHERE /rpc:host:/absolute/directory`); prefer `/rpc:` over
  `/ssh:` or the `host:dir` shorthand. Name the real host and directory.
- The author's workspace is not necessarily on the execution host. For
  pre-landing work there, join the MR there and capture the actual workspace
  root with `swl start --print-workspace`. Do not guess its spelling or path
  from the branch, ticket, or the author's checkout. The umbrella's views
  (checkouts on master) are in `$HOME/personal-workspace/swan-lake-umbrella/`
  on the owner's host.
- Landing is the owner's. A step that needs a merged MR holds
  `swl land --watch <consumer>#<MR>`, which the owner runs from the
  runbook (never you): it queues the MR for the lander and watches until
  the queue has no work, exit 0 once it landed; its last lines say how
  long the train took and each MR from queued to landed. Then check that
  master has the commit by its subject: a landing may rebase it, or merge
  it in a merge train.
- Views come to master with `swl views`, never a hand `git merge` or
  `git pull`; then check the commit is in the view, against `HEAD`. The
  lander runs `swl views` after each landing, so after a landing step
  the views are usually there already; a views step after it stays (it
  catches a view the lander skipped, with a warning in its log).
- After landing, build and deploy from the view, not the workspace:
  `swl land` removes the workspace, and master is what was landed.
- `direnv allow` in a view before its first `direnv exec .`: an `.envrc`
  that changed is blocked until allowed.
- Host deploys use `deploy -s` in the view's dev shell (CI ran the
  checks), each followed by its health check.
- Build ahead: one step builds every system the runbook deploys, in the
  view, once the view holds what is deployed: in Preconditions, or right
  after the views step when the deploys follow a landing.

## Pre-landing workspace example

Check for the option in `swl start --help` on the execution host before
relying on it. If that host's approved `swl` lacks it, stop and arrange
for a version that supports it; do not scrape the `cd` hint or improvise
an upgrade. Use the returned root only on the same host, before landing.
For example, for a published `swan-lake#12`:

```org
* Test the change before landing
:PROPERTIES:
:VAR-workspace:
:END:
** TODO Join swan-lake#12 and record the workspace
:PROPERTIES:
:ID: join-mr
:END:
#+begin_src bash :expect contains "--print-workspace"
command swl start --help | grep -F -- --print-workspace
#+end_src
#+begin_src bash :extract (workspace "^SWL_WORKSPACE=\\(/.*\\)$")
root=$(command swl start --print-workspace 'swan-lake#12') &&
  printf 'SWL_WORKSPACE=%s\n' "$root"
#+end_src
** TODO Check the consumer flake
:PROPERTIES:
:ID: check-consumer
:END:
#+begin_src bash
cd "$workspace/swan-lake" && direnv exec . nix flake check
#+end_src
```

## Landing and deployment example

```org
** TODO Land the stack's comment fix
:PROPERTIES:
:ID: land-203
:END:
The demo plans master's commit, so swan-lake#203 must be on master first.
#+begin_src bash
swl land --watch swan-lake#203
#+end_src
#+begin_src bash :expect lines ">=1"
cd "$HOME/personal-workspace/swan-lake-umbrella/swan-lake" && git fetch -q && git log -1 --format='%h %s' -F --grep='tofu/cloudflare: its comment no longer names the word the tofu daemon refuses' origin/master
#+end_src

** TODO Bring the views to master
:PROPERTIES:
:ID: views
:END:
The builds and deploys below run from the swan-lake view.
#+begin_src bash
swl views
#+end_src
#+begin_src bash :expect lines ">=1"
cd "$HOME/personal-workspace/swan-lake-umbrella/swan-lake" && git log -1 --format='%h %s' -F --grep='tofu/cloudflare: its comment no longer names the word the tofu daemon refuses' HEAD
#+end_src
#+begin_src bash
cd "$HOME/personal-workspace/swan-lake-umbrella/swan-lake" && direnv allow
#+end_src

** TODO Build everything this runbook deploys
:PROPERTIES:
:ID: build-ahead
:END:
So the deploys and the demo don't stop for long builds in between.
#+begin_src bash
cd "$HOME/personal-workspace/swan-lake-umbrella/swan-lake" && direnv exec . nix build --no-link .#nixosConfigurations.dantalion.config.system.build.toplevel .#incusGuests.temporal.config.system.build.toplevel
#+end_src

** TODO Deploy dantalion
:PROPERTIES:
:ID: deploy-dantalion
:END:
Its incus-guest-host then sets nesting on the guests it switches.
#+begin_src bash
cd "$HOME/personal-workspace/swan-lake-umbrella/swan-lake" && direnv exec . deploy -s .#dantalion
#+end_src
#+begin_src bash :expect contains "running"
ssh dantalion.home.binarin.info 'systemctl is-system-running'
#+end_src
```
