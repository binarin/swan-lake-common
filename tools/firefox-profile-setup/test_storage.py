import io
import json
import os
import sqlite3
import stat
import struct
import tempfile
import unittest

import cramjam

import firefox_profile_setup as fps
import moz_idb

SINGLE_FILE = "{531906d3-e22f-4a6c-a102-8057b88a1a63}"
UUID = "0b5c4e9e-1111-4222-8333-944455556666"


# Test-side encoders, following Key.cpp and StructuredClone.cpp.

def encode_key(s):
    out = bytearray([moz_idb.KEY_STRING])
    units = struct.unpack(f"<{len(s.encode('utf-16-le', 'surrogatepass')) // 2}H",
                          s.encode("utf-16-le", "surrogatepass"))
    for c in units:
        if c <= 0x7E:
            out.append(c + 1)
        elif c <= 0x3FFF + 0x7F:
            c = c - 0x7F + 0x8000
            out += bytes([c >> 8, c & 0xFF])
        else:
            c = (c << 6) | 0xC00000
            out += bytes([(c >> 16) & 0xFF, (c >> 8) & 0xFF, c & 0xFF])
    return bytes(out)


def pair(tag, data=0):
    return struct.pack("<Q", (tag << 32) | data)


def enc_string(s):
    try:
        raw = s.encode("latin-1")
        out = pair(moz_idb.TAG_STRING, len(raw) | 0x80000000)
    except UnicodeEncodeError:
        raw = s.encode("utf-16-le")
        out = pair(moz_idb.TAG_STRING, len(raw) // 2)
    return out + raw + b"\0" * (-len(raw) % 8)


def enc_value(v):
    if v is None:
        return pair(moz_idb.TAG_NULL)
    if v is moz_idb.UNDEFINED:
        return pair(moz_idb.TAG_UNDEFINED)
    if isinstance(v, bool):
        return pair(moz_idb.TAG_BOOLEAN, int(v))
    if isinstance(v, int):
        return pair(moz_idb.TAG_INT32, v & 0xFFFFFFFF)
    if isinstance(v, float):
        return struct.pack("<d", v)
    if isinstance(v, str):
        return enc_string(v)
    if isinstance(v, list):
        out = pair(moz_idb.TAG_ARRAY, len(v))
        for i, x in enumerate(v):
            out += pair(moz_idb.TAG_INT32, i) + enc_value(x)
        return out + pair(moz_idb.TAG_END_OF_KEYS)
    if isinstance(v, dict):
        out = pair(moz_idb.TAG_OBJECT)
        for k, x in v.items():
            out += enc_string(k) + enc_value(x)
        return out + pair(moz_idb.TAG_END_OF_KEYS)
    if isinstance(v, bytes):
        return v
    raise TypeError(v)


def clone(v):
    return pair(moz_idb.TAG_HEADER, 3) + enc_value(v)


def make_db(path, items, raw=None):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    conn = sqlite3.connect(path)
    conn.execute("CREATE TABLE object_store (id INTEGER PRIMARY KEY, name TEXT)")
    conn.execute("CREATE TABLE object_data (object_store_id INTEGER, key BLOB, data BLOB, file_ids TEXT)")
    conn.execute("INSERT INTO object_store VALUES (1, ?)", (moz_idb.IDB_STORE,))
    for key, value in items.items():
        data = raw if raw is not None else clone(value)
        conn.execute(
            "INSERT INTO object_data VALUES (1, ?, ?, NULL)",
            (encode_key(key), bytes(cramjam.snappy.compress_raw(data))),
        )
    conn.commit()
    conn.close()


class DecoderTest(unittest.TestCase):
    def test_string_keys(self):
        for s in ["access", "profile___Default_Settings__", "ключ", "\u4e2d\u6587", "\U0001f600", ""]:
            self.assertEqual(moz_idb.decode_string_key(encode_key(s)), s)

    def test_refuses_non_string_key(self):
        with self.assertRaises(moz_idb.DecodeError):
            moz_idb.decode_string_key(b"\x10" + b"\0" * 8)

    def test_values(self):
        value = {
            "s": "plain",
            "u": "юникод",
            "n": -5,
            "big": 2147483647,
            "f": 1.5,
            "t": True,
            "z": None,
            "list": [1, "two", [3], {"four": 4}],
            "nested": {"a": {"b": "c"}},
        }
        self.assertEqual(moz_idb.decode_clone(clone(value)), value)

    def test_undefined_follows_json_stringify(self):
        value = {"kept": 1, "gone": moz_idb.UNDEFINED, "arr": [moz_idb.UNDEFINED, 2]}
        self.assertEqual(moz_idb.decode_clone(clone(value)), {"kept": 1, "arr": [None, 2]})

    def test_integer_property_keys(self):
        data = (pair(moz_idb.TAG_HEADER, 3) + pair(moz_idb.TAG_OBJECT)
                + pair(moz_idb.TAG_INT32, 7) + enc_string("x") + pair(moz_idb.TAG_END_OF_KEYS))
        self.assertEqual(moz_idb.decode_clone(data), {"7": "x"})

    def test_back_reference(self):
        shared = pair(moz_idb.TAG_ARRAY, 1) + pair(moz_idb.TAG_INT32, 0) + enc_string("x") + pair(moz_idb.TAG_END_OF_KEYS)
        data = (pair(moz_idb.TAG_HEADER, 3) + pair(moz_idb.TAG_OBJECT)
                + enc_string("a") + shared
                + enc_string("b") + pair(moz_idb.TAG_BACK_REFERENCE, 1)
                + pair(moz_idb.TAG_END_OF_KEYS))
        self.assertEqual(moz_idb.decode_clone(data), {"a": ["x"], "b": ["x"]})

    def test_refuses_cycle(self):
        data = (pair(moz_idb.TAG_HEADER, 3) + pair(moz_idb.TAG_OBJECT)
                + enc_string("self") + pair(moz_idb.TAG_BACK_REFERENCE, 0)
                + pair(moz_idb.TAG_END_OF_KEYS))
        with self.assertRaises(moz_idb.DecodeError):
            moz_idb.decode_clone(data)

    def test_refuses_non_json_types(self):
        map_tag = 0xFFFF0011
        date_tag = 0xFFFF0005
        for data in [pair(map_tag) + pair(moz_idb.TAG_END_OF_KEYS), pair(date_tag) + struct.pack("<d", 0.0)]:
            with self.assertRaises(moz_idb.DecodeError):
                moz_idb.decode_clone(pair(moz_idb.TAG_HEADER, 3) + data)

    def test_refuses_truncated(self):
        with self.assertRaises(moz_idb.DecodeError):
            moz_idb.decode_clone(clone({"a": "b"})[:-8])

    def test_read_storage(self):
        with tempfile.TemporaryDirectory() as tmp:
            db = os.path.join(tmp, "idb", moz_idb.IDB_FILE)
            make_db(db, {"access": {"url": "https://x"}, "n": 3})
            self.assertEqual(moz_idb.read_storage(db), {"access": {"url": "https://x"}, "n": 3})


class StorageTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.profile = os.path.join(self.tmp.name, "profile")
        os.mkdir(self.profile)
        self.secrets = os.path.join(self.tmp.name, "secrets")
        os.mkdir(self.secrets)
        self.js = fps.storage_file(self.profile, SINGLE_FILE)

    def tearDown(self):
        self.tmp.cleanup()

    def secret(self, name, value):
        path = os.path.join(self.secrets, name)
        with open(path, "w") as f:
            f.write(value)
        return path

    def storage(self, values):
        return {"single-file": {"id": SINGLE_FILE, "values": values}}

    def declared(self):
        return self.storage({
            "profile___Default_Settings__": {
                "saveToRestFormApi": True,
                "saveToRestFormApiToken": {"_secretFile": os.path.join(self.secrets, "token")},
            },
            "plain": "value",
        })

    def run_setup(self, storage):
        out = io.StringIO()
        fps.setup_profile(self.profile, {}, storage, out=out)
        return out.getvalue().splitlines()

    def read_js(self):
        with open(self.js) as f:
            return json.load(f)

    def write_prefs(self, uuids=True, migrated=True):
        lines = ['// Mozilla User Preferences\n', 'user_pref("browser.startup.page", 3);\n']
        if uuids:
            value = json.dumps(json.dumps({SINGLE_FILE: UUID, "other@x": "u2"}))
            lines.append(f'user_pref("{fps.UUIDS_PREF}", {value});\n')
        if migrated:
            lines.append(f'user_pref("{fps.MIGRATED_PREF}{SINGLE_FILE}", true);\n')
            lines.append(f'user_pref("{fps.MIGRATED_PREF}other@x", true);\n')
        with open(os.path.join(self.profile, "prefs.js"), "w") as f:
            f.writelines(lines)
        return lines

    def read_prefs(self):
        with open(os.path.join(self.profile, "prefs.js")) as f:
            return f.readlines()

    def idb_path(self):
        return moz_idb.database_path(self.profile, UUID)

    def test_fresh_profile(self):
        self.secret("token", "tok\n")
        report = self.run_setup(self.declared())
        self.assertEqual(self.read_js(), {
            "profile___Default_Settings__": {"saveToRestFormApi": True, "saveToRestFormApiToken": "tok"},
            "plain": "value",
        })
        self.assertEqual(stat.S_IMODE(os.stat(self.js).st_mode), 0o600)
        self.assertEqual(report, [
            "single-file: storage plain set",
            "single-file: storage profile___Default_Settings__ set",
        ])
        self.assertNotIn("tok", "\n".join(report))

    def test_idempotent(self):
        self.secret("token", "tok")
        self.run_setup(self.declared())
        mtime = os.stat(self.js).st_mtime_ns
        report = self.run_setup(self.declared())
        self.assertEqual(os.stat(self.js).st_mtime_ns, mtime)
        self.assertTrue(all(line.endswith("(unchanged)") for line in report), report)

    def test_missing_secret_skips_only_its_key(self):
        report = self.run_setup(self.declared())
        self.assertEqual(self.read_js(), {"plain": "value"})
        [skipped] = [line for line in report if "skipped" in line]
        self.assertTrue(skipped.startswith("single-file: storage profile___Default_Settings__ skipped"))
        self.assertIn(os.path.join(self.secrets, "token"), skipped)

    def test_all_secrets_missing_writes_nothing(self):
        storage = self.storage({"k": {"_secretFile": os.path.join(self.secrets, "absent")}})
        report = self.run_setup(storage)
        self.assertFalse(os.path.exists(os.path.join(self.profile, "browser-extension-data")))
        self.assertEqual(len(report), 1)
        self.assertIn("skipped", report[0])

    def test_main_exits_zero_with_skipped_secret(self):
        spec = os.path.join(self.tmp.name, "spec.json")
        with open(spec, "w") as f:
            json.dump({"profiles": {"p": {"dir": self.profile, "extensions": {}, "storage": self.declared()}}}, f)
        self.assertEqual(fps.main(["--spec", spec, "p"]), 0)
        self.assertEqual(self.read_js(), {"plain": "value"})

    def test_merges_existing_storage_js(self):
        self.secret("token", "tok")
        os.makedirs(os.path.dirname(self.js))
        with open(self.js, "w") as f:
            json.dump({"other": [1], "profile___Default_Settings__": {"saveToRestFormApi": False, "kept": "x"}}, f)
        self.run_setup(self.declared())
        self.assertEqual(self.read_js(), {
            "other": [1],
            "plain": "value",
            "profile___Default_Settings__": {
                "saveToRestFormApi": True, "saveToRestFormApiToken": "tok", "kept": "x",
            },
        })

    def test_clears_migrated_pref_without_idb(self):
        self.secret("token", "tok")
        lines = self.write_prefs()
        self.run_setup(self.declared())
        self.assertEqual(self.read_prefs(), [l for l in lines if SINGLE_FILE + '", true' not in l])
        self.assertEqual(self.read_js()["plain"], "value")

    def test_merges_indexeddb(self):
        self.secret("token", "tok")
        lines = self.write_prefs()
        make_db(self.idb_path(), {
            "profile___Default_Settings__": {"saveToRestFormApi": False, "maxSize": 10},
            "rules": [],
            "plain": "old",
        })
        report = self.run_setup(self.declared())
        self.assertEqual(self.read_js(), {
            "profile___Default_Settings__": {
                "saveToRestFormApi": True, "saveToRestFormApiToken": "tok", "maxSize": 10,
            },
            "rules": [],
            "plain": "value",
        })
        self.assertFalse(os.path.exists(moz_idb.origin_dir(self.profile, UUID)))
        self.assertTrue(os.path.isdir(os.path.join(self.profile, "storage", "default")))
        self.assertEqual(self.read_prefs(), [l for l in lines if SINGLE_FILE + '", true' not in l])
        self.assertIn("single-file: storage rewritten from IndexedDB", report)

    def test_unchanged_indexeddb_is_left_alone(self):
        self.secret("token", "tok")
        lines = self.write_prefs()
        make_db(self.idb_path(), {
            "profile___Default_Settings__": {"saveToRestFormApi": True, "saveToRestFormApiToken": "tok"},
            "plain": "value",
        })
        report = self.run_setup(self.declared())
        self.assertTrue(os.path.exists(self.idb_path()))
        self.assertFalse(os.path.exists(self.js))
        self.assertEqual(self.read_prefs(), lines)
        self.assertTrue(all(line.endswith("(unchanged)") for line in report), report)

    def test_undecodable_indexeddb_refuses_and_changes_nothing(self):
        self.secret("token", "tok")
        lines = self.write_prefs()
        make_db(self.idb_path(), {"bad": None}, raw=pair(moz_idb.TAG_HEADER, 3) + pair(0xFFFF0011))
        with self.assertRaises(fps.Refusal):
            fps.setup_profile(self.profile, {"x": {"id": "x@y", "commands": {"c": "Alt+1"}}},
                              self.declared(), out=io.StringIO())
        self.assertTrue(os.path.exists(self.idb_path()))
        self.assertFalse(os.path.exists(self.js))
        self.assertFalse(os.path.exists(os.path.join(self.profile, fps.SETTINGS_FILE)))
        self.assertEqual(self.read_prefs(), lines)

    def test_refuses_unparseable_storage_js(self):
        os.makedirs(os.path.dirname(self.js))
        with open(self.js, "w") as f:
            f.write("{")
        with self.assertRaises(fps.Refusal):
            self.run_setup(self.storage({"plain": "value"}))
        with open(self.js) as f:
            self.assertEqual(f.read(), "{")


class PrefsTest(unittest.TestCase):
    def test_js_string_literals(self):
        self.assertEqual(fps.parse_js_string(r'"a\"b\\c\n\x41\u00e9"'), 'a"b\\c\nAé')

    def test_uuids_with_escapes(self):
        with tempfile.TemporaryDirectory() as tmp:
            with open(os.path.join(tmp, "prefs.js"), "w") as f:
                f.write('user_pref("extensions.webextensions.uuids", "{\\"a@b\\":\\"u1\\"}");\n')
            self.assertEqual(fps.Prefs(tmp).extension_uuids(), {"a@b": "u1"})


if __name__ == "__main__":
    unittest.main()
