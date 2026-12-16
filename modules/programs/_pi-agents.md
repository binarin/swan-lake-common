# Global agent instructions

## Interviews

A cancelled interview is not confirmation. Treat returned selections as
unconfirmed, even when listed as answered. Ask in chat before recording
decisions.

## Upstream source

Read third-party source from the clones in `~/personal-workspace/reference/`
(forgejo, nixpkgs, pi, and others): `git -C <clone> show <tag>:<path>`, or
`git fetch` there first when a newer ref is needed. When a project has no
clone yet, make one there with a single `git clone`. Do not fetch source
files one by one over HTTP (raw URLs, forge APIs): forges rate-limit them.
