# Runbook patterns

Copy-ready steps. Adapt the hosts, paths and values; keep the shape. The
examples come from the SL-304 rollout: the swan-lake view is at
`/home/binarin/personal-workspace/swan-lake-umbrella/swan-lake`, and the
runbook at `~/runbooks/SL-304-tofu-rollout/tofu-rollout.org`.

## Variables and slots

A value known when you write the runbook is a property on the phase
(or `#+PROPERTY: VAR-x value` for the whole file); its steps use it as
`"$x"`. A value known only at run time fills a slot: declare it empty on
the heading above both the step that produces it and the steps that use
it. Steps in a sibling phase don't see it; declare it on the file if
several phases need it.

```org
* Enrol the key on temporal
:PROPERTIES:
:VAR-host: temporal.sl.binarin.info
:VAR-dev:
:END:
Temporal accepts the key once its credential is enrolled.

** TODO Find the key
:PROPERTIES:
:ID: find-key
:END:
=dev= is the device of the key plugged in.
#+begin_src bash :extract (dev "^\\(/dev/hidraw[0-9]+\\):")
fido2-token -L
#+end_src

** TODO Check the key has a PIN
:PROPERTIES:
:ID: check-pin
:END:
Enrolment needs a PIN on the key.
#+begin_src bash :expect contains "clientPin"
fido2-token -I "$dev"
#+end_src
```

The runner sets `dev=...` before each command that mentions `$dev`; a
step whose slot is still empty is refused, so the order is enforced.
The preview shows `dev = /dev/hidraw3 ← :VAR-dev: on "Enrol the key on
temporal", set by find-key`.

## Extract a value from the output

`:extract` takes one `(name "regexp")` per variable, Lisp strings as in
`:expect` (backslashes doubled). The value is group 1, else the whole
match, letter case counting. Several variables per block are fine:
`:extract (dev "^\\(/dev/hidraw[0-9]+\\):") (model "(\\(.*\\))$")`.
Write the regexp so it matches exactly the value you need: several
distinct matches make the human pick one from a checkbox list, and no
match fails the step and asks the human to type it.

A one-use id derived in a block is extracted the same way:

```org
** TODO Start a TofuApply of cloudflare at master
:PROPERTIES:
:ID: start-demo
:END:
Each run starts a new workflow; nothing applies until you approve.
#+begin_src bash :expect contains "Running execution" :extract (workflow_id "^workflow id: \\(.*\\)$")
<<temporal>>
id=tofu-demo-$(date +%Y%m%d-%H%M%S); echo "workflow id: $id"
commit=$(git -C /home/binarin/personal-workspace/swan-lake-umbrella/swan-lake rev-parse origin/master)
temporal workflow start --namespace terraform --type TofuApply --task-queue terraform --workflow-id "$id" --input "{\"commit\": \"$commit\", \"stack\": \"cloudflare\"}"
#+end_src
```

with `:VAR-workflow_id:` declared empty on the phase; later steps use
`--workflow-id "$workflow_id"`.

A secret printed by a command goes into a sensitive slot, from a
sensitive block: `:VAR-token+sensitive:` on the phase, and
`#+begin_src bash :sensitive t :extract (token "^token: \\(.*\\)$")`.

## Ask the human for a value

An input step has `:INPUT: name` and no block; `C-c C-c` asks for the
value and fills the slot. For a secret use `name+sensitive` with a
`:VAR-name+sensitive:` slot: it is typed without echo, kept on the
Emacs host only, and masked everywhere (`••••`).

```org
* Sign in
:PROPERTIES:
:VAR-user:
:VAR-otp+sensitive:
:END:

** TODO Name the account
:PROPERTIES:
:ID: name-user
:INPUT: user
:END:
The account you log in to the dashboard with.

** TODO Type the one-time code
:PROPERTIES:
:ID: type-otp
:INPUT: otp+sensitive
:END:
The code your authenticator shows now.
```

## Manual steps

For a browser, dashboard or hardware step that nothing can run, or
commands to run on another device. The why sentence says exactly what
to do. Without a block the step is a checklist: the human ticks each
item, and the last tick makes it `DONE`. Follow it with a check where
one is possible.

