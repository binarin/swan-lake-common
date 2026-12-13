# Runbook patterns

Copy-ready steps. Adapt the hosts, paths and values; keep the shape. In
the examples, `web1` and `db1` are other hosts, `app.example.com` is the
service, `kc` is kubectl for its cluster (see the library pattern), and
`~/src/infra` is a checkout on the human's Emacs host.

## Variables and slots

A value known when you write the runbook is a property on the phase
(or `#+PROPERTY: VAR-x value` for the whole file); its steps use it as
`"$x"`. A value known only at run time fills a slot: declare it empty on
the heading above both the step that produces it and the steps that use
it. Steps in a sibling phase don't see it; declare it on the file if
several phases need it.

```org
* Enrol the key on web1
:PROPERTIES:
:VAR-host: web1.example.com
:VAR-dev:
:END:
web1 accepts the key once its credential is enrolled.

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
web1", set by find-key`.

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
** TODO Start the migration job
:PROPERTIES:
:ID: start-migration
:END:
Each run starts a new job, named by the time it starts.
#+begin_src bash :expect contains "created" :extract (job "^job: \\(.*\\)$")
<<kc>>
id=migrate-$(date +%Y%m%d-%H%M%S); echo "job: $id"
kc create job "$id" --from=cronjob/migrate
#+end_src
```

with `:VAR-job:` declared empty on the phase; later steps use
`job/"$job"`.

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

For an action only the human can perform, or commands to run on another
device. State the target, action and expected evidence; only give UI
navigation you have verified. Without a block the human ticks each
checklist item, and the last tick makes it `DONE`. Follow it with a
non-changing check where possible: the ticks record the action, not
that it had the intended effect.

```org
** TODO Allow web1 to reach db1 in the firewall
:PROPERTIES:
:ID: firewall-rule
:RUNNER: manual
:END:
By hand in the firewall's UI: a rule allowing 10.0.1.10 (web1) to 10.0.2.20 (db1) TCP 5432, above the rule that blocks the web VLAN from the database VLAN.
- [ ] Rule made
- [ ] It sits above the blocking rule

** TODO Check web1 reaches db1
:PROPERTIES:
:ID: firewall-rule-works
:WHERE: /rpc:web1:
:END:
The rule lets the connection through.
#+begin_src bash :expect contains "reachable"
timeout 5 bash -c '</dev/tcp/10.0.2.20/5432' && echo reachable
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

Use a `:WHERE:` property to run a step (or phase) on another host. The
preview shows the effective location and its source. Commands run in a
terminal there over TRAMP, with the step's variables; `bash` must be
installed there. Use a TRAMP method available in the human's Emacs;
this example uses `/rpc:`.

```org
* Check the app on web1
:PROPERTIES:
:WHERE: /rpc:web1.example.com:
:END:
Check the app's state on the host it runs on.

** TODO Check the app is active
:PROPERTIES:
:ID: app-active
:END:
The status must be active on web1.
#+begin_src bash :expect regex "^active$"
systemctl is-active app
#+end_src
```

`web1.example.com:` is shorthand for `/ssh:web1.example.com:`. A TRAMP
name can also select a different user, e.g. `/sudo::/etc` is root on the
Emacs host. Opening the runbook over TRAMP does not set `WHERE`.

For a block that just calls a noninteractive remote command, prevent
SSH from reading the terminal's stdin (`-n`) and prompting for
credentials (`BatchMode=yes`). This assumes trusted host keys and
working noninteractive authentication. Don't do this for a command that
needs input.

```org
#+begin_src bash :expect regex "^active$"
ssh -n -o BatchMode=yes web1 'systemctl is-active app'
#+end_src
```

Shell variables inside the single quotes expand remotely. To pass a
runbook variable, expand and shell-quote it locally for the remote shell.

## Files between blocks

`$sl_tmp` is a directory on the Emacs host, the same for every step,
block and attempt of the runbook, removed when the runbook is finished.
Use it, not `mktemp` or `/tmp`, for files one block writes and a later
one reads. It doesn't exist on another host's steps.

```org
#+begin_src bash
curl -fsS https://app.example.com/api/status > "$sl_tmp/status.json"
#+end_src
#+begin_src bash :expect contains "ready"
jq -r .state "$sl_tmp/status.json"
#+end_src
```

## A probe with a distinct not-found result

Use the probe's documented not-found result, not any failure, to branch.
Here an earlier block saved a readable inventory (one entry per line) on
the Emacs host. `grep` exits 1 for no match; a missing or unreadable
inventory is an error, not evidence that the entry is absent.

