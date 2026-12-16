"""Emit ordinary CI labels minus the locally rooted, closure-checked entries."""

import argparse
import json
import os
import platform
import re
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

SYSTEM = "x86_64-linux"
MANIFEST_VERSION = 1
STOCK_VERSION = b"nix (Nix) 2.35.6\n"
EVAL_VERSION = b"nix (Determinate Nix 3.25.0) 2.35.6\n"
LOCKED_EVAL = [
    "eval",
    "--store",
    "daemon",
    "--json",
    "--no-update-lock-file",
    "--no-write-lock-file",
]
# The workflow distinguishes a confirmed source leak from a broken optimization.
SOURCE_LEAK = 3
NAME = re.compile(r"[A-Za-z0-9_-]+")
STORE_PATH = re.compile(
    r"/nix/store/[0-9abcdfghijklmnpqrsvwxyz]{32}-(?!\.{1,2}(?:-|$))[A-Za-z0-9+._?=-]{1,211}"
)


class Fallback(Exception):
    pass


class SourceLeak(Exception):
    pass


def require(condition, reason):
    if not condition:
        raise Fallback(reason)


def store_path(value):
    return isinstance(value, str) and STORE_PATH.fullmatch(value)


def run(*args, seconds=30, env=None):
    # ci-gcroot spawns nix: bound the entire operation, not just the wrapper.
    return subprocess.run(
        ["timeout", "--kill-after=5s", str(seconds), *args],
        stdin=subprocess.DEVNULL,
        capture_output=True,
        env=env,
        check=False,
    )


def checked(reason, *args, **kwargs):
    try:
        result = run(*args, **kwargs)
    except OSError as exc:
        raise Fallback(reason) from exc
    require(result.returncode == 0, reason)
    return result.stdout


def json_data(data, reason):
    def unique_keys(pairs):
        obj = dict(pairs)
        require(len(obj) == len(pairs), reason)
        return obj

    try:
        return json.loads(data, object_pairs_hook=unique_keys)
    except (ValueError, RecursionError) as exc:
        raise Fallback(reason) from exc


def label_names(labels):
    reason = "invalid_labels"
    require(isinstance(labels, list) and labels, reason)
    for label in labels:
        require(
            isinstance(label, dict)
            and label.keys() == {"name", "label"}
            and isinstance(label["label"], str)
            and isinstance(label["name"], str)
            and NAME.fullmatch(label["name"]),
            reason,
        )
    names = {label["name"] for label in labels}
    require(len(names) == len(labels), reason)
    return names


def check_checkout(commit):
    # Even a dangling symlink or an untracked manifest means we cannot prove
    # the stock and alternate clients have the same input overrides.
    require(not os.path.lexists("swl.toml"), "unsupported_swl_toml")
    reason = "checkout_mismatch"
    require(re.fullmatch(r"[0-9a-f]{40}", commit), reason)
    require(checked(reason, "git", "rev-parse", "--show-prefix") == b"\n", reason)
    require(
        checked(reason, "git", "rev-parse", "--verify", "HEAD")
        == (commit + "\n").encode(),
        reason,
    )
    checked(reason, "git", "diff", "--quiet", "HEAD", "--")


def store_env():
    return dict(os.environ, NIX_REMOTE="daemon")


