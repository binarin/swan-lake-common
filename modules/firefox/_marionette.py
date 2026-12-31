"""Checks what a running Firefox sees of the profile setup, over Marionette.

Usage: _marionette.py PORT SPEC_JSON PROFILE [options]

Fails unless every extension in the profile's spec and every --active id
is active, every declared command has its declared shortcut ("" for a
disabled one), every declared storage.local value whose secrets exist
is what the extension reads (with secret leaves read from their files),
each --managed manifest's data is the extension's storage.managed, and
each --local ID=KEY=JSON is in the extension's storage.local. The
storage checks open the stand-in extensions' check.html. --blank-pages
checks that a new tab and the home page are blank and show no bookmarks
toolbar. --toolbar checks that the profile's declared nav-bar and
extensions panel buttons are there in the declared order, and that
Firefox's own lookup finds each declared nav-bar widget there. --quit shuts
Firefox down afterwards, so that it writes its prefs.
"""

import argparse
import json
import socket
import sys
import time

SHORTCUTS_SCRIPT = """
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

HOSTNAME_SCRIPT = """
return WebExtensionPolicy.getByID(arguments[0])?.mozExtensionHostname ?? null;
"""

# Opens a new tab (Ctrl+T) or goes home in the selected one, and reports
# what the selected tab then shows.
NAVIGATE_SCRIPT = """
return (async action => {
const win = Services.wm.getMostRecentWindow("navigator:browser");
await win.delayedStartupPromise;
const before = win.gBrowser.selectedBrowser.browsingContext.currentWindowGlobal;
if (action === "newtab") {
  win.BrowserCommands.openTab();
} else {
  win.BrowserCommands.home();
}
const b = win.gBrowser.selectedBrowser;
const deadline = Date.now() + 60000;
while (b.browsingContext.currentWindowGlobal === before || b.webProgress.isLoadingDocument
       || b.currentURI.spec === "about:blank") {
  if (Date.now() > deadline) throw new Error(`${action}: still loading ${b.currentURI.spec}`);
  await new Promise(r => setTimeout(r, 100));
}
const pref = "browser.toolbars.bookmarks.visibility";
return {
  uri: b.currentURI.spec,
  toolbarCollapsed: win.document.getElementById("PersonalToolbar").collapsed,
  toolbarPref: Services.prefs.prefHasUserValue(pref) ? Services.prefs.getCharPref(pref) : null,
};
})(...arguments);
"""

# Where each widget is: the nav-bar's widgets as shown, and the area and
# position of each of the given widgets, from the browser window's
# CustomizableUI, counting unregistered widgets and areas: the tab strip and
# its buttons are found only that way. registered is the placement of each
# of the second list's widgets as Firefox's own code looks it up: null for
# a widget CustomizableUI does not know, such as a built-in button marked
# seen, whose panel then fails to open.
TOOLBAR_SCRIPT = """
return {
  navBar: CustomizableUI.getWidgetIdsInArea("nav-bar"),
  placements: Object.fromEntries(arguments[0].map(id => [id, CustomizableUI.getPlacementOfWidget(id, false, true)])),
  registered: Object.fromEntries(arguments[1].map(id => [id, CustomizableUI.getPlacementOfWidget(id)])),
};
"""

PAGE_CONTENT_SCRIPT = """
return {title: document.title, elements: document.body ? document.body.childElementCount : 0};
"""

OUTPUT_SCRIPT = """
return document.getElementById("out")?.textContent || null;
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

    def script(self, script, args):
        return self.call("WebDriver:ExecuteScript", {"script": script, "args": args})["value"]


def check_shortcuts(m, extensions, active_ids, failures):
    m.call("Marionette:SetContext", {"value": "chrome"})
    ids = [ext["id"] for ext in extensions.values()]
    actual = m.script(SHORTCUTS_SCRIPT, [ids + list(active_ids), ids])
    for name, ext in sorted(extensions.items()):
        for command, shortcut in sorted(ext["commands"].items()):
            want = shortcut or ""
            got = actual[ext["id"]].get(command)
            print(f"{name}: {command} = {got!r}")
            if got != want:
                failures.append(f"{name}: {command}: want {want!r}, got {got!r}")


def extension_storage(m, addon_id):
    """What the extension's check.html reads: {"local": ..., "managed": ...}."""
    m.call("Marionette:SetContext", {"value": "chrome"})
    host = m.script(HOSTNAME_SCRIPT, [addon_id])
    if not host:
        raise RuntimeError(f"{addon_id}: no moz-extension hostname")
    m.call("Marionette:SetContext", {"value": "content"})
    m.call("WebDriver:Navigate", {"url": f"moz-extension://{host}/check.html"})
    deadline = time.time() + 60
    while True:
        out = m.script(OUTPUT_SCRIPT, [])
        if out:
            result = json.loads(out)
            if "error" in result:
                raise RuntimeError(f"{addon_id}: check.html: {result['error']}")
            return result
        if time.time() > deadline:
            raise RuntimeError(f"{addon_id}: check.html wrote nothing")
        time.sleep(0.25)


