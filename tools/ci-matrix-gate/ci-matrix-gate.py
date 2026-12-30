"""Emit ordinary CI labels minus the locally rooted, closure-checked entries."""

import argparse
import json
import os
import platform
import re
import shutil
import stat
import subprocess
import sys
import tempfile
import time
import tomllib
from functools import cache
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
SHA = re.compile(r"[0-9a-f]{40}")
NAR_HASH = re.compile(r"sha256-[A-Za-z0-9+/]{43}=")
SWL_NAME = re.compile(r"[A-Za-z0-9_-][A-Za-z0-9_.-]*")
SWL_PUBLIC_REPOS = "https://forgejo.lynx-lizard.ts.net/binarin/"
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


def check_head(commit, *, stacked=False):
    # Even a dangling symlink or an untracked manifest means we cannot prove
    # the stock and alternate clients have the same input overrides.
    require(stacked or not os.path.lexists("swl.toml"), "unsupported_swl_toml")
    reason = "checkout_mismatch"
    require(SHA.fullmatch(commit), reason)
    require(checked(reason, "git", "rev-parse", "--show-prefix") == b"\n", reason)
    require(
        checked(reason, "git", "rev-parse", "--verify", "HEAD")
        == (commit + "\n").encode(),
        reason,
    )


def check_checkout(commit, *, stacked=False):
    check_head(commit, stacked=stacked)
    checked("checkout_mismatch", "git", "diff", "--quiet", "HEAD", "--")


def verify_pr_fixture(commit, source=None, *, stacked=False):
    check_head(commit, stacked=stacked)
    args = ["--stacked"] if stacked else []
    if source is not None:
        args.extend(["--source", source])
    proof = checked(
        "nixos_config_pr_fixture", "ncf", "ci", "verify-pr-fixture", commit, *args
    )
    require(re.fullmatch(rb"[0-9a-f]{64}\n", proof), "nixos_config_pr_fixture")
    return proof


def committed_file(commit, name, reason):
    mode = checked(reason, "git", "ls-tree", commit, "--", name).split(b" ", 1)[0]
    path = Path(name)
    require(
        mode in (b"100644", b"100755") and stat.S_ISREG(path.lstat().st_mode), reason
    )
    content = checked(reason, "git", "show", f"{commit}:{name}")
    require(path.read_bytes() == content, reason)
    return content


def snapshot_inputs(commit, path):
    reason = "invalid_swl_snapshot"
    data = json_data(path.read_bytes(), reason)
    require(
        isinstance(data, dict)
        and data.keys() == {"version", "checkout", "inputs"}
        and type(data["version"]) is int
        and data["version"] == 1
        and data["checkout"] == commit
        and isinstance(data["inputs"], list)
        and data["inputs"],
        reason,
    )
    try:
        manifest = tomllib.loads(committed_file(commit, "swl.toml", reason).decode())
    except (ValueError, RecursionError) as exc:
        raise Fallback(reason) from exc
    require(
        manifest.keys() == {"inputs"} and isinstance(manifest["inputs"], dict), reason
    )
    pins = {}
    for item in data["inputs"]:
        require(
            isinstance(item, dict) and item.keys() == {"path", "repo", "mr", "rev"},
            reason,
        )
        name, repo, mr, rev = (item[key] for key in ("path", "repo", "mr", "rev"))
        require(
            isinstance(name, str)
            and all(SWL_NAME.fullmatch(part) for part in name.split("/"))
            and name not in pins
            and isinstance(repo, str)
            and SWL_NAME.fullmatch(repo)
            and type(mr) is int
            and 0 < mr < 2**64
            and isinstance(rev, str)
            and SHA.fullmatch(rev),
            reason,
        )
        entry = manifest["inputs"].get(name)
        require(
            isinstance(entry, dict)
            and type(entry.get("mr")) is int
            and entry == {"repo": repo, "mr": mr},
            reason,
        )
        pins[name] = {
            "type": "git",
            "url": SWL_PUBLIC_REPOS + repo,
            "ref": f"refs/pull/{mr}/head",
            "rev": rev,
        }
    require(pins.keys() == manifest["inputs"].keys(), reason)
    return pins


