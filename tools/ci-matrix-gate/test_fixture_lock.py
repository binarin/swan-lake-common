"""Run the gate in its nixos-config mode over lock graphs, with stand-in tools.

The stand-ins report every matrix entry as built, so an entry stays in the
matrix only when the gate refuses the graph.
"""

import json
import os
import subprocess
import sys
import tempfile
from copy import deepcopy
from pathlib import Path

GATE = Path(__file__).resolve().with_name("ci-matrix-gate.py")
FORGE = "https://forgejo.lynx-lizard.ts.net/binarin/"
GITHUB = {
    "common": "swan-lake-common",
    "zwanenzang": "zwanenzang",
    "other": "other",
}
SOURCE = "/nix/store/" + "0" * 32 + "-source"
DRV = "/nix/store/" + "1" * 32 + "-entry.drv"
OUT = "/nix/store/" + "2" * 32 + "-entry"
CHECKER_DRV = "/nix/store/" + "3" * 32 + "-checker.drv"
LABELS = [{"name": "package-built", "label": "p:built"}]

TOOLS = f"""
import json, os, sys
from pathlib import Path

name, args = Path(sys.argv[0]).name, sys.argv[1:]
env = os.environ
if name == "ncf":
    print("0" * 64)
elif name == "checker" or name == "nix-store":
    pass
elif name == "ci-gcroot" and args[0] == "build":
    print({OUT!r})
elif name == "ci-gcroot":
    print(json.dumps({{
        "version": 1, "system": "x86_64-linux", "commit": env["COMMIT"],
        "sourcePath": {SOURCE!r}, "dirtyRev": env["COMMIT"] + "-dirty",
        "entries": {{"package-built": {{"drvPath": {DRV!r}, "outputs": {{"out": {OUT!r}}}}}}},
    }}))
elif args == ["--version"]:
    print("nix (Determinate Nix 3.25.0) 2.35.6" if name == "determinate-nix" else "nix (Nix) 2.35.6")
elif args[:2] == ["flake", "metadata"]:
    # The gate calls the alternate client as nix, through a link.
    alternate = Path(sys.argv[0]).resolve().name == "determinate-nix"
    lock = env["ALTERNATE_LOCK"] if alternate else env["LOCK"]
    print(json.dumps({{
        "path": {SOURCE!r}, "dirtyRevision": env["COMMIT"] + "-dirty", "locks": json.loads(lock),
    }}))
elif args[:2] == ["derivation", "show"]:
    print(json.dumps({{{DRV!r}: {{"outputs": {{"out": {{"path": {OUT!r}}}}}}}}}))
elif args[0] == "eval":
    print(json.dumps({{
        "type": "app", "program": env["CHECKER"],
        "context": {{{CHECKER_DRV!r}: {{"outputs": ["out"]}}}},
    }}))
else:
    sys.exit(f"unexpected call: {{name}} {{args}}")
"""


def nar_hash(char):
    return f"sha256-{char * 43}="


def committed_lock():
    nodes = {
        name: {
            "locked": {
                "type": "github",
                "owner": "binarin",
                "repo": repo,
                "rev": str(i) * 40,
                "narHash": nar_hash(str(i)),
                "lastModified": i,
            },
            "original": {"type": "github", "owner": "binarin", "repo": repo},
        }
        for i, (name, repo) in enumerate(GITHUB.items(), 1)
    }
    nodes["common"]["inputs"] = {"zwanenzang": "zwanenzang"}
    nodes["root"] = {"inputs": {"common": "common", "other": "other"}}
    return {"nodes": nodes, "root": "root", "version": 7}


def from_forge(lock, *names):
    lock = deepcopy(lock)
    for name in names:
        locked = lock["nodes"][name]["locked"]
        del locked["owner"]
        repo = locked.pop("repo")
        locked |= {
            "type": "git",
            "url": FORGE + repo,
            "ref": "refs/heads/master",
            "shallow": True,
        }
    return lock


def changed(lock, name, **fields):
    lock = deepcopy(lock)
    lock["nodes"][name]["locked"] |= fields
    return lock