```org
** TODO Allow tofu to reach Forgejo in the UDM
:PROPERTIES:
:ID: udm-rule
:RUNNER: manual
:END:
By hand in the UniFi UI: a policy like deploy-worker's, allowing 10.142.1.50 to 192.168.2.3 TCP 22, above the servers-VLAN-to-home-LAN block.
- [ ] Policy made
- [ ] It sits above the servers-VLAN-to-home-LAN block
** TODO Check tofu reaches Forgejo
:PROPERTIES:
:ID: udm-rule-works
:END:
The policy lets the SSH connection through.
#+begin_src bash :expect contains "reachable"
ssh sitri.home.binarin.info "incus exec tofu -- timeout 5 bash -c '</dev/tcp/192.168.2.3/22'" && echo reachable
#+end_src
```

With blocks, `RET` in the preview copies the commands, after the
assignments of their variables, for the human to run elsewhere (a
laptop, a phone's shell); they paste the output into `*runbook result*`
and finish with `C-c C-c`. `:expect` and `:extract` judge the paste, so
ask for output that shows success.

```org
** TODO Read the laptop's SSH key fingerprint
:PROPERTIES:
:ID: laptop-fingerprint
:RUNNER: manual
:END:
The key is on the laptop, not this host: run this there and paste what it prints.
#+begin_src bash :extract (fingerprint "\\(SHA256:[^ ]+\\)")
ssh-keygen -lf ~/.ssh/id_ed25519.pub
#+end_src
```

with `:VAR-fingerprint:` declared empty on the phase.

All blocks of a step use the same runner; split a step that needs both.

## Another host

Steps on another host get `:WHERE:` on their phase; the preview shows
`on /ssh:HOST:DIR ← :WHERE: HOST:DIR on "Phase"`. The commands run there
in a terminal over TRAMP, with the step's variables; `bash` must be
installed there.

```org
* Check the daemon on sitri
:PROPERTIES:
:WHERE: sitri.home.binarin.info:
:END:
The daemon answers on the host it runs on.

** TODO Check the daemon is active
:PROPERTIES:
:ID: daemon-active
:END:
#+begin_src bash :expect contains "active"
systemctl is-active tofu-daemon
#+end_src
```

`/sudo::/etc` (root on the Emacs host) or a multi-hop TRAMP name such
as `/ssh:sitri|sudo::/root` work as well.

## Files between blocks

`$sl_tmp` is a directory on the Emacs host, the same for every step,
block and attempt of the runbook, removed when the runbook is finished.
Use it, not `mktemp` or `/tmp`, for files one block writes and a later
one reads. It doesn't exist on another host's steps.

```org
#+begin_src bash
curl -fsS https://terraform.approve.binarin.info/api/plan > "$sl_tmp/plan.json"
#+end_src
#+begin_src bash :expect contains "no changes"
jq -r .summary "$sl_tmp/plan.json"
#+end_src
```

## Retry loop with a timeout

For anything eventually consistent: a service coming up, a record
propagating. Commands in an `if` condition don't trip errexit, so a
failed try just loops. Say the timeout in the failure message.

```org
** TODO Check the UI answers from furfur
:PROPERTIES:
:ID: ui-reachable
:END:
Through the guest tailnet's proxy; it may take a minute after the deploy.
#+begin_src bash :expect contains "up after"
for i in $(seq 30); do
  if curl -fsS -x http://127.0.0.1:1055 -o /dev/null https://terraform.approve.binarin.info/; then echo "up after $i tries"; exit 0; fi
  sleep 10
done; echo "not up after 5 minutes"; exit 1
#+end_src
```

## DNS: never query a name before it exists

Cloudflare's authoritative nameservers cache NXDOMAIN themselves, for up
to 30 minutes, so one early lookup makes every check for that long fail,
and querying them directly does not help. So:

1. Confirm the record exists through the provider's tool or API, e.g.
   `dnscontrol preview` showing no corrections after the push.
2. Then wait, and only then query, in a retry loop with a timeout.

Give test records a short TTL.

```org
** TODO Check dnscontrol has nothing left to push
:PROPERTIES:
:ID: dns-pushed
:END:
The record exists at Cloudflare before anything looks it up.
#+begin_src bash :expect contains "Done. 0 corrections."
cd /home/binarin/personal-workspace/swan-lake-umbrella/nixos-config && direnv exec . sh -c 'cd secrets/dnscontrol && dnscontrol preview'
#+end_src

** TODO Check the record resolves
:PROPERTIES:
:ID: dns-resolves
:END:
Waits a minute before the first lookup, then retries for ten.
#+begin_src bash :expect contains "swan-lake OpenTofu canary"
sleep 60
for i in $(seq 20); do
  if doggo --short TXT tofu-canary.binarin.info @sri.ns.cloudflare.com | grep -F 'swan-lake OpenTofu canary'; then exit 0; fi
  sleep 30
done; echo "no record after 11 minutes"; exit 1
#+end_src
```

## Idempotent commit

A re-run, or a commit the human already made by hand, must not fail with
"nothing to commit".

```org
** TODO Commit the DNS change
:PROPERTIES:
:ID: dns-commit
:END:
The config change is kept in nixos-config.
#+begin_src bash
git -C /home/binarin/personal-workspace/swan-lake-umbrella/nixos-config add secrets/dnscontrol/dnsconfig.js
#+end_src
#+begin_src bash
git -C /home/binarin/personal-workspace/swan-lake-umbrella/nixos-config diff --cached --quiet || git -C /home/binarin/personal-workspace/swan-lake-umbrella/nixos-config commit -m 'dnscontrol: leave tofu-canary to OpenTofu (SL-304)'
#+end_src
#+begin_src bash :expect contains "(SL-304)"
git -C /home/binarin/personal-workspace/swan-lake-umbrella/nixos-config log -1 --format=%s -- secrets/dnscontrol/dnsconfig.js
#+end_src
```

## Deploy, then a health check

Host deploys use `deploy -s` from the dev shell: CI already ran the
checks. The same step checks what the deploy changed, so a broken host
shows here and not phases later.

```org
** TODO Deploy dantalion
:PROPERTIES:
:ID: deploy-dantalion
:END:
Its incus-guest-host then sets nesting on the guests it switches.
#+begin_src bash
cd /home/binarin/personal-workspace/swan-lake-umbrella/swan-lake && direnv exec . deploy -s .#dantalion
#+end_src
#+begin_src bash :expect contains "running"
ssh dantalion.home.binarin.info 'systemctl is-system-running'
#+end_src
#+begin_src bash :expect contains "headscale"
ssh dantalion.home.binarin.info 'incus list -c n -f csv'
#+end_src
```

## A library function for a long prefix

A shell function in a named block under `* Library` (tagged `:library:`,
never run as a step), pulled in with `<<name>>` on its own line. Never
inline (`foo <<name>> bar`) and never `<<name(args)>>`.

```org
** TODO Check the workflow waits for approval
:PROPERTIES:
:ID: awaiting-approval
:END:
Nothing runs before you approve.
#+begin_src bash :expect contains "awaiting-plan-approval"
<<temporal>>
temporal workflow query --namespace terraform --workflow-id tofu-demo-3 --type status
#+end_src

* Library                                                         :library:
#+name: temporal
#+begin_src bash
temporal() {
  HTTPS_PROXY=http://127.0.0.1:1055 nix run nixpkgs#temporal-cli -- --address temporal.sl.binarin.info:7233 "$@"
}
#+end_src
```

## One-use ids

A step that creates something that can exist only once (a workflow id)
derives the id in the block, prints it, and extracts it into a slot (see
"Extract a value from the output"), so a re-run gets a fresh one and
fills the slot again. Later steps use the variable; you read the value
from the slot or the results.

## Landing a merge request

A step that needs a merged MR includes the landing, which the human runs
from the runbook (never you), and checks that master has the commit. Write
the commit's subject literally; a rebase on landing changes its hash.

```org
** TODO Land the stack's comment fix
:PROPERTIES:
:ID: land-203
:END:
The demo plans master's commit, so swan-lake#203 must be on master first.
#+begin_src bash
cd /home/binarin/personal-workspace/swan-lake-umbrella/swan-lake && swl land swan-lake#203
#+end_src
#+begin_src bash :expect lines ">=1"
git -C /home/binarin/personal-workspace/swan-lake-umbrella/swan-lake fetch -q && git -C /home/binarin/personal-workspace/swan-lake-umbrella/swan-lake log -1 --format='%h %s' -F --grep='tofu/cloudflare: its comment no longer names the word the tofu daemon refuses' origin/master
#+end_src
```

## Build ahead, in Preconditions

Build or fetch every heavy derivation the runbook needs, in the checkout
the later steps deploy from, so deploys don't stall on builds midway.

```org
** TODO Build everything this runbook deploys
:PROPERTIES:
:ID: build-ahead
:END:
So the deploys and the demo don't stop for long builds in between.
#+begin_src bash
cd /home/binarin/personal-workspace/swan-lake-umbrella/swan-lake && direnv exec . nix build --no-link .#nixosConfigurations.dantalion.config.system.build.toplevel .#incusGuests.temporal.config.system.build.toplevel nixpkgs#temporal-cli
#+end_src
```
