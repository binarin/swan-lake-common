# Runbooks

swan-lake's conventions for runbooks (the runbooks skill) that land,
build or deploy swan-lake, swan-lake-common or nixos-config.

## Rules

- Blocks run on the owner's Emacs host, usually furfur. Your workspace
  is not there; the umbrella's views (checkouts on master, such as
  `swan-lake` and `nixos-config`) are, in
  `$HOME/personal-workspace/swan-lake-umbrella/`.
- Landing is the owner's. A step that needs a merged MR holds
  `swl land --watch <consumer>#<MR>`, which the owner runs from the
  runbook (never you): it queues the MR for the lander and watches until
  the queue has no work, exit 0 once it landed. Then check that master has
  the commit by its subject: a landing may rebase it, or merge it in a
  merge train.
- Views come to master with `swl views`, never a hand `git merge` or
  `git pull`; then check the commit is in the view, against `HEAD`.
- After landing, build and deploy from the view, not the workspace:
  `swl land` removes the workspace, and master is what was landed.
- `direnv allow` in a view before its first `direnv exec .`: an `.envrc`
  that changed is blocked until allowed.
- Host deploys use `deploy -s` in the view's dev shell (CI ran the
  checks), each followed by its health check.
- Build ahead: one step builds every system the runbook deploys, in the
  view, once the view holds what is deployed: in Preconditions, or right
  after the views step when the deploys follow a landing.

## Examples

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
