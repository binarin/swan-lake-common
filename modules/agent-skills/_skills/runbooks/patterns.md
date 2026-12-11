# Runbook patterns

Copy-ready steps. Adapt the hosts, paths and values; keep the shape. The
examples come from the SL-304 rollout: the swan-lake view is at
`/home/binarin/personal-workspace/swan-lake-umbrella/swan-lake`, and the
runbook at `~/runbooks/SL-304-tofu-rollout/tofu-rollout.org`.

## Manual confirmation

For a browser, dashboard or hardware step that nothing can run. The why
sentence says exactly what to do; the block waits for `yes` and fails on
anything else. Follow it with a check where one is possible.

```org
** TODO Allow tofu to reach Forgejo in the UDM
:PROPERTIES:
:ID: udm-rule
:END:
By hand in the UniFi UI: a policy like deploy-worker's, allowing 10.142.1.50 to 192.168.2.3 TCP 22, above the servers-VLAN-to-home-LAN block.
#+begin_src bash
read -rp 'UDM policy for tofu to 192.168.2.3:22 made. Done? [yes] ' a && [ "$a" = yes ]
#+end_src
#+begin_src bash :expect contains "reachable"
ssh sitri.home.binarin.info "incus exec tofu -- timeout 5 bash -c '</dev/tcp/192.168.2.3/22'" && echo reachable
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
derives the id in the block, prints it, and saves it under the runbook's
directory on the Emacs host, so a re-run gets a fresh one. Later steps
read the saved id; you read it from the results.

```org
** TODO Start a TofuApply of cloudflare at master
:PROPERTIES:
:ID: start-demo
:END:
Each run starts a new workflow; nothing applies until you approve.
#+begin_src bash :expect contains "Running execution"
<<temporal>>
id=tofu-demo-$(date +%Y%m%d-%H%M%S); echo "workflow id: $id"
mkdir -p ~/runbooks/SL-304-tofu-rollout && echo "$id" > ~/runbooks/SL-304-tofu-rollout/workflow-id
commit=$(git -C /home/binarin/personal-workspace/swan-lake-umbrella/swan-lake rev-parse origin/master)
temporal workflow start --namespace terraform --type TofuApply --task-queue terraform --workflow-id "$id" --input "{\"commit\": \"$commit\", \"stack\": \"cloudflare\"}"
#+end_src
```

A later block uses `--workflow-id "$(cat ~/runbooks/SL-304-tofu-rollout/workflow-id)"`.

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
