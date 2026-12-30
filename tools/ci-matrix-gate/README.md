# PR matrix gate

Build `.#ci-matrix-gate` from common, or from the consumer's matching
locked common revision (`$SWL_COMMON#ci-matrix-gate` after `swl ci
env`). It is a `legacyPackages.x86_64-linux` tool, not itself a CI matrix
entry. Common uses it on pull requests only.

From the clean PR checkout, run `ci-matrix-gate <expected-head-sha>` with
the ordinary `ciMatrixLabels.x86_64-linux` JSON on stdin. The gate writes
one JSON array of labels to stdout, in the original order. `[]` means no
matrix entries need building. A confirmed source leak exits 3 and emits
no array; the caller must fail the job. Infrastructure errors or an
unprovable match between the ordinary CI inputs and the optimization
return the original labels. If the caller cannot bootstrap or run the
helper at all, it should likewise use the original labels.

The eval runner needs the provisioned `determinate-nix` (3.25.0), stock
Nix 2.35.6 and host `ci-gcroot`. The gate scopes the alternate client to
`ci-gcroot nix` for one four-thread, daemon-backed evaluation, preserving
its IFD roots. The manifest's internal version 1 records the system, head
and exact default outputs by matrix entry. It stays in the defining job.
The caller still roots the flake inputs and runs its ordinary checks.
Hits require one selected output, locally valid output and derivation
paths, confirming stock derivation metadata, and the same checker app
as the ordinary workflow. Hit roots are opaque paths in the
`ci-matrix-hits` slot, with substitution and builds disabled.
A different effective checker app is not assumed to use common's exit codes.

## The matrix of a PR workflow

`pr-matrix-entries` is the step that defines the matrix. A consumer runs
it from the clean PR checkout, after `swl ci env`:

```sh
nix run --no-write-lock-file "$SWL_COMMON#pr-matrix-entries" -- "$PR_HEAD_SHA"
```

It evaluates the checkout's `ciMatrixLabels.x86_64-linux` with the job's
`nix`, runs the gate it is packaged with, and writes the entries to build as
the step output `entries`. It keeps the original matrix when the gate fails,
when the gate's output is not an ordered subset of the labels, or when the
checkout is at another commit. Invalid labels and a source leak (exit 3)
fail the job.

Common runs it with `--swl-status`, for its required `?:swl*` status: this
adds one status-only `t:swl gate result` entry when the original matrix had
labels that match and all of them were verified. If any SWL build is queued, its
real status supplies the required context instead.

## Tests

From the common checkout, test which lock graphs the nixos-config mode
accepts. This runs the whole gate with stand-ins for its tools, without Nix;
CI runs it as `test-ci-matrix-gate-fixture-lock`:

```sh
python3 tools/ci-matrix-gate/test_fixture_lock.py
```

Test `pr-matrix-entries` without Nix or Forgejo access. CI's
`test-pr-matrix-entries` runs this too, plus one case for the packaged tool:

```sh
bash tools/ci-matrix-gate/pr-workflow-fixture.sh
```

With both Nix clients and `ci-gcroot` on PATH, test the gate itself:

```sh
direnv exec . python3 tools/ci-matrix-gate/integration.py
```

This uses the real local daemon and temporary checkouts/GC root slots;
it needs no Forgejo access, does not run GC, and builds only tiny fixture
outputs plus the helper. It exercises mixed and all-hit matrices,
stock output selection (including multi-output entries), IFD roots,
rooting multiple opaque outputs without evaluation, full fallback and a
real source leak. It runs outside Nix build sandboxes because it needs
the daemon. The `determinate-nix` alias must execute the pinned client's
`bin/nix` (as on the eval runner), not just be a differently named symlink
to the binary.

## nixos-config PR fixture

Only the nixos-config PR producer opts in with
`--nixos-config-pr-fixture`. This is not an allow-dirty switch. It requires
`ncf` on PATH and its read-only `ci verify-pr-fixture` command. The existing
`ncf ci fake-unlock` remains the writer in the producer and every miss job.
The verifier derives the exact expected tree from HEAD, committed git-crypt
attributes and the same placeholder generator. It checks both the checkout
and the acquired stock source, including the unchanged lock and tracked
modes. Repeated checkout proofs detect ordinary concurrent mutations.

Both clients' metadata must agree and match the committed lock graph. One
difference is accepted: `common` and the `zwanenzang` below it may come from
their public Forgejo repos instead of GitHub, as `swl ci env` has them, with the locked `rev`,
`narHash` and `lastModified`. When an MR moves `common` and `swl ci env`
builds another commit than the locked one (a test merge, or a newer master),
the full matrix stays. `ciMatrixGateView` binds the manifest entries to that
same source path and dirty revision. No other changes from HEAD are accepted.

An all-hit PR has no per-entry jobs, so check which contexts the branch
protection requires.

To exercise the extra mode in the local integration fixture, build `.#ncf`
from nixos-config using its workspace dev shell and pass its absolute
`bin/ncf` to `integration.py --ncf`. This adds two synthetic PR checkouts,
compares both workers' stock paths to the Determinate projection, and checks
mixed/all-hit, IFD roots, source leaks, and fail-open cases. It doesn't
mutate secrets or use the real nixos-config matrix.
