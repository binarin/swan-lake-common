"""Asks a running Firefox over Marionette for extension shortcuts.

Usage: _marionette_shortcuts.py PORT SPEC_JSON PROFILE [EXTRA_ID...]

Fails unless every extension in the profile's spec and every EXTRA_ID is
active, and every declared command has its declared shortcut ("" for a
disabled one).
"""

import json
import socket
import sys

SCRIPT = """
const { AddonManager } = ChromeUtils.importESModule(
  "resource://gre/modules/AddonManager.sys.mjs");
const { ExtensionParent } = ChromeUtils.importESModule(
  "resource://gre/modules/ExtensionParent.sys.mjs");
return (async (activeIds, ids) => {
const deadline = Date.now() + 120000;
const sleep = ms => new Promise(r => setTimeout(r, ms));
for (const id of activeIds) {
  for (;;) {
    const addon = await AddonManager.getAddonByID(id);
    if (addon && addon.isActive) break;
    if (Date.now() > deadline) throw new Error(`${id}: not active`);
    await sleep(250);
  }
}
const result = {};
for (const id of ids) {
  let ext;
  for (;;) {
    const addon = await AddonManager.getAddonByID(id);
    ext = ExtensionParent.GlobalManager.getExtension(id);
    if (addon && addon.isActive && ext && ext.shortcuts) break;
    if (Date.now() > deadline) {
      throw new Error(`${id}: not started (addon: ${addon && addon.isActive})`);
    }
    await sleep(250);
  }
  const commands = await ext.shortcuts.allCommands();
  result[id] = Object.fromEntries(commands.map(c => [c.name, c.shortcut]));
}
return result;
})(...arguments);
"""


class Marionette:
    def __init__(self, port):
        self.sock = socket.create_connection(("127.0.0.1", port), timeout=180)
        self.buf = b""
        self.msg_id = 0
        self.read()  # Discard the server's greeting.

    def read(self):
        while b":" not in self.buf:
            self.recv()
        length, _, self.buf = self.buf.partition(b":")
        length = int(length)
        while len(self.buf) < length:
            self.recv()
        msg, self.buf = self.buf[:length], self.buf[length:]
        return json.loads(msg)

    def recv(self):
        chunk = self.sock.recv(65536)
        if not chunk:
            raise RuntimeError("Marionette closed the connection")
        self.buf += chunk

    def call(self, name, params):
        self.msg_id += 1
        data = json.dumps([0, self.msg_id, name, params]).encode()
        self.sock.sendall(str(len(data)).encode() + b":" + data)
        _, msg_id, error, result = self.read()
        assert msg_id == self.msg_id, (msg_id, self.msg_id)
        if error:
            raise RuntimeError(f"{name}: {error}")
        return result


def main(port, spec_path, profile, *extra_ids):
    with open(spec_path) as f:
        extensions = json.load(f)["profiles"][profile]["extensions"]
    m = Marionette(int(port))
    m.call("WebDriver:NewSession", {"capabilities": {}})
    m.call("Marionette:SetContext", {"value": "chrome"})
    m.call("WebDriver:SetTimeouts", {"script": 180000})
    ids = [ext["id"] for ext in extensions.values()]
    actual = m.call("WebDriver:ExecuteScript", {"script": SCRIPT, "args": [ids + list(extra_ids), ids]})["value"]
    failures = []
    for name, ext in sorted(extensions.items()):
        for command, shortcut in sorted(ext["commands"].items()):
            want = shortcut or ""
            got = actual[ext["id"]].get(command)
            print(f"{name}: {command} = {got!r}")
            if got != want:
                failures.append(f"{name}: {command}: want {want!r}, got {got!r}")
    m.call("WebDriver:DeleteSession", {})
    if failures:
        sys.exit("\n".join(failures))


if __name__ == "__main__":
    main(*sys.argv[1:])
