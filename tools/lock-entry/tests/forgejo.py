"""The merge driver in a real Forgejo, on toy repositories.

Starts the `forgejo` in PATH on localhost with the driver in its git config,
and lands changes that span two repositories the way a person would, through
merge requests. Needs git, nix and lock-entry in PATH, and no network.

It also pins down two things that Forgejo does by itself and that landing in
this way relies on: an open dependency in another repository blocks a merge,
and a merge request on top of another moves to master with it.
"""

import argparse
import json
import os
import shutil
import signal
import socket
import sqlite3
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request
from pathlib import Path

parser = argparse.ArgumentParser(description="Lands toy changes in a real Forgejo.")
parser.add_argument("--demo", metavar="PORT", type=int,
                    help="open the merge requests on PORT, then wait to be stopped")
demo = parser.parse_args().demo

# Only an upper limit, for a slow or busy machine.
DEADLINE = 900

OWNER = "toys"
PASSWORD = "toy-password"
top = Path(tempfile.mkdtemp(prefix="lock-entry-forgejo-"))
home = top / "home"
data = top / "data"
work = top / "work"
store = top / "store"
for d in (home, data, work):
    d.mkdir()

os.environ.update(
    HOME=str(home),
    GIT_CONFIG_NOSYSTEM="1",
    GIT_AUTHOR_NAME="Toy",
    GIT_AUTHOR_EMAIL="toy@example.org",
    GIT_COMMITTER_NAME="Toy",
    GIT_COMMITTER_EMAIL="toy@example.org",
    GIT_TERMINAL_PROMPT="0",
    NIX_CONFIG="\n".join(
        [
            "experimental-features = nix-command flakes",
            f"store = {store}",
            "substituters =",
            "flake-registry =",
            "sandbox = false",
        ]
    ),
)


def run(*args, cwd=None, ok=(0,)):
    out = subprocess.run([str(a) for a in args], cwd=cwd, capture_output=True, text=True)
    if out.returncode not in ok:
        raise AssertionError(f"{args}: {out.returncode}\n{out.stdout}\n{out.stderr}")
    return out.stdout.strip()


def note(text):
    print(f"- {text}", flush=True)


def until(what, probe):
    end = time.monotonic() + DEADLINE
    while time.monotonic() < end:
        if (result := probe()) is not None:
            return result
        time.sleep(0.2)
    raise AssertionError(f"timed out waiting until {what}")


# --- Forgejo


def free_port():
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


port = demo or free_port()
url = f"http://127.0.0.1:{port}"
# Notes where git runs the driver: the repository itself in the conflict check,
# a temporary clone in a merge.
runs = top / "driver-runs"
runs.touch()
(top / "driver").write_text(f"""#!{shutil.which("sh")}
pwd >> {runs}
exec lock-entry "$@"
""")
(top / "driver").chmod(0o755)
driver = (
    f"{top}/driver merge --repositories {data}/repositories"
    f" --ours shared={OWNER}/shared %O %A %B"
)
(top / "gitattributes").write_text("flake.lock merge=flakelock\n")
(top / "app.ini").write_text(
    f"""
APP_NAME = Toy
RUN_MODE = prod
WORK_PATH = {data}
[server]
HTTP_ADDR = 127.0.0.1
HTTP_PORT = {port}
ROOT_URL = {url}/
DISABLE_SSH = true
OFFLINE_MODE = true
[database]
DB_TYPE = sqlite3
PATH = {data}/forgejo.db
[repository]
ROOT = {data}/repositories
[security]
INSTALL_LOCK = true
[log]
MODE = console
LEVEL = Warn
[actions]
ENABLED = false
[git.config]
core.attributesFile = {top}/gitattributes
merge.flakelock.name = flake.lock by inputs
merge.flakelock.driver = {driver}
"""
)


def forgejo(*args):
    return run("forgejo", "--config", top / "app.ini", *args)


token = None


def api(method, path, body=None, ok=(200, 201, 204)):
    """The answer's JSON, or with a status that is not in `ok` an error."""
    request = urllib.request.Request(
        f"{url}/api/v1{path}",
        method=method,
        data=None if body is None else json.dumps(body).encode(),
        headers={"Content-Type": "application/json", "Authorization": f"token {token}"},
    )
    try:
        with urllib.request.urlopen(request, timeout=DEADLINE) as answer:
            status, text = answer.status, answer.read()
    except urllib.error.HTTPError as e:
        status, text = e.code, e.read()
    if status not in ok:
        raise AssertionError(f"{method} {path}: {status} {text.decode()}")
    return json.loads(text) if text else None