def prove_snapshot_graph(lock, committed, pins):
    reason = "swl_snapshot_graph"
    require(
        isinstance(lock, dict)
        and lock.keys() == {"nodes", "root", "version"}
        and type(lock["version"]) is int
        and lock["version"] == 7
        and isinstance(lock["nodes"], dict)
        and isinstance(lock["root"], str)
        and lock["root"] in lock["nodes"],
        reason,
    )
    nodes, root = lock["nodes"], lock["root"]
    for name, node in nodes.items():
        require(
            isinstance(node, dict) and isinstance(node.get("inputs", {}), dict), reason
        )
        locked = node.get("locked")
        if name != root:
            require(
                isinstance(locked, dict)
                and isinstance(locked.get("narHash"), str)
                and NAR_HASH.fullmatch(locked["narHash"]),
                reason,
            )
        for edge in node.get("inputs", {}).values():
            require(
                (isinstance(edge, str) and edge in nodes)
                or (
                    isinstance(edge, list)
                    and edge
                    and all(isinstance(part, str) for part in edge)
                ),
                reason,
            )

    @cache
    def resolve(path):
        name = root
        for part in path:
            edge = nodes[name].get("inputs", {}).get(part)
            require(edge is not None, reason)
            # Nix encodes follows as an absolute input path, not a node ID.
            name = edge if isinstance(edge, str) else resolve(tuple(edge))
        return name

    visited = set()

    def visit(name):
        if name not in visited:
            # A resolved edge may point back to a concrete node in the graph.
            visited.add(name)
            for edge in nodes[name].get("inputs", {}).values():
                visit(edge if isinstance(edge, str) else resolve(tuple(edge)))

    require(
        isinstance(committed, dict) and isinstance(committed.get("nodes"), dict), reason
    )
    expected_nodes = committed["nodes"].copy()
    try:
        visit(root)
        require(visited == nodes.keys(), reason)
        for path, expected in pins.items():
            name = resolve(tuple(path.split("/")))
            node = nodes[name]
            locked = node["locked"]
            require(
                node.get("flake", True) is True
                and locked.keys()
                <= expected.keys() | {"narHash", "lastModified", "revCount"}
                and all(locked.get(key) == value for key, value in expected.items()),
                "swl_snapshot_pin_mismatch",
            )
            original = expected_nodes.get(name)
            require(
                isinstance(original, dict) and isinstance(original.get("locked"), dict),
                "swl_snapshot_graph_changed",
            )
            expected_nodes[name] = original | {"locked": locked}
    except RecursionError as exc:
        raise Fallback(reason) from exc
    # Do not let either client relock anything the snapshot does not freeze.
    # Unknown topology or node identity changes are deliberately not inferred.
    require(
        json.dumps(lock, sort_keys=True)
        == json.dumps(committed | {"nodes": expected_nodes}, sort_keys=True),
        "swl_snapshot_graph_changed",
    )
    require(lock != committed, "swl_snapshot_no_override")


def snapshot_source(commit, env, *, fixture=False):
    reason = "swl_snapshot_metadata"
    metadata = json_data(
        checked(reason, "nix", "flake", "metadata", *LOCKED_EVAL[1:], ".", env=env),
        reason,
    )
    locator = {"type": "git", "url": Path.cwd().as_uri()}
    shallow = checked(reason, "git", "rev-parse", "--is-shallow-repository")
    require(shallow in (b"true\n", b"false\n"), reason)
    if shallow == b"true\n":
        locator["shallow"] = True
    require(
        isinstance(metadata, dict)
        and store_path(metadata.get("path"))
        and metadata.get("original") == locator
        and metadata.get("resolved") == locator
        and isinstance(metadata.get("locked"), dict)
        and all(metadata["locked"].get(k) == v for k, v in locator.items()),
        reason,
    )
    locked = metadata["locked"]
    if fixture:
        require(
            "revision" not in metadata
            and "rev" not in locked
            and metadata.get("dirtyRevision")
            == locked.get("dirtyRev")
            == commit + "-dirty",
            reason,
        )
    else:
        require(
            metadata.get("revision") == locked.get("rev") == commit
            and "dirtyRevision" not in metadata,
            reason,
        )
    # The stock client reports a lazy root narHash and __final marker that
    # Determinate omits. Compare the exact store path and the other Git facts.
    source = {
        "path": metadata["path"],
        "locked": {
            key: value
            for key, value in locked.items()
            if key not in {"__final", "narHash"}
        },
    }
    return source, metadata.get("locks")