def check_blank_pages(m, failures):
    def navigate(action):
        m.call("Marionette:SetContext", {"value": "chrome"})
        page = m.script(NAVIGATE_SCRIPT, [action])
        print(f"{action}: {page['uri']}, bookmarks toolbar collapsed: {page['toolbarCollapsed']}")
        # Marionette hides the toolbar through the default branch, so only a
        # user value tells that the profile's user.js hides it.
        if not page["toolbarCollapsed"] or page["toolbarPref"] != "never":
            failures.append(f"{action}: bookmarks toolbar: {page!r}")
        return page

    def tabs():
        m.call("Marionette:SetContext", {"value": "content"})
        return set(m.call("WebDriver:GetWindowHandles", {}))

    # about:newtab stays the URL of a new tab; only its content tells the
    # blank page from Firefox's New Tab page.
    before = tabs()
    page = navigate("newtab")
    (tab,) = tabs() - before
    m.call("WebDriver:SwitchToWindow", {"handle": tab})
    content = m.script(PAGE_CONTENT_SCRIPT, [])
    if page["uri"] != "about:newtab" or content != {"title": "", "elements": 0}:
        failures.append(f"newtab: not blank: {page['uri']} {content!r}")

    # Firefox loads blanktab.html for a home page of about:blank.
    page = navigate("home")
    if page["uri"] != "chrome://browser/content/blanktab.html":
        failures.append(f"home: not blank: {page['uri']}")


SPECIAL_TYPES = ("spring", "spacer", "separator")


def special_type(widget_id):
    for t in SPECIAL_TYPES:
        if widget_id.startswith("customizableui-special-" + t):
            return t
    return None


def check_toolbar(m, toolbar, failures):
    m.call("Marionette:SetContext", {"value": "chrome"})
    declared = toolbar.get("nav-bar", [])
    panel = toolbar.get("unified-extensions-area", [])
    others = {w: a for a, ws in toolbar.items() if a not in ("nav-bar", "unified-extensions-area") for w in ws}
    widgets = [w for w in declared if w not in SPECIAL_TYPES and not special_type(w)]
    seen = m.script(TOOLBAR_SCRIPT, [panel + list(others), widgets])
    shown = [special_type(w) or w for w in seen["navBar"]]
    shown = [w for w in shown if w in declared]
    print(f"nav-bar: {shown}")
    if shown != declared:
        failures.append(f"nav-bar: want {declared}, got {seen['navBar']}")
    for widget, placement in seen["registered"].items():
        if not placement or placement["area"] != "nav-bar":
            failures.append(f"{widget}: registered placement: want nav-bar, got {placement}")
    positions = []
    for widget in panel:
        placement = seen["placements"][widget]
        if not placement or placement["area"] != "unified-extensions-area":
            failures.append(f"{widget}: want it in the extensions panel, got {placement}")
        else:
            positions.append(placement["position"])
    print(f"extensions panel positions: {positions}")
    for widget, area in others.items():
        placement = seen["placements"][widget]
        if not placement or placement["area"] != area:
            failures.append(f"{widget}: want it in {area}, got {placement}")
    if positions != sorted(positions):
        failures.append(f"extensions panel: want {panel} in this order, got positions {positions}")


def resolve(value):
    """The declared value as the extension should see it, or None when a
    secret file is missing (the helper then skips the key)."""
    if isinstance(value, dict):
        if set(value) == {"_secretFile"}:
            try:
                with open(value["_secretFile"]) as f:
                    return f.read().rstrip("\r\n")
            except FileNotFoundError:
                return None
        out = {}
        for k, v in value.items():
            r = resolve(v)
            if r is None and v is not None:
                return None
            out[k] = r
        return out
    return value


def contains(actual, want):
    if isinstance(want, dict):
        return isinstance(actual, dict) and all(k in actual and contains(actual[k], v) for k, v in want.items())
    return actual == want


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("port", type=int)
    parser.add_argument("spec")
    parser.add_argument("profile")
    parser.add_argument("--active", action="append", default=[])
    parser.add_argument("--managed", action="append", default=[], help="managed storage manifest")
    parser.add_argument("--local", action="append", default=[], help="ID=KEY=JSON")
    parser.add_argument("--blank-pages", action="store_true")
    parser.add_argument("--toolbar", action="store_true")
    parser.add_argument("--quit", action="store_true")
    args = parser.parse_args()

    with open(args.spec) as f:
        profile = json.load(f)["profiles"][args.profile]
    m = Marionette(args.port)
    m.call("WebDriver:NewSession", {"capabilities": {}})
    m.call("WebDriver:SetTimeouts", {"script": 180000})
    failures = []
    check_shortcuts(m, profile["extensions"], args.active, failures)

    storage = {}

    def seen(addon_id):
        if addon_id not in storage:
            storage[addon_id] = extension_storage(m, addon_id)
        return storage[addon_id]

    for name, ext in sorted(profile.get("storage", {}).items()):
        local = seen(ext["id"])["local"]
        for key, value in sorted(ext["values"].items()):
            want = resolve(value)
            if want is None:
                print(f"{name}: storage {key}: secret missing, not checked")
                continue
            ok = contains(local.get(key), want)
            print(f"{name}: storage {key}: {'ok' if ok else 'MISMATCH'}")
            if not ok:
                failures.append(f"{name}: storage {key}: want {want!r} in {local.get(key)!r}")
    for path in args.managed:
        with open(path) as f:
            manifest = json.load(f)
        managed = seen(manifest["name"])["managed"]
        ok = managed == manifest["data"]
        print(f"{manifest['name']}: storage.managed: {'ok' if ok else 'MISMATCH'}")
        if not ok:
            failures.append(f"{manifest['name']}: storage.managed: want {manifest['data']!r}, got {managed!r}")
    for item in args.local:
        addon_id, key, value = item.split("=", 2)
        got = seen(addon_id)["local"].get(key)
        if got != json.loads(value):
            failures.append(f"{addon_id}: storage {key}: want {value}, got {got!r}")

    if args.blank_pages:
        check_blank_pages(m, failures)
    if args.toolbar:
        check_toolbar(m, profile["toolbar"], failures)

    if args.quit:
        m.call("Marionette:Quit", {"flags": ["eForceQuit"]})
    else:
        m.call("WebDriver:DeleteSession", {})
    if failures:
        sys.exit("\n".join(failures))


if __name__ == "__main__":
    main()
