"""Exercise the packaged gate with real clients, ci-gcroot and a local daemon."""

import argparse
import json
import os
import shutil
import subprocess
import sys
import tempfile
import uuid
from pathlib import Path

from snapshot_integration import exercise_snapshot

HERE = Path(__file__).resolve().parent
SYSTEM = "x86_64-linux"


def run(*args, **kwargs):
    return subprocess.run(
        args, text=True, check=True, stdout=subprocess.PIPE, **kwargs
    ).stdout.strip()


def main(work, ncf, swl):
    for var in ("GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_COMMON_DIR"):
        if var in os.environ:
            sys.exit(f"unset {var} before running the fixture")
    real_tools = {
        name: shutil.which(name)
        for name in ("nix", "nix-store", "determinate-nix", "ci-gcroot")
    }
    for name, executable in real_tools.items():
        if not executable:
            sys.exit(f"fixture requires {name} on PATH")
    os.environ["NIX_REMOTE"] = "daemon"
    common = json.loads(
        run("nix", "flake", "prefetch", "--json", "--out-link", work / "common", ".")
    )["storePath"]
    helper = run(
        "nix",
        "build",
        ".#ci-matrix-gate",
        "--no-update-lock-file",
        "--no-write-lock-file",
        "--print-out-paths",
        "--out-link",
        work / "helper",
    )
    gate = Path(helper, "bin", "ci-matrix-gate")

    checkout = work / "fixture"
    checkout.mkdir()
    os.chdir(checkout)
    run("git", "init", "-q")
    run("git", "config", "user.name", "CI Matrix Fixture")
    run("git", "config", "user.email", "ci-matrix-fixture@example.invalid")
    run("git", "config", "commit.gpgsign", "false")
    Path("flake.nix").write_text(
        (HERE / "fixture.nix")
        .read_text()
        .replace("@common@", f"path:{common}")
        .replace("@nonce@", uuid.uuid4().hex)
    )
    run("git", "add", "flake.nix")
    # This is a throwaway fixture repo, not the workspace's lock file.
    run("nix", "flake", "lock")
    run("git", "add", "flake.lock")

    trace = work / "trace.jsonl"
    wrappers = work / "bin"
    wrappers.mkdir()
    for name, executable in real_tools.items():
        wrapper = wrappers / name
        wrapper.write_text(f"""#!{sys.executable}
import json, os, subprocess, sys
args = sys.argv[1:]
with open({str(trace)!r}, "a") as trace:
    trace.write(json.dumps([{name!r}, *args]) + "\\n")
if os.environ.get("FIXTURE_FAIL_METADATA") and args[:2] == ["flake", "metadata"]:
    sys.exit(22)
if os.environ.get("FIXTURE_OVERRIDE") and {name!r} == "nix" and args[:2] == ["flake", "metadata"]:
    args.extend(["--override-input", "common", os.environ["FIXTURE_OVERRIDE"]])
if os.environ.get("FIXTURE_WRONG_SOURCE") and args[:2] == ["flake", "metadata"]:
    data = json.loads(subprocess.check_output([{executable!r}, *args]))
    data["path"] = os.environ["FIXTURE_WRONG_SOURCE"]
    print(json.dumps(data))
    sys.exit(0)
if os.environ.get("FIXTURE_MUTATE") and {name!r} == "determinate-nix" and "eval" in args:
    with open("entries.json", "a") as changed:
        changed.write(" ")
if os.environ.get("FIXTURE_FAIL_ROOT") and {name!r} == "ci-gcroot" and args[0] == "build":
    sys.exit(22)
if os.environ.get("FIXTURE_FAIL_CLOSURE") and {name!r} == "nix-store" and "-qR" in args:
    sys.exit(1)
# A workspace's nix shim must find stock nix, not this tracing wrapper again.
if {name!r} == "nix":
    os.environ["PATH"] = {os.environ["PATH"]!r}
os.execv({executable!r}, [{executable!r}, *args])
""")
        wrapper.chmod(0o755)
    env = dict(
        os.environ,
        PATH=f"{wrappers}:{os.environ['PATH']}",
        CI_GCROOT_DIR=str(work / "roots"),
        GITHUB_REF="refs/pull/1/head",
        GITHUB_REPOSITORY="fixture/ci-matrix",
        CI_GCROOT_EVAL_CACHE="off",
    )
    env.pop("CI_GCROOT_METRICS_URL", None)
    next_id = 0

    def select(*entries):
        Path("entries.json").write_text(json.dumps(entries))
        run("git", "add", "entries.json")
        run("git", "commit", "-qm", "Select matrix entries")
        return json.loads(run("nix", "eval", "--json", f".#ciMatrixLabels.{SYSTEM}"))

    def build(entry):
        return set(
            run(
                "nix",
                "build",
                "--print-out-paths",
                "--out-link",
                work / entry,
                f".#ciMatrix.{SYSTEM}.{entry}",
            ).splitlines()
        )

    def evaluate(
        labels, *, failure=None, commit=None, fixture=False, snapshot=None, **extra_env
    ):
        nonlocal next_id
        next_id += 1
        trace.write_text("")
        flags = ["--nixos-config-pr-fixture"] if fixture else []
        if snapshot is not None:
            flags.extend(["--swl-snapshot", snapshot])
        invocation = subprocess.run(
            [gate, *flags, commit or run("git", "rev-parse", "HEAD")],
            text=True,
            input=json.dumps(labels),
            capture_output=True,
            check=False,
            env=dict(env, GITHUB_RUN_ID=str(next_id), **extra_env),
        )
        print(invocation.stderr, end="")
        assert invocation.returncode == (3 if failure == "source leak" else 0), (
            invocation
        )
        if failure:
            assert failure in invocation.stderr, invocation
        calls = [json.loads(line) for line in trace.read_text().splitlines()]
        slot = work / "roots" / "mr" / str(next_id) / "ci-matrix"
        misses = json.loads(invocation.stdout) if invocation.returncode == 0 else None
        return misses, calls, slot

    default, meta, explicit = "package-default", "package-meta", "package-explicit"
    multi, cold, ifd = "package-multi", "package-cold", "package-ifd"
    labels = select(default, meta, explicit, multi, cold)
    out, dev = build(default), build(meta)
    assert len(out) == len(dev) == 1 and out.isdisjoint(dev)
    assert build(explicit) == dev and build(multi) == out | dev
    misses, calls, slot = evaluate(labels)
    assert misses == labels[3:], (labels, misses)
    assert {
        str(link.resolve()) for link in (slot / "ci-matrix-hits").iterdir()
    } == out | dev
    root_calls = [c for c in calls if c[:2] == ["ci-gcroot", "build"]]
    assert root_calls == [
        [
            "ci-gcroot",
            "build",
            *sorted(out | dev),
            "--name",
            "ci-matrix-hits",
            "--print-out-paths",
            "--store",
            "daemon",
            "--offline",
            "--max-jobs",
            "0",
            "--option",
            "builders",
            "",
            "--option",
            "substitute",
            "false",
        ]
    ], calls
    (stock_build,) = [c for c in calls if c[0] == "nix" and "build" in c]
    assert {p for p in stock_build if p.startswith("/nix/store/")} == out | dev, calls
    assert (
        sum(
            c[:2] == ["nix-store", "--store"] and "--check-validity" in c for c in calls
        )
        == 1
    ), calls
    assert sum(c[:3] == ["nix", "derivation", "show"] for c in calls) == 1, calls
    (stock_eval,) = [c for c in calls if c[:2] == ["nix", "eval"]]
    assert f".#apps.{SYSTEM}.check-no-flake-source-leak" in stock_eval, calls
    (det_eval,) = [c for c in calls if c[0] == "determinate-nix" and "eval" in c]
    assert (
        det_eval[det_eval.index("eval-cores") + 1] == "4"
        and f".#ciMatrix.{SYSTEM}" in det_eval
    ), calls

    labels = select(explicit, default)
    assert evaluate(labels)[0] == []
    assert (
        evaluate(labels, failure="fallback (hit_roots)", FIXTURE_FAIL_ROOT="1")[0]
        == labels
    )
    assert (
        evaluate(labels, failure="fallback (checkout_mismatch)", commit="0" * 40)[0]
        == labels
    )
    assert evaluate(labels[:1], failure="fallback (invalid_manifest)")[0] == labels[:1]
    Path("swl.toml").symlink_to("missing-override")
    misses, calls, _ = evaluate(labels, failure="fallback (unsupported_swl_toml)")
    assert misses == labels and not calls
    Path("swl.toml").unlink()

    labels = select(default, ifd)
    misses, calls, slot = evaluate(labels)
    assert misses == labels[1:]  # the IFD output was built, not the matrix entry
    ifd_links = list((slot / "ci-matrix-manifest").glob("ifd-*"))
    assert len(ifd_links) == 1 and ifd_links[0].read_text() == "true", (
        ifd_links,
        calls,
    )
    build(ifd)
    labels = select(default, "package-forged")
    assert evaluate(labels, failure="fallback (output_mismatch)")[0] == labels

    labels = select(default, "nixos-config-leak")
    build("nixos-config-leak")
    assert (
        evaluate(
            labels,
            failure="fallback (closure_check_unavailable)",
            FIXTURE_FAIL_CLOSURE="1",
        )[0]
        == labels
    )
    assert evaluate(labels, failure="source leak")[0] is None

    Path("checker-override").touch()
    run("git", "add", "checker-override")
    labels = select(default, meta)
    assert evaluate(labels, failure="fallback (effective_checker)")[0] == labels
    if ncf is not None:
        # Two independent shallow checkouts of the same commit, both warmed
        # as clean Git flakes and then written only by ncf ci fake-unlock.
        Path("checker-override").unlink()
        Path(".gitattributes").write_text("*.jwe filter=git-crypt diff=git-crypt\n")
        Path("demo.jwe").write_bytes(b"\0GITCRYPT\0harmless fixture")
        Path("executable").write_text("synthetic executable\n")
        Path("executable").chmod(0o755)
        Path("link").symlink_to("executable")
        run("git", "add", "-A")
        changed = "package-fixture"
        labels = select(changed, ifd)
        seed = checkout
        checkout, second = work / "producer", work / "normal-worker"
        commit = run("git", "rev-parse", "HEAD")
        locked = ["--no-update-lock-file", "--no-write-lock-file"]
        metadata = ["flake", "metadata", "--json", *locked, "."]
        for repo in (checkout, second):
            run("git", "clone", "--quiet", "--depth", "1", seed.as_uri(), repo)
            run("git", "config", "user.name", "CI Matrix Fixture", cwd=repo)
            run(
                "git",
                "config",
                "user.email",
                "ci-matrix-fixture@example.invalid",
                cwd=repo,
            )
            run("git", "config", "commit.gpgsign", "false", cwd=repo)
            run("git", "checkout", "--quiet", "--detach", commit, cwd=repo)
            run("nix", *metadata, cwd=repo)
            run(ncf, "ci", "fake-unlock", cwd=repo)
            run(ncf, "ci", "verify-pr-fixture", commit, cwd=repo)
        os.chdir(checkout)
        env["PATH"] = f"{ncf.parent}:{env['PATH']}"
        misses, calls, slot = evaluate(labels, fixture=True)
        assert misses == labels[:1]  # the fixture-dependent entry has not been built
        assert (slot / "ci-matrix-manifest").is_dir(), calls
        assert any(
            p.read_text() == "true" for p in (slot / "ci-matrix-manifest").glob("ifd-*")
        ), calls
        (det_eval,) = [c for c in calls if c[0] == "determinate-nix" and "eval" in c]
        manifest = json.loads(run(*det_eval, cwd=checkout))
        for repo in (checkout, second):
            source = json.loads(run("nix", *metadata, cwd=repo))["path"]
            assert manifest["sourcePath"] == source, (manifest, source)
            for label in labels:
                name = label["name"]
                installable = f".#ciMatrix.{SYSTEM}.{name}"
                drv, output, path = [
                    run(
                        "nix",
                        "eval",
                        "--raw",
                        *locked,
                        f"{installable}.{attr}",
                        cwd=repo,
                    )
                    for attr in ("drvPath", "outputName", "outPath")
                ]
                assert manifest["entries"][name] == {
                    "drvPath": drv,
                    "outputs": {output: path},
                }
        build(changed)
        assert evaluate(labels, fixture=True)[0] == []

        def fallback(reason="nixos_config_pr_fixture", **options):
            assert (
                evaluate(
                    labels, fixture=True, failure=f"fallback ({reason})", **options
                )[0]
                == labels
            )

        fallback("fixture_source_metadata", FIXTURE_FAIL_METADATA="1")
        fallback("fixture_source_metadata", FIXTURE_OVERRIDE=seed.as_uri())
        fallback("fixture_source_mismatch", FIXTURE_MUTATE="1")
        run("git", "restore", "entries.json")
        placeholder = Path("demo.jwe").read_bytes()
        for name in ("demo.jwe", "flake.lock", "entries.json"):
            path = Path(name)
            original = path.read_bytes()
            path.write_bytes(b"incorrect fixture")
            fallback()
            path.write_bytes(original)
        Path("demo.jwe").unlink()
        fallback()
        Path("demo.jwe").symlink_to("entries.json")
        fallback()
        Path("demo.jwe").unlink()
        Path("demo.jwe").write_bytes(placeholder)
        run("git", "config", "filter.git-crypt.clean", "false")
        fallback()
        run("git", "config", "--unset", "filter.git-crypt.clean")
        run("git", "add", "demo.jwe")
        fallback()
        run("git", "restore", "--staged", "demo.jwe")
        Path("demo.jwe").chmod(0o755)
        fallback()
        Path("demo.jwe").chmod(0o644)
        Path("extra").touch()
        fallback()
        Path("extra").unlink()
        Path("swl.toml").symlink_to("missing-override")
        fallback("unsupported_swl_toml")
        Path("swl.toml").unlink()
        assert evaluate(labels, failure="fallback (checkout_mismatch)")[0] == labels
        labels = select(changed, "nixos-config-leak")
        build("nixos-config-leak")
        assert evaluate(labels, fixture=True, failure="source leak")[0] is None

    if swl is not None:
        exercise_snapshot(work / "snapshot-clean", common, swl, env, run, evaluate)
        if ncf is not None:
            exercise_snapshot(
                work / "snapshot-fixture", common, swl, env, run, evaluate, ncf=ncf
            )

    print("ci-matrix-gate integration passed")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--ncf", type=Path, help="ncf from the nixos-config PR fixture change"
    )
    parser.add_argument("--swl", type=Path, help="swl with ci snapshot support")
    args = parser.parse_args()
    ncf = args.ncf.resolve(strict=True) if args.ncf else None
    swl = args.swl.resolve(strict=True) if args.swl else None
    with tempfile.TemporaryDirectory(prefix="ci-matrix-gate-fixture-") as temporary:
        previous = Path.cwd()
        try:
            main(Path(temporary), ncf, swl)
        finally:
            os.chdir(previous)
