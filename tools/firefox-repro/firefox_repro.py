#!/usr/bin/env python3
"""Open a machine's real Firefox profile in a throwaway headless Wayland session.

From a flake's nixosConfigurations entry it builds the user's home-manager
files, copies the Mozilla directories into a temporary HOME, runs the
machine's firefox-profile-setup on the copy, and starts the machine's
Firefox, with the machine's enterprise policies built in, inside a headless
sway reachable over VNC on 127.0.0.1. Everything is torn down on Ctrl-C or
SIGTERM.
"""

import argparse
import json
import os
import re
import shutil
import signal
import socket
import stat
import subprocess
import sys
import tempfile
import time

PROG = "firefox-repro"
POLICIES_ETC = "firefox/policies/policies.json"
NIX = ["nix", "--extra-experimental-features", "nix-command flakes"]

# Variables that would connect the session to the caller's desktop or
# point it at the caller's files.
DROPPED_ENV = (
    "WAYLAND_DISPLAY",
    "WAYLAND_SOCKET",
    "DISPLAY",
    "SWAYSOCK",
    "I3SOCK",
    "NIRI_SOCKET",
    "DBUS_SESSION_BUS_ADDRESS",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_CACHE_HOME",
    "XDG_STATE_HOME",
)

SWAY_CONFIG = """\
output HEADLESS-1 resolution {resolution}
default_border none
xwayland disable
"""


class Failure(Exception):
    pass


class Stop(Exception):
    pass


def parse_args(argv):
    parser = argparse.ArgumentParser(
        prog=PROG,
        description="Open a machine's Firefox profile, built from its NixOS configuration, in a headless sway over VNC.",
    )
    parser.add_argument(
        "--flake",
        default=".",
        metavar="REF",
        help="flake with the machine (default: .); a local directory is passed as a path, so uncommitted changes to tracked files count",
    )
    parser.add_argument("--machine", required=True, metavar="NAME", help="nixosConfigurations entry")
    parser.add_argument("--user", metavar="NAME", help="home-manager user (default: the only one)")
    parser.add_argument("--profile", metavar="NAME", help="Firefox profile (default: the default profile)")
    parser.add_argument(
        "--without-policy",
        action="append",
        default=[],
        metavar="NAME",
        help="drop this enterprise policy (repeatable)",
    )
    parser.add_argument("--port", type=port_number, default=5910, metavar="N", help="VNC port on 127.0.0.1 (default: 5910)")
    parser.add_argument("--resolution", type=resolution, default="1400x900", metavar="WxH", help="screen size (default: 1400x900)")
    parser.add_argument("--marionette", action="store_true", help="start Firefox with Marionette and system access")
    parser.add_argument("--keep", action="store_true", help="leave the temporary HOME and logs")
    return parser.parse_args(argv)


def port_number(text):
    try:
        n = int(text)
    except ValueError:
        raise argparse.ArgumentTypeError(f"not a number: {text!r}")
    if not 1 <= n <= 65535:
        raise argparse.ArgumentTypeError(f"out of range: {n}")
    return n


def resolution(text):
    if not re.fullmatch(r"[1-9][0-9]*x[1-9][0-9]*", text):
        raise argparse.ArgumentTypeError(f"not WIDTHxHEIGHT: {text!r}")
    return text


def flake_ref(arg, cwd):
    """A local directory becomes an absolute path, which nix reads as the
    git checkout's working tree (or a plain path outside git); anything
    else is passed on as a flake reference."""
    if ":" not in arg.split("#", 1)[0] and os.path.isdir(os.path.join(cwd, arg)):
        return os.path.normpath(os.path.join(cwd, arg))
    return arg


def nix_string(s):
    """s as a Nix double-quoted string literal."""
    out = s.replace("\\", "\\\\").replace('"', '\\"').replace("$", "\\$")
    out = out.replace("\n", "\\n").replace("\r", "\\r").replace("\t", "\\t")
    return f'"{out}"'


def nix_opt_string(s):
    return "null" if s is None else nix_string(s)


def machine_attr(ref, machine, path):
    """The installable of an attribute of a machine's config."""
    return f"{ref}#nixosConfigurations.{nix_string(machine)}.config{'.' + path if path else ''}"


