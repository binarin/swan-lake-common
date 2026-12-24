import io
import json
import os
import subprocess
import sys
import tempfile
import unittest

import firefox_profile_setup as fps

SIDEBERY = "{3c078156-979c-498b-8990-85f7987dd929}"
OTHER = "other@example.org"

EXTENSIONS = {
    "sidebery": {
        "id": SIDEBERY,
        "commands": {"_execute_sidebar_action": "Alt+E", "unused": None},
    },
}


class ProfileTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.profile = self.tmp.name
        self.path = os.path.join(self.profile, fps.SETTINGS_FILE)

    def tearDown(self):
        self.tmp.cleanup()

    def write(self, data):
        with open(self.path, "w") as f:
            f.write(data if isinstance(data, str) else json.dumps(data))

    def read(self):
        with open(self.path) as f:
            return json.load(f)

    def run_setup(self, extensions=EXTENSIONS):
        out = io.StringIO()
        fps.setup_profile(self.profile, extensions, out=out)
        return out.getvalue().splitlines()

    def entry(self, data, command, addon_id=SIDEBERY):
        [entry] = [e for e in data["commands"][command]["precedenceList"] if e["id"] == addon_id]
        return entry

    def test_new_file(self):
        report = self.run_setup()
        data = self.read()
        self.assertEqual(data["version"], 4)
        entry = self.entry(data, "_execute_sidebar_action")
        self.assertEqual(entry["value"], {"shortcut": "Alt+E"})
        self.assertIs(entry["enabled"], True)
        self.assertIsInstance(entry["installDate"], int)
        self.assertEqual(self.entry(data, "unused")["value"], {"shortcut": ""})
        self.assertEqual(
            report,
            ["sidebery: _execute_sidebar_action = Alt+E", "sidebery: unused = disabled"],
        )

    def test_merge_keeps_other_entries(self):
        existing = {
            "version": 3,
            "prefs": {"homepage": {"precedenceList": [{"id": OTHER, "value": 1}]}},
            "commands": {
                "_execute_sidebar_action": {
                    "precedenceList": [
                        {"id": OTHER, "installDate": 5, "value": {"shortcut": "Alt+O"}, "enabled": True},
                        {
                            "id": SIDEBERY,
                            "installDate": 7,
                            "value": {"shortcut": "Alt+Q", "description": "kept"},
                            "enabled": True,
                        },
                    ]
                },
                "undeclared": {
                    "precedenceList": [{"id": SIDEBERY, "installDate": 7, "value": {"shortcut": "Alt+U"}}]
                },
            },
        }
        self.write(existing)
        self.run_setup()
        data = self.read()
        self.assertEqual(data["version"], 3)
        self.assertEqual(data["prefs"], existing["prefs"])
        self.assertEqual(data["commands"]["undeclared"], existing["commands"]["undeclared"])
        self.assertEqual(
            self.entry(data, "_execute_sidebar_action", OTHER),
            existing["commands"]["_execute_sidebar_action"]["precedenceList"][0],
        )
        entry = self.entry(data, "_execute_sidebar_action")
        self.assertEqual(entry["installDate"], 7)
        self.assertEqual(entry["value"], {"shortcut": "Alt+E", "description": "kept"})

    def test_idempotent(self):
        self.run_setup()
        first = self.read()
        mtime = os.stat(self.path).st_mtime_ns
        report = self.run_setup()
        self.assertEqual(self.read(), first)
        self.assertEqual(os.stat(self.path).st_mtime_ns, mtime)
        self.assertTrue(all(line.endswith("(unchanged)") for line in report))

    def assert_refused(self, content):
        self.write(content)
        with open(self.path) as f:
            before = f.read()
        with self.assertRaises(fps.Refusal):
            self.run_setup()
        with open(self.path) as f:
            self.assertEqual(f.read(), before)
        self.assertEqual(
            [n for n in os.listdir(self.profile) if n != ".parentlock"],
            [fps.SETTINGS_FILE],
        )

    def test_refuses_unparseable(self):
        self.assert_refused('{"version": 4, ')

    def test_refuses_non_object(self):
        self.assert_refused("[]")

    def test_refuses_missing_precedence_list(self):
        self.assert_refused({"version": 4, "prefs": {"x": {"precedenceList": []}, "y": {}}})

    def test_refuses_non_array_precedence_list(self):
        self.assert_refused({"version": 4, "commands": {"x": {"precedenceList": {}}}})

    def test_refuses_non_object_type(self):
        self.assert_refused({"version": 4, "commands": []})

    def test_refuses_missing_profile(self):
        with self.assertRaises(fps.Refusal):
            fps.setup_profile(os.path.join(self.profile, "absent"), EXTENSIONS, out=io.StringIO())

    def test_refuses_live_symlink_lock(self):
        os.symlink(f"127.0.0.1:+{os.getpid()}", os.path.join(self.profile, "lock"))
        with self.assertRaises(fps.Refusal):
            self.run_setup()
        self.assertFalse(os.path.exists(self.path))

    def test_ignores_stale_symlink_lock(self):
        child = subprocess.run([sys.executable, "-c", "import os; print(os.getpid())"],
                               capture_output=True, text=True, check=True)
        os.symlink(f"127.0.0.1:+{child.stdout.strip()}", os.path.join(self.profile, "lock"))
        self.run_setup()
        self.assertTrue(os.path.exists(self.path))

    def test_refuses_held_parentlock(self):
        holder = subprocess.Popen(
            [
                sys.executable,
                "-c",
                "import fcntl, os, sys\n"
                "fd = os.open(sys.argv[1], os.O_RDWR | os.O_CREAT)\n"
                "fcntl.lockf(fd, fcntl.LOCK_EX)\n"
                "print('locked', flush=True)\n"
                "sys.stdin.read()\n",
                os.path.join(self.profile, ".parentlock"),
            ],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            text=True,
        )
        try:
            self.assertEqual(holder.stdout.readline().strip(), "locked")
            with self.assertRaises(fps.Refusal):
                self.run_setup()
            self.assertFalse(os.path.exists(self.path))
        finally:
            holder.stdin.close()
            holder.wait()
            holder.stdout.close()

    def test_main_unknown_profile_and_refusal_exit_codes(self):
        spec = os.path.join(self.profile, "spec.json")
        with open(spec, "w") as f:
            json.dump({"profiles": {"p": {"dir": self.profile, "extensions": EXTENSIONS}}}, f)
        self.assertEqual(fps.main(["--spec", spec, "nope"]), 2)
        self.write("not json")
        self.assertEqual(fps.main(["--spec", spec, "p"]), 1)
        os.unlink(self.path)
        self.assertEqual(fps.main(["--spec", spec, "p"]), 0)
        self.assertEqual(self.entry(self.read(), "_execute_sidebar_action")["value"]["shortcut"], "Alt+E")


if __name__ == "__main__":
    unittest.main()
