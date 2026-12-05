# Forge access

swl talks to the Forgejo forge through its REST API with curl; it never
runs `fj` and needs fj only for its login (`fj auth login`). It has no
token configuration of its own.

## Reading

`status`, `ls` and joining an MR (`swl start swan-lake#12`) read MR state
and CI status with fj's login when there is one (the token for the forge
host in fj's `keys.json`; `SWL_FJ_KEYS` names another file), public and
private repos alike; without one, anonymously, and what the anonymous API
cannot see is `unknown (not readable anonymously, and no fj login: ...)`.
A login the forge rejects (401 or 403) is one warning, then the run reads
anonymously: what that cannot see is `unknown (fj login rejected: run fj
auth login)`. An expired OAuth login is no login, with a warning. The token
goes to curl on stdin, never on a command line or into the output.

A forge that cannot be reached makes the rows that need it `unknown (...
unreachable ...)`; `swl ls` then still lists every workspace and ends with
`swl ls: forge unreachable: try swl ls --no-fetch`.

## Writing

`publish` (and the owner's `land`, `bump` and writing experiment runs)
needs fj's login to open MRs; without a usable one it refuses before
anything is pushed. Dry runs need none.

## "the repo must be public"

`swl check`, `swl ci env` and `swl finalize` run in CI and read MR state
anonymously only, even with an fj login; CI also fetches each MR's
`refs/pull/<n>/head` anonymously. So every repo that a `swl.toml` names
(swan-lake-common, zwanenzang) must be public. An error such as
`GET repos/binarin/<repo>/pulls/<n>: HTTP 403 (the repo must be public;
...)` means the forge refused that anonymous read: check that the
`swl.toml` entry names the right repo, and report a repo that is not
public. A 5xx is the forge failing: rerun later. Should a shared repo
become private, CI needs a dedicated read-only token, set up by the
owner.

## GitHub (forks)

`swl fork` reads the owner's GitHub forks through GitHub's API with a
token when there is one: `SWL_GITHUB_TOKEN`, else the `github.com` entry
of nix's `access-tokens`. Without one it reads anonymously; anonymous reads
are limited to 60 an hour, and a dry run of `swl fork set --auto` takes
about 26. Writing fork branches needs `SWL_GITHUB_TOKEN`, and is the owner's
(`swl agent-hooks show-document experiment`). `status` and `ls` ask GitHub's
API whether common's mirror has a merged change only with a token; without
one, or after one warning when GitHub rejects it, they fetch the mirror's
branch history once per run.

## Tests

`SWL_FORGE_API`, `SWL_FORGE_GIT`, `SWL_GITHUB_API` and `SWL_GITHUB_GIT`
point swl at test servers; leave them unset otherwise.