def info_expr(user):
    """--apply function over a machine's config: what the profile copy needs.
    The spec and policies are read here, so the caller needs no store path
    built beforehand."""
    return f"""c:
let
  wanted = {nix_opt_string(user)};
  users = builtins.attrNames (c.home-manager.users or {{ }});
  user = if wanted != null then wanted else if builtins.length users == 1 then builtins.head users else null;
in
if user == null || !(builtins.elem user users) then
  {{ inherit users; }}
else
  let
    hm = c.home-manager.users.${{user}};
    ff = hm.programs.firefox;
    setup = builtins.filter (p: (p.name or "") == "firefox-profile-setup") hm.home.packages;
    etc = c.environment.etc;
  in
  {{
    inherit users user;
    home = hm.home.homeDirectory;
    profilesPath = ff.profilesPath;
    profiles = builtins.mapAttrs (_: p: {{ inherit (p) path isDefault; }}) ff.profiles;
    homeFiles = hm.home-files.drvPath;
    profileSetup = if setup == [ ] then null else (builtins.head setup).drvPath;
    spec = if ff ? profileSetupSpec then builtins.fromJSON (builtins.readFile ff.profileSetupSpec) else null;
    policies =
      if etc ? {nix_string(POLICIES_ETC)} then builtins.fromJSON (builtins.readFile etc.{nix_string(POLICIES_ETC)}.source) else null;
  }}
"""


def firefox_expr(policies):
    """--apply function over the machine's programs.firefox: the package on
    its PATH, with the policies built in, since /etc cannot be written."""
    override = "p" if policies is None else f"p.override {{ extraPolicies = builtins.fromJSON {nix_string(json.dumps(policies))}; }}"
    return f"""f:
let
  p = f.finalPackage or f.package;
  q = {override};
in
{{ drvPath = q.drvPath; mainProgram = q.meta.mainProgram or q.pname; }}
"""


def choose_user(info, wanted):
    if "user" in info:
        return info["user"]
    users = ", ".join(info["users"]) or "none"
    if wanted is not None:
        raise Failure(f"no home-manager user {wanted!r} (users: {users})")
    raise Failure(f"pick a home-manager user with --user (users: {users})")


def choose_profile(profiles, wanted):
    known = ", ".join(sorted(profiles)) or "none"
    if wanted is not None:
        if wanted not in profiles:
            raise Failure(f"no Firefox profile {wanted!r} (profiles: {known})")
        return wanted
    defaults = sorted(n for n, p in profiles.items() if p["isDefault"])
    if len(defaults) != 1:
        raise Failure(f"no single default Firefox profile, pick one with --profile (profiles: {known})")
    return defaults[0]


def drop_policies(doc, names):
    """The policies of a policies.json document without the named ones."""
    policies = dict(doc.get("policies", {}))
    unknown = [n for n in names if n not in policies]
    if unknown:
        known = ", ".join(sorted(policies)) or "none"
        raise Failure(f"no policy {', '.join(unknown)} (policies: {known})")
    for n in names:
        del policies[n]
    return policies


def home_relative(path, home):
    """path relative to home; path is absolute or already home-relative."""
    if not path.startswith("/"):
        return os.path.normpath(path)
    if path != home and not path.startswith(home.rstrip("/") + "/"):
        raise Failure(f"{path} is outside the home directory {home}")
    return os.path.relpath(path, home)


def rewrite_spec(spec, old_home, new_home):
    """The spec with every profile dir moved from old_home to new_home."""
    out = json.loads(json.dumps(spec))
    for profile in out["profiles"].values():
        profile["dir"] = os.path.join(new_home, home_relative(profile["dir"], old_home))
    return out


def copy_roots(profiles_path, home):
    """Home-relative directories to copy: the profiles' parent (Firefox's
    Mozilla directory) and ~/.mozilla, where Firefox reads managed storage
    and native messaging hosts wherever the profiles are."""
    roots = [os.path.dirname(home_relative(profiles_path, home)) or ".", ".mozilla"]
    return list(dict.fromkeys(roots))


def copy_home(home_files, roots, new_home):
    """Copy roots from home-manager's home-files, keeping store symlinks as
    home-manager does, with the copied directories and files writable."""
    for root in roots:
        src = os.path.join(home_files, root)
        if not os.path.isdir(src):
            continue
        dst = os.path.join(new_home, root)
        os.makedirs(os.path.dirname(dst), exist_ok=True)
        shutil.copytree(src, dst, symlinks=True, dirs_exist_ok=True)
        for dirpath, dirnames, filenames in os.walk(dst):
            os.chmod(dirpath, os.stat(dirpath).st_mode | 0o700)
            for name in filenames:
                p = os.path.join(dirpath, name)
                if not os.path.islink(p):
                    os.chmod(p, os.stat(p).st_mode | 0o600)