def main(work):
    tools = work / "bin"
    tools.mkdir()
    for name in (
        "nix",
        "determinate-nix",
        "nix-store",
        "ci-gcroot",
        "ncf",
        "checker",
    ):
        tool = tools / name
        tool.write_text(f"#!{sys.executable}\n{TOOLS}")
        tool.chmod(0o755)
    projection = work / "projection.nix"
    projection.write_text("drv: drv")
    env = os.environ | {
        "PATH": f"{tools}:{os.environ['PATH']}",
        "CHECKER": str(tools / "checker"),
    }

    def checkout(name, lock):
        repo = work / name
        repo.mkdir()
        (repo / "flake.lock").write_text(json.dumps(lock))
        for args in (
            ["init", "-q"],
            ["add", "flake.lock"],
            [
                "-c",
                "user.name=fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-qm",
                "fixture",
            ],
        ):
            subprocess.run(["git", *args], cwd=repo, check=True)
        return repo

    def case(name, repo, lock, *, suppressed=False, alternate=None, reason=None):
        commit = subprocess.check_output(
            ["git", "rev-parse", "HEAD"], cwd=repo, text=True
        ).strip()
        result = subprocess.run(
            [
                sys.executable,
                GATE,
                "--projection",
                projection,
                "--checker",
                tools / "checker",
                "--checker-drv",
                CHECKER_DRV,
                "--nixos-config-pr-fixture",
                commit,
            ],
            cwd=repo,
            env=env
            | {
                "COMMIT": commit,
                "LOCK": json.dumps(lock),
                "ALTERNATE_LOCK": json.dumps(alternate or lock),
            },
            input=json.dumps(LABELS),
            capture_output=True,
            text=True,
            check=False,
        )
        expected, log = [], "skipped=1 queued=0"
        if not suppressed:
            expected = LABELS
            log = f"fallback ({reason or 'fixture_source_metadata'})"
        assert result.returncode == 0, (name, result)
        assert json.loads(result.stdout) == expected, (name, result)
        assert log in result.stderr, (name, result)
        print(f"passed: {name}")

    committed = committed_lock()
    repo = checkout("checkout", committed)
    ours = from_forge(committed, "common", "zwanenzang")

    case("as committed", repo, committed, suppressed=True)
    case("common and zwanenzang from the forge", repo, ours, suppressed=True)

    url = FORGE + "swan-lake-common"
    for name, lock in {
        "another host": changed(
            ours, "common", url="https://example.invalid/binarin/swan-lake-common"
        ),
        "another scheme": changed(
            ours, "common", url=url.replace("https://", "http://")
        ),
        "another owner": changed(
            ours, "common", url=url.replace("/binarin/", "/someone/")
        ),
        "another repo": changed(ours, "common", url=FORGE + "zwanenzang"),
        "a longer repo name": changed(ours, "common", url=url + "-2"),
        "a url with a query": changed(ours, "common", url=url + "?dir=x"),
        "a test merge": changed(
            ours,
            "common",
            url="file:///tmp/common",
            rev="9" * 40,
            narHash=nar_hash("9"),
        ),
        "another rev": changed(ours, "common", rev="9" * 40),
        "another narHash": changed(ours, "common", narHash=nar_hash("9")),
        "another time": changed(ours, "common", lastModified=9),
        "a subdirectory": changed(ours, "common", dir="x"),
        "submodules": changed(ours, "common", submodules=True),
        "another rev of zwanenzang": changed(ours, "zwanenzang", rev="9" * 40),
        "another narHash of zwanenzang": changed(
            ours, "zwanenzang", narHash=nar_hash("9")
        ),
        "a third input from the forge": from_forge(ours, "other"),
        "only another input from the forge": from_forge(committed, "other"),
        "a third input at another rev": changed(ours, "other", rev="9" * 40),
    }.items():
        case(name, repo, lock)

    lock = deepcopy(ours)
    del lock["nodes"]["common"]["locked"]["narHash"]
    case("no narHash", repo, lock)
    for field, value in (("original", {"type": "indirect"}), ("flake", False)):
        lock = deepcopy(ours)
        lock["nodes"]["common"][field] = value
        case(f"another {field}", repo, lock)
    lock = deepcopy(ours)
    lock["nodes"]["common"]["inputs"]["zwanenzang"] = ["other"]
    case("zwanenzang follows something else in the effective graph", repo, lock)
    lock = deepcopy(ours)
    lock["nodes"]["extra"] = lock["nodes"]["other"]
    case("a new node", repo, lock)
    case("no graph", repo, None)
    case(
        "the clients disagree",
        repo,
        ours,
        alternate=committed,
        reason="fixture_source_mismatch",
    )

    follows = committed_lock()
    follows["nodes"]["common"]["inputs"]["zwanenzang"] = ["zwanenzang"]
    follows["nodes"]["root"]["inputs"]["zwanenzang"] = "zwanenzang"
    repo = checkout("follows", follows)
    case(
        "zwanenzang follows another input, only common from the forge",
        repo,
        from_forge(follows, "common"),
        suppressed=True,
    )
    case(
        "zwanenzang follows another input, which comes from the forge",
        repo,
        from_forge(follows, "common", "zwanenzang"),
    )

    foreign = changed(committed_lock(), "common", owner="someone")
    repo = checkout("foreign", foreign)
    case("common locked from another owner", repo, from_forge(foreign, "common"))


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="ci-matrix-gate-lock-") as temporary:
        main(Path(temporary))
    print("ci-matrix-gate fixture lock test passed")