def generate_manifest(commit, projection):
    require(
        platform.system() == "Linux" and platform.machine() == "x86_64",
        "unsupported_system",
    )
    require(
        checked("stock_client", "nix", "--version", seconds=10) == STOCK_VERSION,
        "stock_client",
    )
    client = shutil.which("determinate-nix")
    require(client is not None, "eval_client")
    client = os.path.abspath(client)
    require(
        checked("eval_client", client, "--version", seconds=10) == EVAL_VERSION,
        "eval_client",
    )
    project = Path(projection).read_text()
    started = time.monotonic()
    # ci-gcroot resolves nix from PATH, including for the IFD outputs it
    # roots. Only that invocation sees the provisioned alternate client.
    # No swl.toml is supported yet, so this cannot bypass active CI overrides.
    wrapper = ["ci-gcroot", "nix", "--name", "ci-matrix-manifest", "--"]
    eval_cores = ["--option", "eval-cores", "4"]
    apply = f"""matrix: {{
        version = {MANIFEST_VERSION};
        system = "{SYSTEM}";
        commit = "{commit}";
        entries = builtins.mapAttrs (_: ({project})) matrix;
    }}"""
    with tempfile.TemporaryDirectory(prefix="ci-matrix-eval-") as alias_dir:
        Path(alias_dir, "nix").symlink_to(client)
        env = store_env()
        env["PATH"] = alias_dir + os.pathsep + env["PATH"]
        data = checked(
            "manifest_eval",
            *wrapper,
            *LOCKED_EVAL,
            *eval_cores,
            f".#ciMatrix.{SYSTEM}",
            "--apply",
            apply,
            seconds=300,
            env=env,
        )
    print(
        f"ci-matrix-gate: manifest evaluated in {time.monotonic() - started:.1f}s",
        file=sys.stderr,
    )
    require(len(data) <= 1024 * 1024, "invalid_manifest")
    return json_data(data, "invalid_manifest")


def candidates(manifest, commit, names):
    reason = "invalid_manifest"
    require(
        isinstance(manifest, dict)
        and manifest.keys() == {"version", "system", "commit", "entries"}
        and type(manifest["version"]) is int
        and manifest["version"] == MANIFEST_VERSION
        and manifest["system"] == SYSTEM
        and manifest["commit"] == commit
        and isinstance(manifest["entries"], dict)
        and manifest["entries"].keys() == names,
        reason,
    )
    paths = {}
    for name, entry in manifest["entries"].items():
        require(
            isinstance(entry, dict)
            and entry.keys() == {"drvPath", "outputs"}
            and store_path(entry["drvPath"])
            and entry["drvPath"].endswith(".drv")
            and isinstance(entry["outputs"], dict)
            and entry["outputs"]
            and all(
                NAME.fullmatch(k) and store_path(p) and not p.endswith(".drv")
                for k, p in entry["outputs"].items()
            ),
            reason,
        )
        if len(entry["outputs"]) == 1:
            ((output, path),) = entry["outputs"].items()
            paths[name] = (entry["drvPath"], output, path)
    return paths


def path_list(data, reason):
    if not data:
        return set()
    require(data.endswith(b"\n"), reason)
    paths = data[:-1].decode("ascii").split("\n")
    require(all(map(store_path, paths)) and len(paths) == len(set(paths)), reason)
    return set(paths)


def local_candidates(paths):
    if not paths:
        return {}
    requested = {p for drv, _, path in paths.values() for p in (drv, path)}
    reason = "store_validity"
    probe = ["nix-store", "--store", "daemon", "--check-validity", "--print-invalid"]
    invalid = path_list(checked(reason, *probe, *sorted(requested)), reason)
    require(invalid <= requested, reason)
    local = {
        name: (drv, output, path)
        for name, (drv, output, path) in paths.items()
        if path not in invalid and drv not in invalid
    }
    if not local:
        return {}
    reason = "derivation_metadata"
    drvs = {drv for drv, _, _ in local.values()}
    show = ["nix", "derivation", "show", "--store", "daemon", "--offline"]
    data = json_data(checked(reason, *show, *sorted(drvs)), reason)
    require(isinstance(data, dict), reason)
    # Stock Nix may emit legacy absolute paths or version 4 store-relative paths.
    prefix = ""
    if "version" in data:
        require(type(data["version"]) is int and data["version"] == 4, reason)
        data = data.get("derivations")
        prefix = "/nix/store/"
    require(
        isinstance(data, dict)
        and data.keys() == {drv.removeprefix(prefix) for drv in drvs},
        reason,
    )
    for drv, output, path in local.values():
        try:
            recorded = data[drv.removeprefix(prefix)]["outputs"][output]["path"]
        except (KeyError, TypeError) as exc:
            raise Fallback(reason) from exc
        require(recorded == path.removeprefix(prefix), "output_mismatch")
    return {name: path for name, (_, _, path) in local.items()}