def wayland_socket(run_dir):
    """The name of the Wayland socket in run_dir, or None."""
    for name in sorted(os.listdir(run_dir)):
        if re.fullmatch(r"wayland-[0-9]+", name) and stat.S_ISSOCK(os.lstat(os.path.join(run_dir, name)).st_mode):
            return name
    return None


def session_env(base, home, run_dir):
    env = {k: v for k, v in base.items() if k not in DROPPED_ENV}
    env["HOME"] = home
    env["XDG_RUNTIME_DIR"] = run_dir
    return env


def log(msg):
    print(f"{PROG}: {msg}", file=sys.stderr, flush=True)


def nix_json(args):
    r = subprocess.run(NIX + args, stdout=subprocess.PIPE, text=True)
    if r.returncode != 0:
        raise Failure(f"nix {args[0]} failed (exit {r.returncode})")
    return json.loads(r.stdout)


def build(drvs):
    """Build the drvs' out outputs: {drv: out path}."""
    res = nix_json(["build", "--no-link", "--json"] + [d + "^out" for d in drvs])
    return {r["drvPath"]: r["outputs"]["out"] for r in res}


class Session:
    def __init__(self, workdir, env, logs):
        self.workdir = workdir
        self.env = env
        self.logs = logs
        self.procs = []
        # Seconds each group gets after SIGTERM, then after SIGKILL.
        self.grace = (10, 5)

    def start(self, name, argv, extra_env):
        logf = open(os.path.join(self.logs, f"{name}.log"), "wb")
        try:
            p = subprocess.Popen(
                argv,
                env={**self.env, **extra_env},
                stdin=subprocess.DEVNULL,
                stdout=logf,
                stderr=subprocess.STDOUT,
                # Its own process group, so that teardown reaches its
                # children and the terminal's Ctrl-C reaches only us.
                start_new_session=True,
                cwd=self.workdir,
            )
        finally:
            logf.close()
        self.procs.append((name, p))
        return p

    def ended(self):
        """(name, status) of a process that has exited, or None."""
        for name, p in self.procs:
            if p.poll() is not None:
                return name, p.returncode
        return None

    def check(self):
        ended = self.ended()
        if ended:
            name, status = ended
            raise Failure(f"{name} exited (status {status}), see {self.logs}/{name}.log")

    def wait_for(self, what, pred, timeout):
        deadline = time.monotonic() + timeout
        while True:
            self.check()
            v = pred()
            if v:
                return v
            if time.monotonic() > deadline:
                raise Failure(f"timed out waiting for {what}, logs in {self.logs}")
            time.sleep(0.2)

    def stop(self):
        """Stop the processes in reverse start order: each group with
        SIGTERM, then SIGKILL if it outlives the grace period."""
        for _, p in reversed(self.procs):
            for sig, grace in zip((signal.SIGTERM, signal.SIGKILL), self.grace):
                if not group_alive(p):
                    break
                try:
                    os.killpg(p.pid, sig)
                except ProcessLookupError:
                    break
                deadline = time.monotonic() + grace
                while group_alive(p) and time.monotonic() < deadline:
                    time.sleep(0.1)
        self.procs = []


def group_alive(p):
    """Whether any process of p's group is left; reaps p itself, which
    would otherwise stay a member as a zombie."""
    p.poll()
    try:
        os.killpg(p.pid, 0)
        return True
    except ProcessLookupError:
        return False
    except PermissionError:
        return True


def port_open(port):
    with socket.socket() as s:
        s.settimeout(0.5)
        return s.connect_ex(("127.0.0.1", port)) == 0


def read_file(path):
    try:
        with open(path, encoding="utf-8") as f:
            return f.read().strip()
    except FileNotFoundError:
        return None


def on_signal(signum, frame):
    raise Stop()