def up():
    if server.poll() is not None:
        raise AssertionError("forgejo stopped")
    try:
        with urllib.request.urlopen(f"{url}/api/healthz", timeout=10) as answer:
            return answer.status == 200 or None
    except OSError:
        return None


# --- Toy repositories


def git(repo, *args, **kw):
    return run("git", *args, cwd=work / repo, **kw)


def write(repo, files):
    for name, text in files.items():
        (work / repo / name).write_text(text)


def commit(repo, files, message="change"):
    write(repo, files)
    git(repo, "add", "-A")
    git(repo, "commit", "-qm", message)
    return git(repo, "rev-parse", "HEAD")


def branch(repo, name, start="origin/master"):
    git(repo, "fetch", "-q", "origin")
    git(repo, "switch", "-qC", name, start)


def push(repo, *refs):
    git(repo, "push", "-q", "origin", *(refs or ["HEAD"]))


def create(repo):
    api("POST", f"/orgs/{OWNER}/repos", {"name": repo, "default_branch": "master"})
    run("git", "init", "-q", "-b", "master", work / repo)
    remote = f"http://owner:{token}@127.0.0.1:{port}/{OWNER}/{repo}.git"
    git(repo, "remote", "add", "origin", remote)


def add_source(repo, rev):
    """Puts a commit's files into the test's Nix store, where Nix finds a
    locked input by its hash instead of downloading it. Returns the hash."""
    tree = top / "tree" / rev / "source"
    tree.mkdir(parents=True)
    archive = subprocess.run(
        ["git", "archive", rev], cwd=work / repo, check=True, capture_output=True
    ).stdout
    subprocess.run(["tar", "-x", "-C", tree], input=archive, check=True)
    run("nix", "store", "add", "--name", "source", tree)
    return run("nix", "hash", "path", tree)


def node(repo, rev, inputs=None, ref=None):
    source = {"type": "github", "owner": OWNER, "repo": repo}
    result = {
        "locked": source
        | {
            "rev": rev,
            "lastModified": int(git(repo, "log", "-1", "--format=%ct", rev)),
            "narHash": add_source(repo, rev),
        },
        "original": source | ({"ref": ref} if ref else {}),
    }
    return result | ({"inputs": inputs} if inputs else {})


def lock_text(inputs, nodes):
    lock = {"nodes": {"root": {"inputs": inputs}} | nodes, "root": "root", "version": 7}
    return json.dumps(lock, indent=2, sort_keys=True) + "\n"


# --- Merge requests


def propose(repo, head, base="master"):
    body = {"head": head, "base": base, "title": head}
    return api("POST", f"/repos/{OWNER}/{repo}/pulls", body)["number"]


def pull(repo, number):
    return api("GET", f"/repos/{OWNER}/{repo}/pulls/{number}")


def depend(repo, number, on_repo, on_number):
    api(
        "POST",
        f"/repos/{OWNER}/{repo}/issues/{number}/dependencies",
        {"owner": OWNER, "repo": on_repo, "index": on_number},
    )


def wait_mergeable(repo, number):
    until(
        f"{repo}#{number} has no conflict",
        lambda: pull(repo, number)["mergeable"] or None,
    )


def checks_with_driver(repo):
    """How often Forgejo's conflict check has called the driver."""
    bare = f"{data}/repositories/{OWNER}/{repo}.git"
    return runs.read_text().splitlines().count(bare)


def merge(repo, number, delete_branch=False):
    wait_mergeable(repo, number)
    body = {"Do": "merge", "delete_branch_after_merge": delete_branch}

    def attempt():
        # A push to the base may have started another conflict check.
        path = f"/repos/{OWNER}/{repo}/pulls/{number}/merge"
        answer = api("POST", path, body, ok=(200, 405))
        assert answer is None or "try again later" in answer["message"], answer
        return True if answer is None else None

    until(f"{repo}#{number} is merged", attempt)
    assert pull(repo, number)["merged"]
    git(repo, "fetch", "-q", "origin")
    parents = git(repo, "log", "-1", "--format=%P", "origin/master").split()
    assert len(parents) == 2, "not a merge commit"