def forge_copy(locked, committed, repo):
    """Whether locked is committed's GitHub commit, fetched from the public Forgejo."""
    return (
        isinstance(locked, dict)
        and isinstance(committed, dict)
        and committed.get("type") == "github"
        and committed.get("owner") == "binarin"
        and committed.get("repo") == repo
        and locked.keys()
        <= {
            "type",
            "url",
            "ref",
            "rev",
            "shallow",
            "narHash",
            "lastModified",
            "revCount",
        }
        and locked.get("type") == "git"
        and locked.get("url") == SWL_PUBLIC_REPOS + repo
        and isinstance(locked.get("rev"), str)
        and SHA.fullmatch(locked["rev"])
        and isinstance(locked.get("narHash"), str)
        and NAR_HASH.fullmatch(locked["narHash"])
        and all(
            locked.get(key) == committed.get(key)
            for key in ("rev", "narHash", "lastModified")
        )
    )


def prove_fixture_graph(lock, committed, reason):
    """Require the committed graph; common and its zwanenzang may be from the forge.

    `swl ci env` fetches these two from there. An equal rev and narHash prove
    that the sources are the same.
    """
    require(
        all(
            isinstance(graph, dict)
            and isinstance(graph.get("nodes"), dict)
            and all(isinstance(node, dict) for node in graph["nodes"].values())
            and isinstance(graph.get("root"), str)
            and graph["root"] in graph["nodes"]
            for graph in (lock, committed)
        ),
        reason,
    )
    expected = committed["nodes"].copy()
    name = committed["root"]
    for part, repo in (("common", "swan-lake-common"), ("zwanenzang", "zwanenzang")):
        inputs = committed["nodes"][name].get("inputs", {})
        require(isinstance(inputs, dict), reason)
        name = inputs.get(part)
        # A follows is a list. The node it leads to belongs to another input.
        if not isinstance(name, str):
            break
        require(name in expected, reason)
        locked = lock["nodes"].get(name, {}).get("locked")
        if forge_copy(locked, expected[name].get("locked"), repo):
            expected[name] = expected[name] | {"locked": locked}
    require(
        json.dumps(lock, sort_keys=True)
        == json.dumps(committed | {"nodes": expected}, sort_keys=True),
        reason,
    )


def locked_source(commit, env):
    reason = "fixture_source_metadata"
    metadata = json_data(
        checked(
            reason,
            "nix",
            "flake",
            "metadata",
            *LOCKED_EVAL[1:],
            ".",
            env=env,
        ),
        reason,
    )
    require(isinstance(metadata, dict) and store_path(metadata.get("path")), reason)
    source = metadata["path"]
    require(metadata.get("dirtyRevision") == commit + "-dirty", reason)
    # Metadata can identify a lazy source that hasn't been copied into the
    # store yet. Compare the lock to Git; ncf checks the acquired files after eval.
    committed = json_data(
        checked(reason, "git", "show", f"{commit}:flake.lock"), reason
    )
    lock = metadata.get("locks")
    prove_fixture_graph(lock, committed, reason)
    check_fixture_lock(lock, reason)
    return source, lock


def check_fixture_lock(lock, reason):
    nodes = lock.get("nodes")
    require(isinstance(nodes, dict) and isinstance(lock.get("root"), str), reason)
    for name, node in nodes.items():
        if name == lock["root"]:
            continue
        locked = node.get("locked") if isinstance(node, dict) else None
        require(
            isinstance(locked, dict) and isinstance(locked.get("narHash"), str), reason
        )
        kind = locked.get("type")
        if kind == "path":
            require(store_path(locked.get("path")), reason)
        else:
            require(kind in ("github", "gitlab", "git", "tarball"), reason)
            if kind in ("git", "tarball"):
                url = locked.get("url")
                require(isinstance(url, str) and url.startswith("https://"), reason)


def store_env():
    return dict(os.environ, NIX_REMOTE="daemon")


