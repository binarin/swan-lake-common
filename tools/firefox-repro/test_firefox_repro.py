import contextlib
import io
import os
import socket
import stat
import tempfile
import unittest

import firefox_repro as fr


def parse(*argv):
    with contextlib.redirect_stderr(io.StringIO()):
        return fr.parse_args(list(argv))


class ArgsTest(unittest.TestCase):
    def test_defaults(self):
        a = parse("--machine", "m")
        self.assertEqual(a.flake, ".")
        self.assertIsNone(a.user)
        self.assertIsNone(a.profile)
        self.assertEqual(a.without_policy, [])
        self.assertEqual(a.port, 5910)
        self.assertFalse(a.marionette)
        self.assertFalse(a.keep)

    def test_repeated_policies(self):
        a = parse("--machine", "m", "--without-policy", "Proxy", "--without-policy", "DNSOverHTTPS")
        self.assertEqual(a.without_policy, ["Proxy", "DNSOverHTTPS"])

    def test_machine_required(self):
        with self.assertRaises(SystemExit):
            parse()

    def test_bad_port(self):
        for p in ("0", "65536", "x"):
            with self.assertRaises(SystemExit):
                parse("--machine", "m", "--port", p)

    def test_bad_resolution(self):
        with self.assertRaises(SystemExit):
            parse("--machine", "m", "--resolution", "1400")


class FlakeRefTest(unittest.TestCase):
    def test_local_dirs_become_absolute(self):
        with tempfile.TemporaryDirectory() as d:
            os.mkdir(os.path.join(d, "sub"))
            self.assertEqual(fr.flake_ref(".", d), d)
            self.assertEqual(fr.flake_ref("sub", d), os.path.join(d, "sub"))
            self.assertEqual(fr.flake_ref(d, "/"), d)

    def test_references_pass_through(self):
        with tempfile.TemporaryDirectory() as d:
            for ref in ("github:o/r", f"path:{d}", f"git+file://{d}", "missing-dir"):
                self.assertEqual(fr.flake_ref(ref, d), ref)


class NixStringTest(unittest.TestCase):
    def test_escapes(self):
        self.assertEqual(fr.nix_string("plain"), '"plain"')
        self.assertEqual(fr.nix_string('a"b\\c'), '"a\\"b\\\\c"')
        self.assertEqual(fr.nix_string("${x} $y"), '"\\${x} \\$y"')
        self.assertEqual(fr.nix_string("a\nb\tc"), '"a\\nb\\tc"')

    def test_machine_attr_quotes_the_name(self):
        self.assertEqual(
            fr.machine_attr("/f", "a.b", "programs.firefox"),
            '/f#nixosConfigurations."a.b".config.programs.firefox',
        )
        self.assertEqual(fr.machine_attr("/f", "m", ""), '/f#nixosConfigurations."m".config')

    def test_firefox_expr(self):
        self.assertIn("q = p;", fr.firefox_expr(None))
        e = fr.firefox_expr({"A": "${x}"})
        self.assertIn('extraPolicies = builtins.fromJSON "{\\"A\\": \\"\\${x}\\"}"', e)


class ChoiceTest(unittest.TestCase):
    def test_user(self):
        self.assertEqual(fr.choose_user({"users": ["a"], "user": "a"}, None), "a")
        with self.assertRaisesRegex(fr.Failure, "--user"):
            fr.choose_user({"users": ["a", "b"]}, None)
        with self.assertRaisesRegex(fr.Failure, "no home-manager user 'c'"):
            fr.choose_user({"users": ["a", "b"]}, "c")

    def test_profile(self):
        profiles = {
            "main": {"path": "p1", "isDefault": True},
            "work": {"path": "p2", "isDefault": False},
        }
        self.assertEqual(fr.choose_profile(profiles, None), "main")
        self.assertEqual(fr.choose_profile(profiles, "work"), "work")
        with self.assertRaisesRegex(fr.Failure, "profiles: main, work"):
            fr.choose_profile(profiles, "other")
        profiles["work"]["isDefault"] = True
        with self.assertRaisesRegex(fr.Failure, "--profile"):
            fr.choose_profile(profiles, None)


class PoliciesTest(unittest.TestCase):
    doc = {"policies": {"Proxy": {"Mode": "manual"}, "DisableAppUpdate": True}}

    def test_drop(self):
        self.assertEqual(fr.drop_policies(self.doc, ["Proxy"]), {"DisableAppUpdate": True})
        self.assertIn("Proxy", self.doc["policies"])

    def test_keep_all(self):
        self.assertEqual(fr.drop_policies(self.doc, []), self.doc["policies"])

    def test_unknown(self):
        with self.assertRaisesRegex(fr.Failure, "no policy Prox .*DisableAppUpdate, Proxy"):
            fr.drop_policies(self.doc, ["Prox"])