def blocked(repo, number):
    """Checks that an open dependency keeps a merge request without conflicts
    from being merged."""
    wait_mergeable(repo, number)
    # Forgejo answers this one with a 500.
    path = f"/repos/{OWNER}/{repo}/pulls/{number}/merge"
    answer = api("POST", path, {"Do": "merge"}, ok=(500,))
    assert "blocked by an open dependency" in answer["message"], answer
    assert not pull(repo, number)["merged"]


def conflicts(repo, number):
    """Checks that a merge request has a conflict and is not merged for it.
    The API does not tell a conflict from a check that is still running, so
    this reads the state from the database."""
    pull_id = pull(repo, number)["id"]

    def status():
        with sqlite3.connect(f"file:{data}/forgejo.db?mode=ro", uri=True) as db:
            query = "SELECT status FROM pull_request WHERE id = ?"
            return db.execute(query, (pull_id,)).fetchone()[0]

    checking = 1
    state = until("the check is done", lambda: None if (s := status()) == checking else s)
    assert state == 0, f"status {state}, not a conflict"
    api("POST", f"/repos/{OWNER}/{repo}/pulls/{number}/merge", {"Do": "merge"}, ok=(405,))
    assert not pull(repo, number)["merged"]


def tip(repo):
    git(repo, "fetch", "-q", "origin")
    return git(repo, "rev-parse", "origin/master")


def scenario():
    for repo in ("leaf", "shared", "consumer"):
        create(repo)
    leaf = commit("leaf", {"flake.nix": '{ outputs = _: { name = "leaf"; }; }\n'})
    leaf_node = node("leaf", leaf)
    tool = commit("leaf", {"flake.nix": '{ outputs = _: { name = "tool"; }; }\n'})
    push("leaf")

    shared_flake = """{
  inputs.extra.url = "github:toys/leaf";
  inputs.leaf.url = "github:toys/leaf";
  outputs = { extra, leaf, ... }: {
    value = builtins.concatStringsSep " " (
      [ extra.name leaf.name ] ++ builtins.attrNames (builtins.readDir ./parts)
    );
  };
}
"""
    create_parts = work / "shared" / "parts"
    create_parts.mkdir()
    first = commit(
        "shared",
        {
            "flake.nix": shared_flake,
            "flake.lock": lock_text(
                {"extra": "extra", "leaf": "leaf"},
                {"extra": leaf_node, "leaf": leaf_node},
            ),
            "parts/base": "",
        },
    )
    push("shared")

    # The consumer makes one of the shared flake's inputs follow its own.
    consumer_flake = """{
  inputs.shared.url = "github:toys/shared/master";
  inputs.shared.inputs.extra.follows = "tool";
  inputs.tool.url = "github:toys/leaf";
  outputs = { shared, ... }: { inherit (shared) value; };
}
"""
    commit(
        "consumer",
        {
            "flake.nix": consumer_flake,
            "flake.lock": lock_text(
                {"shared": "shared", "tool": "tool"},
                {
                    "shared": node("shared", first, {"extra": ["tool"], "leaf": "leaf"}, "master"),
                    "leaf": leaf_node,
                    "tool": node("leaf", tool),
                },
            ),
        },
    )
    push("consumer")
    nix_accepts("tool leaf base")
    note("Nix accepts the hand-made first lock")

    # Two changes developed in parallel, each in both repositories.
    changes = {}
    for name in ("one", "two"):
        branch("shared", name)
        rev = commit("shared", {f"parts/{name}": ""})
        push("shared")
        branch("consumer", name)
        write("consumer", {f"uses-{name}": ""})
        run("lock-entry", "write", "--input", "shared", "--repo", work / "shared",
            "--rev", rev, "--lock", work / "consumer" / "flake.lock")
        run("lock-entry", "check", "--input", "shared", "--repo", work / "shared",
            "--lock", work / "consumer" / "flake.lock")
        commit("consumer", {})
        push("consumer")
        below = propose("shared", name)
        above = propose("consumer", name)
        depend("consumer", above, "shared", below)
        changes[name] = (below, above)
    plain = subprocess.run(
        ["git", "merge-tree", "--write-tree", "origin/one", "origin/two"],
        cwd=work / "consumer",
        capture_output=True,
    )
    assert plain.returncode == 1, "the two locks merge without the driver too"
    note("without the driver, git finds a conflict between the two consumer changes")

    if demo:
        print(f"ready: {url}/{OWNER}, as owner with {PASSWORD}", flush=True)
        signal.pause()

    one, two = changes["one"], changes["two"]
    blocked("consumer", one[1])
    note("an open dependency in another repository blocks the merge")
    merge("shared", one[0])
    assert checks_with_driver("consumer") == 0
    merge("consumer", one[1])
    # The driver accepts the second change although the shared commit it locks
    # has not landed. Until the conflict check has run again, Forgejo shows the
    # result from before the merge.
    until("the conflict check runs again", lambda: checks_with_driver("consumer") or None)
    wait_mergeable("consumer", two[1])
    note("the second consumer change has no conflict before its shared change landed")
    blocked("consumer", two[1])
    merge("shared", two[0])
    merge("consumer", two[1])
    git("consumer", "switch", "-q", "--detach", "origin/master")
    lock = json.loads((work / "consumer" / "flake.lock").read_text())
    assert lock["nodes"]["shared"]["locked"]["rev"] == tip("shared")
    assert (work / "consumer" / "uses-one").exists() and (work / "consumer" / "uses-two").exists()
    add_source("shared", tip("shared"))
    nix_accepts("tool leaf base one two")
    note("both landed; the lock is at the tip of shared's master, and Nix accepts it")

    # A lock whose hash is not the commit's, against a master that moved.
    branch("consumer", "wrong", "origin/one")
    text = git("consumer", "show", "HEAD:flake.lock")
    good = json.loads(text)["nodes"]["shared"]["locked"]["narHash"]
    commit("consumer", {"flake.lock": text.replace(good, "sha256-" + "A" * 43 + "=") + "\n"})
    push("consumer")
    wrong = propose("consumer", "wrong")
    conflicts("consumer", wrong)
    note("a wrong hash in a changed lock is a conflict")

    # A merge request on top of another.
    branch("shared", "lower")
    commit("shared", {"parts/lower": ""})
    push("shared")
    branch("shared", "upper", "HEAD")
    commit("shared", {"parts/upper": ""})
    push("shared")
    lower = propose("shared", "lower")
    upper = propose("shared", "upper", base="lower")
    depend("shared", upper, "shared", lower)
    blocked("shared", upper)
    note("the upper merge request of a stack waits for the lower one")
    merge("shared", lower, delete_branch=True)
    until(
        "the upper merge request targets master",
        lambda: pull("shared", upper)["base"]["ref"] == "master" or None,
    )
    assert pull("shared", upper)["state"] == "open"
    note("merging the lower one and deleting its branch retargets the upper one to master")
    merge("shared", upper)
    assert "parts/upper" in git("shared", "ls-tree", "-r", "--name-only", "origin/master")


