"""publish-ci-cache-audit: keep git-crypt plaintext out of the public cache.

A repository with git-crypt files (filter=git-crypt in .gitattributes)
publishes only from a locked checkout, which holds no key and so has
ciphertext where the files are. Every check reads only the first bytes of
a file, git-crypt's header, and prints paths, never contents. Run in the
checkout:

  publish-ci-cache-audit count
      the number of git-crypt files; 0 turns every other check off.
  publish-ci-cache-audit checkout
      the job holds no git-crypt key and each git-crypt file is ciphertext.
  publish-ci-cache-audit source STORE_PATH
      STORE_PATH, the flake's source as nix evaluates it, is this checkout's
      tree, with ciphertext in each git-crypt file.
  publish-ci-cache-audit closure < ROOTS > PUBLISHABLE
      fails if a closure of the roots holds a tree of this repository
      (locked or not, the repository is private), and leaves out each root
      whose closure holds a git-crypt ciphertext.

Exit 1 refuses the publication; an error of its own exits 1 too.
"""

from __future__ import annotations

import os
import subprocess
import sys
from pathlib import Path

MAGIC = b"\0GITCRYPT\0"


def fail(message: str) -> None:
    print(f"publish-ci-cache-audit: {message}", file=sys.stderr)
    sys.exit(1)


def git(*args: str, stdin: bytes | None = None) -> bytes:
    return subprocess.run(
        ["git", *args], input=stdin, check=True, stdout=subprocess.PIPE
    ).stdout


def crypt_files() -> list[str]:
    tracked = git("ls-files", "-z")
    if not tracked:
        return []
    fields = git("check-attr", "--stdin", "-z", "filter", stdin=tracked).split(b"\0")
    # Triples of path, attribute and value, then an empty field.
    files = [
        fields[i].decode()
        for i in range(0, len(fields) - 2, 3)
        if fields[i + 2] == b"git-crypt"
    ]
    return sorted(set(files))


def is_ciphertext(path: Path) -> bool:
    with path.open("rb") as f:
        return f.read(len(MAGIC)) == MAGIC


def check_tree(root: Path, files: list[str], what: str) -> None:
    for name in files:
        path = root / name
        if path.is_symlink() or not path.is_file():
            fail(f"{what}: {name} is not a regular file; not publishing")
        if not is_ciphertext(path):
            fail(f"{what}: {name} is not git-crypt ciphertext; not publishing")


def cmd_checkout(files: list[str]) -> None:
    if os.environ.get("GIT_CRYPT_KEY"):
        fail("the job has GIT_CRYPT_KEY; publish without the git-crypt key")
    common = Path(git("rev-parse", "--git-common-dir").decode().strip())
    if (common / "git-crypt").exists():
        fail(f"{common / 'git-crypt'} exists: the checkout was unlocked")
    filters = subprocess.run(
        ["git", "config", "--local", "--get-regexp", r"^filter\.git-crypt\."],
        stdout=subprocess.PIPE,
        check=False,
    ).stdout
    if filters:
        fail("the checkout configures git-crypt's filters: it was unlocked")
    check_tree(Path.cwd(), files, "the checkout")
    print(f"publish-ci-cache-audit: {len(files)} git-crypt files, all ciphertext")


def same_flake(tree: Path) -> bool:
    flake = tree / "flake.nix"
    if not flake.is_file() or flake.is_symlink():
        return False
    return flake.read_bytes() == Path("flake.nix").read_bytes()


def cmd_source(files: list[str], source: str) -> None:
    tree = Path(source)
    if not source.startswith("/nix/store/") or not same_flake(tree):
        fail(f"{source} is not the flake's source")
    check_tree(tree, files, source)
    print(f"publish-ci-cache-audit: the flake's source {source} holds ciphertext")


def closure(paths: list[str]) -> list[str]:
    out = subprocess.run(
        ["nix-store", "--query", "--requisites", "--", *paths],
        check=True,
        stdout=subprocess.PIPE,
        text=True,
    ).stdout
    return out.split()


def holds_ciphertext(store_path: str) -> bool:
    top = Path(store_path)
    if top.is_symlink():
        return False
    if top.is_file():
        return is_ciphertext(top)
    for directory, _, names in os.walk(top):
        for name in names:
            path = Path(directory, name)
            if path.is_symlink() or not path.is_file():
                continue
            if path.stat().st_size >= len(MAGIC) and is_ciphertext(path):
                return True
    return False


def cmd_closure() -> None:
    roots = sorted({line.strip() for line in sys.stdin if line.strip()})
    if not roots:
        fail("no roots")
    requisites = {root: closure([root]) for root in roots}
    everything = sorted({p for paths in requisites.values() for p in paths})
    trees = [p for p in everything if Path(p).is_dir() and same_flake(Path(p))]
    if trees:
        listed = " ".join(trees)
        fail(f"a closure holds this repository's tree, not publishing: {listed}")
    sealed = {p for p in everything if holds_ciphertext(p)}
    for root in roots:
        found = sorted(sealed.intersection(requisites[root]))
        if found:
            print(
                f"publish-ci-cache-audit: not publishing {root}: its closure"
                f" holds git-crypt ciphertext in {' '.join(found)}",
                file=sys.stderr,
            )
        else:
            print(root)
    print(
        f"publish-ci-cache-audit: checked {len(everything)} paths of"
        f" {len(roots)} roots",
        file=sys.stderr,
    )


def main() -> None:
    args = sys.argv[1:]
    if not args:
        fail("expected count, checkout, source or closure")
    files = crypt_files()
    match args:
        case ["count"]:
            print(len(files))
        case ["checkout"]:
            cmd_checkout(files)
        case ["source", source]:
            cmd_source(files, source)
        case ["closure"]:
            cmd_closure()
        case _:
            fail(f"unknown arguments: {' '.join(args)}")


if __name__ == "__main__":
    try:
        main()
    except (OSError, subprocess.CalledProcessError) as exc:
        fail(f"could not check: {exc}")
