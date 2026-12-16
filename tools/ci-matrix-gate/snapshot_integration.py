"""Exercise the snapshot handoff with synthetic Git refs and both wrapped Nix clients."""

import json
import os
import runpy
import shutil
import threading
from copy import deepcopy
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

HERE = Path(__file__).resolve().parent
SYSTEM = "x86_64-linux"
PUBLIC_REPOS = "https://forgejo.lynx-lizard.ts.net/binarin"


def exercise_snapshot(work, common, swl, base_env, run, evaluate, *, ncf=None):
    work.mkdir()
    forge = work / "forge"
    forge.mkdir()
    seed = work / "stacked-seed"
    producer, worker = work / "stacked-producer", work / "stacked-worker"
    seed.mkdir()
    os.chdir(seed)
    env = dict(base_env, GIT_CONFIG_GLOBAL=str(work / "fixture-gitconfig"))
    env.pop("SWL_FORGE_GIT", None)
    env["RUNNER_TEMP"] = str(work)

    def git(*args, cwd=None):
        return run("git", *args, cwd=cwd, env=env)

    def commit(repo, message):
        git("add", "-A", cwd=repo)
        git("commit", "-qm", message, cwd=repo)
        return git("rev-parse", "HEAD", cwd=repo)

    git("config", "--global", "user.name", "CI Matrix Fixture")
    git("config", "--global", "user.email", "ci-matrix-fixture@example.invalid")
    git("config", "--global", "commit.gpgsign", "false")
    git(
        "config",
        "--global",
        f"url.{forge.as_uri()}/.insteadOf",
        f"{PUBLIC_REPOS}/matrix-gate-",
    )
    git("init", "-q")
    leaf, stack = forge / "leaf", forge / "stack"
    for repo in (leaf, stack):
        git("init", "-q", "-b", "master", repo)
    versions = {}

    def write_leaf(marker):
        (leaf / "flake.nix").write_text(f'''{{
          inputs.back.follows = "";
          outputs = {{ self, ... }}: {{ value = "{marker}"; }};
        }}\n''')
        return commit(leaf, marker)

    def write_stack(marker, extra_input=""):
        (stack / "flake.nix").write_text(f'''{{
          inputs.leaf.url = "git+{PUBLIC_REPOS}/matrix-gate-leaf?rev={leaf_base}";
          {extra_input}
          outputs = {{ self, leaf, ... }}: {{ value = "{marker}-" + leaf.value; }};
        }}\n''')

    leaf_base = write_leaf("leaf-base")
    write_stack("stack-base")
    git("add", "flake.nix", cwd=stack)
    run("nix", "flake", "lock", cwd=stack, env=env)
    stack_base = commit(stack, "stack-base")
    write_stack("stack-pinned")
    stack_pin, leaf_pin = commit(stack, "stack-pinned"), write_leaf("leaf-pinned")
    for repo, mr, pin in ((stack, 1, stack_pin), (leaf, 2, leaf_pin)):
        git("update-ref", f"refs/pull/{mr}/head", pin, cwd=repo)
        versions[f"/api/v1/repos/binarin/matrix-gate-{repo.name}/pulls/{mr}"] = (
            mr,
            pin,
        )

    Path("flake.nix").write_text(
        (HERE / "snapshot-fixture.nix")
        .read_text()
        .replace("@common@", f"path:{common}")
        .replace("@stack@", f"git+{PUBLIC_REPOS}/matrix-gate-stack?rev={stack_base}")
    )
    git("add", "flake.nix")
    run("nix", "flake", "lock", env=env)
    Path("swl.toml").write_text("""[inputs.stack]
repo = "matrix-gate-stack"
mr = 1

[inputs."stack/leaf"]
repo = "matrix-gate-leaf"
mr = 2
""")
    if ncf is not None:
        Path(".gitattributes").write_text("*.jwe filter=git-crypt diff=git-crypt\n")
        Path("demo.jwe").write_bytes(b"\0GITCRYPT\0harmless fixture")
    head = commit(seed, "Stacked PR")
    for checkout in (producer, worker):
        git("clone", "-q", "--depth", "1", seed.as_uri(), checkout)
        git("checkout", "-q", "--detach", head, cwd=checkout)
    os.chdir(producer)
    lock_before = Path("flake.lock").read_bytes()
    queried = []

    class Pulls(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def do_GET(self):
            queried.append(self.path)
            if self.path not in versions:
                self.send_error(404)
                return
            mr, rev = versions[self.path]
            self.send_response(200)
            self.end_headers()
            self.wfile.write(
                json.dumps(
                    {"number": mr, "state": "open", "head": {"sha": rev}}
                ).encode()
            )

    snapshot = work / "snapshot.json"
    with ThreadingHTTPServer(("127.0.0.1", 0), Pulls) as server:
        resolver = threading.Thread(target=server.serve_forever)
        resolver.start()
        env["SWL_FORGE_API"] = f"http://127.0.0.1:{server.server_port}/api/v1"
        try:
            snapshot.write_text(run(swl, "ci", "snapshot", env=env))
        finally:
            server.shutdown()
            resolver.join()
    assert sorted(queried) == sorted(versions), queried
    captured = json.loads(snapshot.read_text())
    assert captured == {
        "version": 1,
        "checkout": head,
        "inputs": [
            {
                "path": path,
                "repo": f"matrix-gate-{repo}",
                "mr": mr,
                "rev": versions[f"/api/v1/repos/binarin/matrix-gate-{repo}/pulls/{mr}"][
                    1
                ],
            }
            for path, repo, mr in (("stack", "stack", 1), ("stack/leaf", "leaf", 2))
        ],
    }

    # Advance both refs before installing the snapshot in either checkout.
    leaf_next = write_leaf("leaf-next")
    write_stack("stack-next")
    stack_next = commit(stack, "stack-next")
    git("update-ref", "refs/pull/1/head", stack_next, cwd=stack)
    git("update-ref", "refs/pull/2/head", leaf_next, cwd=leaf)

    def install(file, checkout):
        register = work / "snapshot-path"
        register.unlink(missing_ok=True)
        run(
            swl,
            "ci",
            "env",
            "--snapshot",
            file,
            cwd=checkout,
            env=dict(env, GITHUB_PATH=str(register)),
        )
        bin_dir = register.read_text().strip()
        assert all(Path(bin_dir, name).is_file() for name in ("nix", "determinate-nix"))
        return bin_dir

    frozen = install(snapshot, producer)
    downstream = install(snapshot, worker)
    if ncf is not None:
        for checkout in (producer, worker):
            run(ncf, "ci", "fake-unlock", cwd=checkout, env=env)
            run(
                ncf, "ci", "verify-pr-fixture", "--stacked", head, cwd=checkout, env=env
            )
    installable = f".#ciMatrix.{SYSTEM}.package-frozen"
    locked = ["--no-update-lock-file", "--no-write-lock-file"]

    def leaf_inputs(graph):
        nodes = graph["nodes"]
        stack_node = nodes[nodes[graph["root"]]["inputs"]["stack"]]
        return nodes[stack_node["inputs"]["leaf"]]["inputs"]

    committed_lock = json.loads(lock_before)
    assert leaf_inputs(committed_lock)["back"] == ["stack"]

    def wrapped(bin_dir):
        return dict(env, PATH=f"{bin_dir}:{env['PATH']}")

    labels = json.loads(
        run(
            "nix",
            "eval",
            *locked,
            "--json",
            f".#ciMatrixLabels.{SYSTEM}",
            env=wrapped(frozen),
        )
    )
    paths = {
        run(
            client,
            "build",
            *locked,
            "--print-out-paths",
            "--no-link",
            installable,
            cwd=worker,
            env=wrapped(downstream),
        )
        for client in ("nix", "determinate-nix")
    }
    (out,) = paths
    value = "stack-pinned-leaf-pinned/leaf-pinned"
    if ncf is not None:
        value += "/" + Path("demo.jwe").read_text()
    assert Path(out).read_text() == value + "\n"

    def gate(file=snapshot, bin_dir=None, **kwargs):
        return evaluate(
            labels,
            fixture=ncf is not None,
            snapshot=file,
            **(wrapped(bin_dir or frozen) | kwargs),
        )

    misses, calls, slot = gate()
    assert misses == labels[1:], (misses, calls)
    assert {str(p.resolve()) for p in (slot / "ci-matrix-hits").iterdir()} == paths
    assert any(c[:3] == ["ci-gcroot", "nix", "--name"] for c in calls), calls
    assert {c[0] for c in calls if c[1:3] == ["flake", "metadata"]} == {
        "nix",
        "determinate-nix",
    }

    # Put the bad path in both graphs so the equality check alone would pass.
    frozen_lock = json.loads(
        run("nix", "flake", "metadata", "--json", *locked, ".", env=wrapped(frozen))
    )["locks"]
    helper = runpy.run_path(str(HERE / "ci-matrix-gate.py"))
    pins = helper["snapshot_inputs"](head, snapshot)
    for back in (["stack", "leaf", "back"], ["missing"]):
        effective, committed = deepcopy(frozen_lock), deepcopy(committed_lock)
        for graph in (effective, committed):
            leaf_inputs(graph)["back"] = back
        try:
            helper["prove_snapshot_graph"](effective, committed, pins)
        except helper["Fallback"] as exc:
            assert str(exc) == "swl_snapshot_graph", exc
        else:
            raise AssertionError(f"bad follows path accepted: {back}")

    assert gate(file=None, failure="fallback (unsupported_swl_toml)")[0] == labels
    if ncf is not None:
        (ifd,) = (slot / "ci-matrix-manifest").glob("ifd-*")
        assert ifd.read_text() == "true"
        manifest_call = next(
            c for c in calls if c[0] == "determinate-nix" and "eval" in c
        )
        manifest = json.loads(run(*manifest_call, env=env))
        for repo, bin_dir in ((producer, frozen), (worker, downstream)):
            for client in ("nix", "determinate-nix"):
                match = json.loads(
                    run(
                        client,
                        "eval",
                        *locked,
                        "--json",
                        installable,
                        "--apply",
                        "drv: { inherit (drv) drvPath; path = drv.outPath; }",
                        cwd=repo,
                        env=wrapped(bin_dir),
                    )
                )
                metadata = json.loads(
                    run(
                        client,
                        "flake",
                        "metadata",
                        *locked,
                        "--json",
                        ".",
                        cwd=repo,
                        env=wrapped(bin_dir),
                    )
                )
                assert manifest["sourcePath"] == metadata["path"]
                assert manifest["entries"]["package-frozen"] == {
                    "drvPath": match["drvPath"],
                    "outputs": {"out": match["path"]},
                }
        misses, calls, _ = gate(
            failure="fallback (nixos_config_pr_fixture)", FIXTURE_WRONG_SOURCE=common
        )
        assert misses == labels and not any(c[0] == "ci-gcroot" for c in calls), calls
    assert gate(work / "missing.json", failure="fallback (local_io)")[0] == labels

    def write_snapshot(name, checkout=head, inputs=None, version=1):
        path = work / name
        path.write_text(
            json.dumps(
                {
                    "version": version,
                    "checkout": checkout,
                    "inputs": captured["inputs"] if inputs is None else inputs,
                }
            )
        )
        return path

    fake = write_snapshot("fake.json", checkout="1" * 40)
    assert gate(fake, failure="fallback (invalid_swl_snapshot)")[0] == labels
    fake = write_snapshot("fake.json", version=2)
    assert gate(fake, failure="fallback (invalid_swl_snapshot)")[0] == labels
    root, nested = captured["inputs"]
    for inputs in (
        [root],
        [nested, nested],
        [root, dict(nested, path="stack/bad")],
        [root, dict(nested, repo="wrong")],
        [root, dict(nested, mr=11)],
        [root, dict(nested, url="https://example.invalid/")],
        [root, dict(nested, rev="1234")],
    ):
        fake = write_snapshot("fake.json", inputs=inputs)
        assert gate(fake, failure="fallback (invalid_swl_snapshot)")[0] == labels
    latest = write_snapshot(
        "latest.json", inputs=[dict(root, rev=stack_next), dict(nested, rev=leaf_next)]
    )
    latest_bin = install(latest, producer)
    assert (
        gate(bin_dir=latest_bin, failure="fallback (swl_snapshot_pin_mismatch)")[0]
        == labels
    )
    assert (
        gate(PATH=env["PATH"], failure="fallback (swl_snapshot_pin_mismatch)")[0]
        == labels
    )
    # Keep stock frozen but swap the Determinate wrapper to the moved refs.
    shutil.copyfile(
        Path(latest_bin, "determinate-nix"), Path(frozen, "determinate-nix")
    )
    assert gate(failure="fallback (swl_snapshot_parity)")[0] == labels
    frozen = install(snapshot, producer)

    # Agreement between the clients is not enough: adding a follows edge
    # creates a new cycle, not an override of a locked fetch record.
    write_stack("stack-follows", 'inputs.alias.follows = "";')
    stack_follows = commit(stack, "stack-follows")
    git("update-ref", "refs/pull/1/head", stack_follows, cwd=stack)
    changed = write_snapshot(
        "changed-graph.json", inputs=[dict(root, rev=stack_follows), nested]
    )
    changed_bin = install(changed, producer)
    stock, det = [
        json.loads(
            run(
                client,
                "flake",
                "metadata",
                "--json",
                *locked,
                ".",
                env=wrapped(changed_bin),
            )
        )["locks"]
        for client in ("nix", "determinate-nix")
    ]
    assert stock == det
    stack_node = stock["nodes"][stock["nodes"][stock["root"]]["inputs"]["stack"]]
    assert stack_node["inputs"]["alias"] == ["stack"]
    misses, calls, _ = gate(
        changed, changed_bin, failure="fallback (swl_snapshot_graph_changed)"
    )
    assert misses == labels and not any(c[0] == "ci-gcroot" for c in calls), calls

    assert (
        gate(
            bin_dir=frozen,
            failure="fallback (swl_snapshot_metadata)",
            FIXTURE_FAIL_METADATA="1",
        )[0]
        == labels
    )
    unavailable = write_snapshot(
        "unavailable.json", inputs=[root, dict(nested, rev="9" * 40)]
    )
    assert (
        gate(
            unavailable,
            bin_dir=install(unavailable, producer),
            failure="fallback (swl_snapshot_metadata)",
        )[0]
        == labels
    )
    if ncf is not None:

        def fixture_fallback():
            misses, calls, _ = gate(failure="fallback (nixos_config_pr_fixture)")
            assert misses == labels and not calls

        for name in ("demo.jwe", "flake.nix", "swl.toml", "flake.lock"):
            path = Path(name)
            before = path.read_bytes()
            path.write_bytes(before + b"\n")
            fixture_fallback()
            path.write_bytes(before)
        Path("extra").touch()
        fixture_fallback()
        Path("extra").unlink()
        # A regular worktree copy with the right bytes is not sufficient if the
        # index, instead of HEAD, is what Nix would consider tracked.
        git("rm", "--cached", "swl.toml")
        fixture_fallback()
        git("restore", "--staged", "swl.toml")

        run(
            "nix",
            "build",
            *locked,
            "--no-link",
            f".#ciMatrix.{SYSTEM}.nixos-config-leak",
            cwd=worker,
            env=wrapped(downstream),
        )
        assert gate(failure="source leak")[0] is None
    else:
        Path("flake.nix").write_text(Path("flake.nix").read_text() + "\n")
        assert gate(bin_dir=frozen, failure="fallback (checkout_mismatch)")[0] == labels
        git("restore", "flake.nix")
    assert (
        Path("flake.lock").read_bytes()
        == (worker / "flake.lock").read_bytes()
        == lock_before
    )
    assert git("status", "--porcelain", "--untracked-files=no") == (
        "M demo.jwe" if ncf is not None else ""
    )