def run(args):
    ref = flake_ref(args.flake, os.getcwd())

    if port_open(args.port):
        raise Failure(f"port {args.port} on 127.0.0.1 is in use")

    log(f"evaluating {args.machine} from {ref}")
    info = nix_json(["eval", "--json", machine_attr(ref, args.machine, ""), "--apply", info_expr(args.user)])
    user = choose_user(info, args.user)
    profile = choose_profile(info["profiles"], args.profile)
    policies = None
    if info["policies"] is not None:
        policies = drop_policies(info["policies"], args.without_policy)
    elif args.without_policy:
        raise Failure(f"{args.machine} has no Firefox policies to drop")

    log(f"evaluating Firefox of {args.machine}")
    ff = nix_json(["eval", "--json", machine_attr(ref, args.machine, "programs.firefox"), "--apply", firefox_expr(policies)])

    drvs = [info["homeFiles"], ff["drvPath"]] + ([info["profileSetup"]] if info["profileSetup"] else [])
    log("building")
    outs = build(drvs)

    workdir = tempfile.mkdtemp(prefix=f"{PROG}-")
    home = os.path.join(workdir, "home")
    run_dir = os.path.join(workdir, "run")
    session = None
    try:
        os.mkdir(home)
        os.mkdir(run_dir, 0o700)
        old_home = info["home"]
        copy_home(outs[info["homeFiles"]], copy_roots(info["profilesPath"], old_home), home)
        rel = home_relative(info["profilesPath"], old_home)
        profile_dir = os.path.join(home, rel, info["profiles"][profile]["path"])
        os.makedirs(profile_dir, exist_ok=True)
        env = session_env(os.environ, home, run_dir)

        if info["profileSetup"] and info["spec"] is not None:
            spec_path = os.path.join(workdir, "profile-setup.json")
            with open(spec_path, "w", encoding="utf-8") as f:
                json.dump(rewrite_spec(info["spec"], old_home, home), f)
            # The machine's wrapper passes its own --spec first; argparse
            # keeps the last one given.
            setup = os.path.join(outs[info["profileSetup"]], "bin", "firefox-profile-setup")
            log(f"running firefox-profile-setup {profile}")
            r = subprocess.run([setup, "--spec", spec_path, profile], env=env)
            if r.returncode != 0:
                raise Failure(f"firefox-profile-setup failed (exit {r.returncode})")
        else:
            log(f"{user} has no firefox-profile-setup, skipping it")

        sway_config = os.path.join(workdir, "sway.conf")
        with open(sway_config, "w", encoding="utf-8") as f:
            f.write(SWAY_CONFIG.format(resolution=args.resolution))

        session = Session(workdir, env, workdir)
        session.start(
            "sway",
            ["sway", "--config", sway_config],
            {"WLR_BACKENDS": "headless", "WLR_LIBINPUT_NO_DEVICES": "1", "WLR_RENDERER": "pixman"},
        )
        display = session.wait_for("sway's Wayland socket", lambda: wayland_socket(run_dir), 30)
        wl = {"WAYLAND_DISPLAY": display}
        session.start("wayvnc", ["wayvnc", "127.0.0.1", str(args.port)], wl)
        session.wait_for("wayvnc", lambda: port_open(args.port), 30)

        ff_argv = [os.path.join(outs[ff["drvPath"]], "bin", ff["mainProgram"]), "--no-remote", "--profile", profile_dir]
        ff_env = {**wl, "MOZ_ENABLE_WAYLAND": "1"}
        if args.marionette:
            ff_argv.append("--marionette")
            ff_env["MOZ_REMOTE_ALLOW_SYSTEM_ACCESS"] = "1"
        session.start("firefox", ff_argv + ["about:blank"], ff_env)

        lines = [
            f"VNC:             127.0.0.1:{args.port}",
            f"HOME:            {home}",
            f"profile:         {profile_dir}",
            f"XDG_RUNTIME_DIR: {run_dir}",
            f"WAYLAND_DISPLAY: {display}",
            f"logs:            {workdir}",
        ]
        if args.marionette:
            marionette = session.wait_for(
                "Marionette", lambda: read_file(os.path.join(profile_dir, "MarionetteActivePort")), 120
            )
            lines.append(f"Marionette:      127.0.0.1:{marionette}")
        print("\n".join(lines), flush=True)
        log("running; Ctrl-C stops it")
        while session.ended() is None:
            time.sleep(0.5)
        if session.ended() != ("firefox", 0):
            session.check()
        log("firefox exited")
    finally:
        signal.signal(signal.SIGINT, signal.SIG_IGN)
        signal.signal(signal.SIGTERM, signal.SIG_IGN)
        if session is not None:
            log("stopping")
            session.stop()
        shutil.rmtree(run_dir, ignore_errors=True)
        if args.keep:
            log(f"kept {workdir}")
        else:
            shutil.rmtree(workdir, ignore_errors=True)


def main(argv=None):
    args = parse_args(argv)
    # SIGINT too: a shell starts background jobs with it ignored.
    for sig in (signal.SIGINT, signal.SIGTERM, signal.SIGHUP):
        signal.signal(sig, on_signal)
    try:
        run(args)
    except Stop:
        return 0
    except Failure as e:
        log(str(e))
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
