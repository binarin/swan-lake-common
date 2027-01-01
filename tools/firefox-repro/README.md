# firefox-repro

Opens a machine's real Firefox profile in a throwaway headless Wayland
session, to reproduce a profile bug without touching the machine. A
hand-made profile can miss what the machine's generated files and
`firefox-profile-setup` produce.

```
nix run <common>#firefox-repro -- --machine furfur --without-policy Proxy
```

Then point a VNC viewer at `localhost:5910` (over `ssh -L 5910:localhost:5910`
from another host). Ctrl-C or SIGTERM stops everything.

## What it does

From `nixosConfigurations.<machine>` of the flake (`--flake`, default `.`):

1. Builds the home-manager user's `home-files` and copies the directory
   above `programs.firefox.profilesPath` and `~/.mozilla` into a fresh
   temporary HOME, keeping the store symlinks, with directories writable.
2. Reads the machine's `/etc/firefox/policies/policies.json`, drops the
   `--without-policy` ones, and builds `programs.firefox.finalPackage`
   with the rest as `extraPolicies`, since `/etc` cannot be written.
3. Runs the user's `firefox-profile-setup` (from `home.packages`) on the
   copy, with the spec's profile directories moved into it. Secrets the
   host cannot read are skipped.
4. Starts a headless sway (pixman renderer, its own `XDG_RUNTIME_DIR`),
   wayvnc on `127.0.0.1:<port>`, and Firefox with `--no-remote --profile`.
5. Prints the VNC address, HOME, profile, `XDG_RUNTIME_DIR`,
   `WAYLAND_DISPLAY` and, with `--marionette`, the Marionette port, and
   stays in the foreground.

A local `--flake` directory is passed to nix as a path, so a git
checkout's uncommitted changes to tracked files count. It uses the `nix`
on `PATH`. `--help` lists the options;
`--keep` leaves the temporary HOME and the logs.

The package puts sway, wayvnc and grim on `PATH`. Screenshots from inside
the session: `XDG_RUNTIME_DIR=<printed> WAYLAND_DISPLAY=<printed> grim out.png`.
A Firefox with Marionette shows a striped urlbar and a robot icon.