def nix_accepts(value):
    """Evaluates the consumer with its lock as it is, and checks that Nix
    would write the very same lock."""
    path = work / "consumer"
    before = (path / "flake.lock").read_bytes()
    flake = f"git+file://{path}"
    assert run("nix", "eval", "--raw", "--no-update-lock-file", f"{flake}#value") == value
    run("nix", "flake", "lock", flake)
    assert (path / "flake.lock").read_bytes() == before, "Nix rewrote the lock"


print(run("forgejo", "--version"), flush=True)
log = open(top / "forgejo.log", "w")
forgejo("migrate")
server = subprocess.Popen(
    ["forgejo", "--config", top / "app.ini", "web"], stdout=log, stderr=log
)
try:
    until("Forgejo answers", up)
    # Forgejo's hooks start with /usr/bin/env, which a Nix build does not have.
    if not Path("/usr/bin/env").exists():
        hooks = [h for h in (data / "data/home/hooks").rglob("*") if h.is_file()]
        assert hooks, "Forgejo's hooks are elsewhere"
        for hook in hooks:
            text = hook.read_text()
            hook.write_text(text.replace("#!/usr/bin/env", f"#!{shutil.which('env')}", 1))
    forgejo("admin", "user", "create", "--admin", "--username", "owner",
            "--email", "owner@example.org", "--password", PASSWORD, "--must-change-password=false")
    token = forgejo("admin", "user", "generate-access-token", "--username", "owner",
                    "--scopes", "all", "--raw").splitlines()[-1]
    api("POST", "/orgs", {"username": OWNER})
    scenario()
except BaseException:
    log.flush()
    sys.stderr.write((top / "forgejo.log").read_text()[-8000:])
    raise
finally:
    server.terminate()
    server.wait()
# Nix makes its store read-only.
subprocess.run(["chmod", "-R", "u+w", store], check=False)
shutil.rmtree(top)
print("ok")