class SpecTest(unittest.TestCase):
    spec = {
        "profiles": {
            "a": {"dir": "/home/u/.config/mozilla/firefox/a", "extensions": {}},
            "b": {"dir": "/home/u/.config/mozilla/firefox/b", "extensions": {"x": {"id": "i"}}},
        }
    }

    def test_rewrite(self):
        out = fr.rewrite_spec(self.spec, "/home/u", "/tmp/h")
        self.assertEqual(out["profiles"]["a"]["dir"], "/tmp/h/.config/mozilla/firefox/a")
        self.assertEqual(out["profiles"]["b"]["dir"], "/tmp/h/.config/mozilla/firefox/b")
        self.assertEqual(out["profiles"]["b"]["extensions"], {"x": {"id": "i"}})
        self.assertEqual(self.spec["profiles"]["a"]["dir"], "/home/u/.config/mozilla/firefox/a")

    def test_outside_home(self):
        spec = {"profiles": {"a": {"dir": "/home/user2/x"}}}
        with self.assertRaisesRegex(fr.Failure, "outside"):
            fr.rewrite_spec(spec, "/home/u", "/tmp/h")


class CopyTest(unittest.TestCase):
    def test_roots(self):
        self.assertEqual(fr.copy_roots("/home/u/.config/mozilla/firefox", "/home/u"), [".config/mozilla", ".mozilla"])
        self.assertEqual(fr.copy_roots(".mozilla/firefox", "/home/u"), [".mozilla"])

    def test_copy_keeps_links_and_makes_dirs_writable(self):
        with tempfile.TemporaryDirectory() as d:
            src = os.path.join(d, "hf")
            prof = os.path.join(src, ".config/mozilla/firefox/p")
            os.makedirs(prof)
            target = os.path.join(d, "store-user.js")
            with open(target, "w") as f:
                f.write("x")
            os.symlink(target, os.path.join(prof, "user.js"))
            with open(os.path.join(prof, "plain"), "w") as f:
                f.write("y")
            os.makedirs(os.path.join(src, ".config/other"))
            for dirpath, _, files in os.walk(src):
                for name in files:
                    p = os.path.join(dirpath, name)
                    if not os.path.islink(p):
                        os.chmod(p, 0o444)
                os.chmod(dirpath, 0o555)
            home = os.path.join(d, "home")
            os.mkdir(home)
            try:
                fr.copy_home(src, [".config/mozilla", ".mozilla"], home)
                copied = os.path.join(home, ".config/mozilla/firefox/p")
                self.assertEqual(os.readlink(os.path.join(copied, "user.js")), target)
                self.assertTrue(os.stat(copied).st_mode & stat.S_IWUSR)
                self.assertTrue(os.stat(os.path.join(copied, "plain")).st_mode & stat.S_IWUSR)
                self.assertFalse(os.path.exists(os.path.join(home, ".config/other")))
                self.assertFalse(os.path.exists(os.path.join(home, ".mozilla")))
            finally:
                for dirpath, _, _ in os.walk(src):
                    os.chmod(dirpath, 0o755)


class SessionTest(unittest.TestCase):
    def test_wayland_socket(self):
        with tempfile.TemporaryDirectory() as d:
            self.assertIsNone(fr.wayland_socket(d))
            open(os.path.join(d, "wayland-1.lock"), "w").close()
            open(os.path.join(d, "wayland-0"), "w").close()
            self.assertIsNone(fr.wayland_socket(d))
            s = socket.socket(socket.AF_UNIX)
            try:
                s.bind(os.path.join(d, "wayland-1"))
                self.assertEqual(fr.wayland_socket(d), "wayland-1")
            finally:
                s.close()

    def test_env(self):
        base = {"PATH": "/bin", "WAYLAND_DISPLAY": "wayland-0", "DBUS_SESSION_BUS_ADDRESS": "x", "HOME": "/home/u"}
        env = fr.session_env(base, "/tmp/h", "/tmp/r")
        self.assertEqual(env, {"PATH": "/bin", "HOME": "/tmp/h", "XDG_RUNTIME_DIR": "/tmp/r"})

    def test_stop_reaches_the_group(self):
        with tempfile.TemporaryDirectory() as d:
            s = fr.Session(d, dict(os.environ), d)
            s.grace = (0.5, 5)
            # The child ignores SIGTERM in a shell that exits on it.
            ready = os.path.join(d, "ready")
            s.start("t", ["sh", "-c", f"sh -c 'trap \"\" TERM; touch {ready}; sleep 60' & sleep 60"], {})
            p = s.procs[0][1]
            s.wait_for("the child", lambda: os.path.exists(ready), 10)
            s.stop()
            self.assertFalse(fr.group_alive(p))


if __name__ == "__main__":
    unittest.main()
