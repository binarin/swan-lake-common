import io
import json
import os
import tempfile
import unittest

import firefox_profile_setup as fps

BW = "_446900e4-71c2-419f-a6a7-df9c091e268b_-browser-action"
UBO = "ublock0_raymondhill_net-browser-action"
SB = "_3c078156-979c-498b-8990-85f7987dd929_-browser-action"

TOOLBAR = {
    "nav-bar": ["back-button", "spring", "urlbar-container", "spring", BW, "downloads-button"],
    "unified-extensions-area": [UBO],
}


class MergeToolbarTest(unittest.TestCase):
    def test_fresh_profile(self):
        state = fps.merge_toolbar(None, TOOLBAR)
        self.assertEqual(
            state["placements"]["nav-bar"],
            [
                "back-button",
                "customizableui-special-spring1",
                "urlbar-container",
                "customizableui-special-spring2",
                BW,
                "downloads-button",
            ],
        )
        self.assertEqual(state["placements"]["unified-extensions-area"], [UBO])
        self.assertEqual(state["newElementCount"], 2)
        self.assertEqual(state["currentVersion"], fps.TOOLBAR_STATE_VERSION)
        self.assertEqual(state["seen"], sorted([BW, UBO]))
        self.assertEqual(fps.merge_toolbar(state, TOOLBAR), state)

    def test_merges_into_existing_state(self):
        state = {
            "placements": {
                "nav-bar": [
                    "customizableui-special-spring7",
                    "downloads-button",
                    "back-button",
                    SB,
                    "customizableui-special-spacer3",
                    "urlbar-container",
                    UBO,
                ],
                "unified-extensions-area": [BW, "other-browser-action"],
                "PersonalToolbar": ["personal-bookmarks", "downloads-button"],
            },
            "seen": ["developer-button"],
            "dirtyAreaCache": ["nav-bar"],
            "currentVersion": 23,
            "newElementCount": 7,
        }
        merged = fps.merge_toolbar(state, TOOLBAR)
        # Sidebery's button stays after back-button, the widget it followed;
        # the declared springs take over spring7 and get one new id; the
        # undeclared spacer goes.
        self.assertEqual(
            merged["placements"]["nav-bar"],
            [
                "back-button",
                SB,
                "customizableui-special-spring7",
                "urlbar-container",
                "customizableui-special-spring8",
                BW,
                "downloads-button",
            ],
        )
        # Bitwarden's button moved to the nav-bar, so nothing declared
        # preceded the other one.
        self.assertEqual(merged["placements"]["unified-extensions-area"], ["other-browser-action", UBO])
        self.assertEqual(merged["placements"]["PersonalToolbar"], ["personal-bookmarks"])
        self.assertEqual(merged["newElementCount"], 8)
        self.assertEqual(merged["currentVersion"], 23)
        self.assertEqual(merged["dirtyAreaCache"], ["nav-bar"])
        self.assertEqual(merged["seen"], ["developer-button"] + sorted([BW, UBO]))
        self.assertEqual(fps.merge_toolbar(merged, TOOLBAR), merged)
        # The input is not modified.
        self.assertEqual(state["newElementCount"], 7)

    def test_undeclared_widget_before_any_declared_stays_first(self):
        state = {"placements": {"nav-bar": [SB, "urlbar-container"]}}
        merged = fps.merge_toolbar(state, {"nav-bar": ["back-button", "urlbar-container"]})
        self.assertEqual(merged["placements"]["nav-bar"], [SB, "back-button", "urlbar-container"])


class ToolbarPrefTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.profile = self.tmp.name
        self.prefs = os.path.join(self.profile, "prefs.js")

    def tearDown(self):
        self.tmp.cleanup()

    def run_setup(self, toolbar=TOOLBAR):
        out = io.StringIO()
        fps.setup_profile(self.profile, {}, toolbar=toolbar, out=out)
        return out.getvalue().splitlines()

    def state(self):
        p = fps.Prefs(self.profile)
        return json.loads(p.get_string(fps.TOOLBAR_PREF))

    def test_never_started_profile_and_rerun(self):
        self.assertEqual(
            self.run_setup(),
            [
                "toolbar: nav-bar set",
                "toolbar: unified-extensions-area set",
                "toolbar: marked introduced: back-button, downloads-button, urlbar-container",
            ],
        )
        self.assertEqual(self.state()["placements"]["unified-extensions-area"], [UBO])
        prefs = fps.Prefs(self.profile)
        self.assertEqual(prefs.get_raw(fps.INTRODUCED_PREF + "downloads-button"), "true")
        self.assertIsNone(prefs.get_raw(fps.INTRODUCED_PREF + BW))
        self.assertEqual(prefs.get_raw(fps.PROTON_PREF), "3")
        with open(self.prefs) as f:
            before = f.read()
        self.assertEqual(
            self.run_setup(),
            ["toolbar: nav-bar set (unchanged)", "toolbar: unified-extensions-area set (unchanged)"],
        )
        with open(self.prefs) as f:
            self.assertEqual(f.read(), before)

    def test_replaces_the_pref_and_keeps_other_lines(self):
        old = json.dumps({"placements": {"nav-bar": ["urlbar-container", "a\"b"]}, "currentVersion": 28})
        with open(self.prefs, "w") as f:
            f.write('// comment\nuser_pref("a.b", 1);\n')
            f.write(f"user_pref({json.dumps(fps.TOOLBAR_PREF)}, {json.dumps(old)});\n")
            f.write('user_pref("c.d", "\\u00e9");\n')
        self.run_setup()
        self.assertIsNone(fps.Prefs(self.profile).get_raw(fps.PROTON_PREF))
        with open(self.prefs) as f:
            lines = f.read().splitlines()
        self.assertEqual(lines[0:2], ["// comment", 'user_pref("a.b", 1);'])
        self.assertEqual(lines[3], 'user_pref("c.d", "\\u00e9");')
        self.assertTrue(lines[2].startswith(f'user_pref("{fps.TOOLBAR_PREF}", '))
        self.assertEqual(self.state()["placements"]["nav-bar"][2:4], ["urlbar-container", 'a"b'])

    def test_drops_declared_builtins_from_seen(self):
        old = {
            "placements": {"nav-bar": ["back-button", "urlbar-container", BW, "downloads-button"]},
            "seen": ["profiler-button", "back-button", BW, "downloads-button", "urlbar-container", UBO],
            "currentVersion": 23,
        }
        with open(self.prefs, "w") as f:
            f.write(f"user_pref({json.dumps(fps.TOOLBAR_PREF)}, {json.dumps(json.dumps(old))});\n")
        report = self.run_setup()
        self.assertIn("toolbar: dropped from seen: back-button, downloads-button, urlbar-container", report)
        # Firefox's own entries and the extension buttons stay.
        self.assertEqual(self.state()["seen"], ["profiler-button", BW, UBO])
        self.assertEqual(fps.Prefs(self.profile).get_raw(fps.SEEN_CLEANED_PREF), "true")
        self.assertEqual(
            self.run_setup(),
            ["toolbar: nav-bar set (unchanged)", "toolbar: unified-extensions-area set (unchanged)"],
        )

    def test_cleaned_profile_keeps_seen(self):
        # Firefox puts API built-ins it registers, such as developer-button,
        # back into seen; a cleaned profile leaves them there.
        toolbar = {"nav-bar": ["developer-button", BW]}
        self.run_setup(toolbar)
        self.assertEqual(self.state()["seen"], [BW])
        state = self.state()
        state["seen"].append("developer-button")
        prefs = fps.Prefs(self.profile)
        prefs.set_string(fps.TOOLBAR_PREF, json.dumps(state))
        prefs.write()
        self.assertEqual(self.run_setup(toolbar), ["toolbar: nav-bar set (unchanged)"])
        self.assertEqual(self.state()["seen"], [BW, "developer-button"])

    def test_refuses_duplicates_and_bad_state(self):
        with self.assertRaises(fps.Refusal):
            self.run_setup({"nav-bar": [BW], "unified-extensions-area": [BW]})
        with open(self.prefs, "w") as f:
            f.write(f'user_pref("{fps.TOOLBAR_PREF}", "[1]");\n')
        with self.assertRaises(fps.Refusal):
            self.run_setup()


if __name__ == "__main__":
    unittest.main()