def generate_manifest(commit, projection, fixture_proof=None, snapshot_pins=None):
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
    # roots. Scope the alternate client to that invocation and its metadata probes.
    wrapper = ["ci-gcroot", "nix", "--name", "ci-matrix-manifest", "--"]
    eval_cores = ["--option", "eval-cores", "4"]
    fixture = fixture_proof is not None
    stacked = snapshot_pins is not None
    bind_source = fixture or stacked
    attrs = "view: let matrix = view.matrix; in" if bind_source else "matrix:"
    source_fields = "inherit (view) sourcePath dirtyRev;" if bind_source else ""
    apply = f"""{attrs} {{
        {source_fields}
        version = {MANIFEST_VERSION};
        system = "{SYSTEM}";
        commit = "{commit}";
        entries = builtins.mapAttrs (_: ({project})) matrix;
    }}"""
    source = None
    stock_env = store_env()
    if stacked:
        stock_source, stock_lock = snapshot_source(commit, stock_env, fixture=fixture)
        source = stock_source["path"]
        reason = "swl_snapshot_graph"
        committed_lock = json_data(committed_file(commit, "flake.lock", reason), reason)
        prove_snapshot_graph(stock_lock, committed_lock, snapshot_pins)
        if fixture:
            check_fixture_lock(stock_lock, reason)
        # --no-update-lock-file still permits the clients to compute an override
        # graph with --no-write-lock-file. Keep the usual flags and prove the graph.
        expected = json.dumps((stock_source, stock_lock), sort_keys=True)
    elif fixture:
        source, stock_lock = locked_source(commit, stock_env)

    with tempfile.TemporaryDirectory(prefix="ci-matrix-eval-") as alias_dir:
        Path(alias_dir, "nix").symlink_to(client)
        env = store_env()
        env["PATH"] = alias_dir + os.pathsep + env["PATH"]
        if fixture and not stacked:
            require(
                locked_source(commit, env) == (source, stock_lock),
                "fixture_source_mismatch",
            )

        def recheck_snapshot(client_env):
            actual = snapshot_source(commit, client_env, fixture=fixture)
            require(
                json.dumps(actual, sort_keys=True) == expected, "swl_snapshot_parity"
            )

        if stacked:
            recheck_snapshot(env)
            if fixture:
                # Bind the acquired dirty source before trusting its projection.
                require(
                    verify_pr_fixture(commit, source, stacked=True) == fixture_proof,
                    "nixos_config_pr_fixture",
                )
        attr = "ciMatrixGateView" if bind_source else "ciMatrix"
        data = checked(
            "manifest_eval",
            *wrapper,
            *LOCKED_EVAL,
            *eval_cores,
            f".#{attr}.{SYSTEM}",
            "--apply",
            apply,
            seconds=300,
            env=env,
        )
        if stacked:
            recheck_snapshot(env)
            recheck_snapshot(stock_env)
    print(
        f"ci-matrix-gate: manifest evaluated in {time.monotonic() - started:.1f}s",
        file=sys.stderr,
    )
    require(len(data) <= 1024 * 1024, "invalid_manifest")
    manifest = json_data(data, "invalid_manifest")
    if bind_source:
        require(
            isinstance(manifest, dict)
            and manifest.pop("sourcePath", None) == source
            and "dirtyRev" in manifest
            and manifest.pop("dirtyRev") == (commit + "-dirty" if fixture else None),
            "fixture_source_mismatch" if fixture else "swl_snapshot_parity",
        )
    if fixture:
        require(
            verify_pr_fixture(commit, source, stacked=stacked) == fixture_proof,
            "nixos_config_pr_fixture",
        )
    return manifest, source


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
    stacked = args.swl_snapshot is not None
    fixture = args.nixos_config_pr_fixture
    fixture_proof = None
    if fixture:
        fixture_proof = verify_pr_fixture(args.commit, stacked=stacked)
    else:
        check_checkout(args.commit, stacked=stacked)
    pins = snapshot_inputs(args.commit, args.swl_snapshot) if stacked else None
    manifest, source = generate_manifest(
        args.commit, args.projection, fixture_proof, pins
    )
    if not fixture:
        check_checkout(args.commit, stacked=stacked)
    hits = local_candidates(candidates(manifest, args.commit, names))
    if hits:
        root_hits(hits)
        verify_checker(args.checker, args.checker_drv)
        check_hits(args.checker, hits)
        if fixture:
            require(
                verify_pr_fixture(
                    args.commit, source if stacked else None, stacked=stacked
                )
                == fixture_proof,
                "nixos_config_pr_fixture",
            )
        elif stacked:
            check_checkout(args.commit, stacked=True)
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
    parser.add_argument("--nixos-config-pr-fixture", action="store_true")
    parser.add_argument(
        "--swl-snapshot", type=Path, help="frozen swl CI input snapshot file"
    )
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