def root_hits(hits):
    # Roots go in one normal PR retention slot on the eval runner. Opaque
    # paths force no flake eval, and cannot be rebuilt if GC beat the probe.
    paths = set(hits.values())
    reason = "hit_roots"
    flags = [
        "--name",
        "ci-matrix-hits",
        "--print-out-paths",
        "--store",
        "daemon",
        "--offline",
    ]
    no_realization = [
        "--max-jobs",
        "0",
        "--option",
        "builders",
        "",
        "--option",
        "substitute",
        "false",
    ]
    rooted = checked(
        reason,
        "ci-gcroot",
        "build",
        *sorted(paths),
        *flags,
        *no_realization,
        env=store_env(),
    )
    rooted = path_list(rooted, reason)
    require(rooted == paths, reason)


def verify_checker(executable, drv):
    # Check the effective stock app, including its context (what nix run
    # realizes), against the bundled checker. Overridden apps are not assumed
    # to implement our exit-code contract. No per-entry nix run is needed.
    reason = "effective_checker"
    checker_app = f".#apps.{SYSTEM}.check-no-flake-source-leak"
    no_ifd = ["--option", "allow-import-from-derivation", "false"]
    apply = "app: { inherit (app) type program; context = builtins.getContext app.program; }"
    app = json_data(
        checked(reason, "nix", *LOCKED_EVAL, *no_ifd, checker_app, "--apply", apply),
        reason,
    )
    require(
        app
        == {
            "type": "app",
            "program": executable,
            "context": {drv: {"outputs": ["out"]}},
        },
        reason,
    )
    require(os.path.isfile(executable) and os.access(executable, os.X_OK), reason)


def check_hits(executable, hits):
    for entry, path in hits.items():
        result = run(executable, "--entry", entry, path, seconds=60, env=store_env())
        if result.returncode == 1:
            print(result.stdout.decode(errors="replace"), end="", file=sys.stderr)
            raise SourceLeak(entry)
        require(result.returncode == 0, "closure_check_unavailable")


def gate(args, labels):
    names = label_names(labels)
    check_checkout(args.commit)
    manifest = generate_manifest(args.commit, args.projection)
    check_checkout(args.commit)
    hits = local_candidates(candidates(manifest, args.commit, names))
    if hits:
        root_hits(hits)
        verify_checker(args.checker, args.checker_drv)
        check_hits(args.checker, hits)
    print(
        f"ci-matrix-gate: skipped={len(hits)} queued={len(labels) - len(hits)}",
        file=sys.stderr,
    )
    return [label for label in labels if label["name"] not in hits]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--projection", required=True)
    parser.add_argument("--checker", required=True)
    parser.add_argument("--checker-drv", required=True)
    parser.add_argument("commit", help="expected PR head SHA")
    args = parser.parse_args()
    original = sys.stdin.read().strip()
    try:
        misses = gate(args, json_data(original, "invalid_labels"))
    except SourceLeak as exc:
        print(f"ci-matrix-gate: source leak for {exc}", file=sys.stderr)
        return SOURCE_LEAK
    except (Fallback, OSError, UnicodeError) as exc:
        reason = str(exc) if isinstance(exc, Fallback) else "local_io"
        print(
            f"ci-matrix-gate: fallback ({reason}); queueing the original matrix",
            file=sys.stderr,
        )
        print(original)
    else:
        print(json.dumps(misses, separators=(",", ":")))
    return 0


if __name__ == "__main__":
    sys.exit(main())