```org
#+begin_src bash
if grep -Fx -- 'canary' "$sl_tmp/inventory.txt" >/dev/null; then
  echo 'canary present'
else
  rc=$?; case $rc in 1) echo 'canary absent';; *) exit "$rc";; esac
fi
#+end_src
```

Both observations are valid here. If absence is a failed check, require
`canary present` with `:expect` instead. For probes without a distinct
not-found result, don't infer absence from an unsuccessful call.

## Retry loop with a timeout

For anything eventually consistent: a service coming up, a record
propagating. Commands in an `if` condition don't trip errexit, so a
failed try just loops. Say the timeout in the failure message.

```org
** TODO Check the app answers
:PROPERTIES:
:ID: app-reachable
:END:
It may take a minute after the deploy.
#+begin_src bash :expect contains "up after"
for i in $(seq 30); do
  if curl -fsS -o /dev/null https://app.example.com/healthz; then echo "up after $i tries"; exit 0; fi
  sleep 10
done; echo "not up after 5 minutes"; exit 1
#+end_src
```

## DNS: never query a name before it exists

Some providers' authoritative nameservers (Cloudflare's) cache NXDOMAIN
themselves, for up to 30 minutes, so one early lookup makes every check
for that long fail, and querying them directly does not help. So:

1. Confirm the record exists through the provider's tool or API, e.g.
   `dnscontrol preview` showing no corrections after the push.
2. Then wait, and only then query, in a retry loop with a timeout.

Give test records a short TTL.

```org
** TODO Check dnscontrol has nothing left to push
:PROPERTIES:
:ID: dns-pushed
:END:
The record exists at the provider before anything looks it up.
#+begin_src bash :expect contains "Done. 0 corrections."
cd ~/src/infra/dns && dnscontrol preview
#+end_src

** TODO Check the record resolves
:PROPERTIES:
:ID: dns-resolves
:END:
Waits a minute before the first lookup, then retries for ten.
#+begin_src bash :expect contains "app canary"
sleep 60
for i in $(seq 20); do
  if dig +short TXT canary.example.com | grep -F 'app canary'; then exit 0; fi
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
The config change is kept in the infra repo.
#+begin_src bash
git -C ~/src/infra add dns/dnsconfig.js
#+end_src
#+begin_src bash
git -C ~/src/infra diff --cached --quiet || git -C ~/src/infra commit -m 'dns: add the canary record'
#+end_src
#+begin_src bash :expect contains "add the canary record"
git -C ~/src/infra log -1 --format=%s -- dns/dnsconfig.js
#+end_src
```

## Deploy, then a health check

The same step checks what the deploy changed, so a broken host shows
here and not phases later.

```org
** TODO Deploy web1
:PROPERTIES:
:ID: deploy-web1
:END:
It then runs the app's new version.
#+begin_src bash
nixos-rebuild switch --flake ~/src/infra#web1 --target-host root@web1
#+end_src
#+begin_src bash :expect contains "running"
ssh web1 'systemctl is-system-running'
#+end_src
#+begin_src bash :expect contains "active"
ssh web1 'systemctl is-active app'
#+end_src
```

## A library function for a long prefix

A shell function in a named block under `* Library` (tagged `:library:`,
never run as a step), pulled in with `<<name>>` on its own line. Never
inline (`foo <<name>> bar`) and never `<<name(args)>>`.

```org
** TODO Wait for the migration job
:PROPERTIES:
:ID: migration-done
:END:
The app switches over only once the data is copied.
#+begin_src bash :expect contains "condition met"
<<kc>>
kc wait --for=condition=complete --timeout=10m job/"$job"
#+end_src

* Library                                                         :library:
#+name: kc
#+begin_src bash
kc() {
  kubectl --context prod --namespace app "$@"
}
#+end_src
```

## One-use ids

A step that creates something that can exist only once (a job name)
derives the id in the block, prints it, and extracts it into a slot (see
"Extract a value from the output"), so a re-run gets a fresh one and
fills the slot again. Later steps use the variable; you read the value
from the slot or the results.

## Build ahead, in Preconditions

Build or fetch everything heavy the runbook needs (systems, images,
tools), from the checkout the later steps deploy from, so deploys don't
stall on builds midway.

```org
** TODO Build everything this runbook deploys
:PROPERTIES:
:ID: build-ahead
:END:
So the deploys don't stop for long builds in between.
#+begin_src bash
nix build --no-link ~/src/infra#nixosConfigurations.web1.config.system.build.toplevel ~/src/infra#nixosConfigurations.db1.config.system.build.toplevel
#+end_src
```
