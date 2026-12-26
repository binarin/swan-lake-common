"""Screenshots the browser frame in every sidebar state and checks it.

Usage: ui_test.py PORT OUTDIR --sidebar-id ID --page-colour HEX --sidebar-colour HEX
                  --toolbar-colour HEX

Firefox runs with the page fixture in its only tab, the stand-in sidebar
extension installed and a generated theme selected, whose toolbar colour
is --toolbar-colour. For each state it writes OUTDIR/<state>.png and
OUTDIR/<state>.json (the chrome layout and the failures), prints a
line per state and exits non-zero if any state failed.
"""

import argparse
import base64
import io
import itertools
import json
import sys
import time
from pathlib import Path

import numpy as np
from PIL import Image

import frame_check
from _marionette import Marionette

WIDTH, HEIGHT = 1200, 800

# Puts the window into a state: launcher shown or hidden, the extension's
# sidebar open or closed, Sidebery's title mark on or off. Resolves once
# the sidebar's page has loaded and the window has painted.
STATE_SCRIPT = """
return (async (sidebarId, launcher, open, mark) => {
  const sleep = ms => new Promise(r => setTimeout(r, ms));
  const frame = () => new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));
  await window.delayedStartupPromise;
  const sc = SidebarController;
  let command;
  for (let i = 0; i < 600 && !command; i++) {
    command = [...sc.sidebars].find(([, s]) => s.extensionId == sidebarId)?.[0];
    if (!command) await sleep(100);
  }
  if (!command) throw new Error(`no sidebar for ${sidebarId}`);
  await sc.promiseInitialized;
  if (sc.launcherVisible != launcher) {
    await sc.handleToolbarButtonClick();
    await sleep(500);
  }
  if (open && !sc.isOpen) await sc.show(command);
  if (!open && sc.isOpen) sc.hide({ dismissPanel: false });
  if (sc.launcherVisible != launcher || sc.isOpen != open) {
    throw new Error(`state: launcher ${sc.launcherVisible}, open ${sc.isOpen}`);
  }
  // As windows.update({titlePreface}) does for Sidebery.
  document.documentElement.setAttribute("titlepreface", mark ? "\\u200b" : "");
  if (open) {
    for (let i = 0; ; i++) {
      const inner = document.getElementById("sidebar").contentDocument
        ?.getElementById("webext-panels-browser");
      const doc = inner?.browsingContext?.currentWindowGlobal;
      if (doc && doc.documentURI.spec.endsWith("/panel.html") && !inner.webProgress.isLoadingDocument) break;
      if (i > 600) throw new Error("sidebar page did not load");
      await sleep(100);
    }
  }
  // Sidebar and launcher transitions.
  await sleep(1000);
  await frame();
})(...arguments);
"""

# The chrome layout in CSS pixels: rects as [left, top, right, bottom].
LAYOUT_SCRIPT = """
const rect = el => {
  const r = el.getBoundingClientRect();
  return [r.left, r.top, r.right, r.bottom];
};
const shown = el => el && !el.hidden && getComputedStyle(el).display != "none"
  && el.getBoundingClientRect().width > 0;
const radii = (el, pseudo) => {
  const s = getComputedStyle(el, pseudo);
  return {
    "top-left": parseFloat(s.borderTopLeftRadius),
    "top-right": parseFloat(s.borderTopRightRadius),
    "bottom-right": parseFloat(s.borderBottomRightRadius),
    "bottom-left": parseFloat(s.borderBottomLeftRadius),
  };
};
// Elements inside a shadow tree, through nested shadow roots.
const deep = (root, selector) => {
  const found = [...root.querySelectorAll(selector)];
  for (const el of root.querySelectorAll("*")) {
    if (el.shadowRoot) found.push(...deep(el.shadowRoot, selector));
  }
  return found;
};
const navbar = document.getElementById("nav-bar");
const navbarItems = [...document.getElementById("nav-bar-customization-target").children]
  .filter(el => shown(el) && el.localName != "toolbarspring").map(rect);
const page = gBrowser.selectedBrowser;
const box = document.getElementById("sidebar-box");
const launcher = document.getElementById("sidebar-container");
const header = document.getElementById("sidebar-panel-header");
return {
  scale: window.devicePixelRatio,
  width: window.innerWidth,
  height: window.innerHeight,
  titlepreface: document.documentElement.getAttribute("titlepreface"),
  toolbox: rect(document.getElementById("navigator-toolbox")),
  navbar: rect(navbar),
  navbarItems,
  // userChrome.css rounds the page by an overlay in its stack.
  page: { rect: rect(page), radii: radii(page.parentElement, "::after") },
  sidebar: shown(box) ? {
    rect: rect(box),
    radii: radii(box),
    panel: rect(document.getElementById("sidebar")),
    header: shown(header) ? rect(header) : null,
  } : null,
  launcher: shown(launcher) ? {
    rect: rect(launcher),
    buttons: deep(launcher, "moz-button, button").filter(shown).map(rect),
  } : null,
};
"""


def rgb(hexcolour):
    h = hexcolour.lstrip("#")
    return tuple(int(h[i : i + 2], 16) for i in (0, 2, 4))


def states():
    for launcher, open_, mark in itertools.product((True, False), repeat=3):
        name = "-".join(
            (
                "launcher" if launcher else "nolauncher",
                "sidebar" if open_ else "nosidebar",
                "mark" if mark else "nomark",
            )
        )
        yield name, launcher, open_, mark


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("port", type=int)
    parser.add_argument("outdir", type=Path)
    parser.add_argument("--sidebar-id", required=True)
    parser.add_argument("--page-colour", type=rgb, required=True)
    parser.add_argument("--sidebar-colour", type=rgb, required=True)
    parser.add_argument("--toolbar-colour", type=rgb, required=True)
    args = parser.parse_args()
    args.outdir.mkdir(parents=True, exist_ok=True)

    m = Marionette(args.port)
    m.call("WebDriver:NewSession", {"capabilities": {}})
    m.call("WebDriver:SetTimeouts", {"script": 120000})
    m.call("Marionette:SetContext", {"value": "chrome"})
    m.call("WebDriver:SetWindowRect", {"width": WIDTH, "height": HEIGHT})

    failed = []
    for name, launcher, open_, mark in states():
        started = time.monotonic()
        m.script(STATE_SCRIPT, [args.sidebar_id, launcher, open_, mark])
        layout = m.script(LAYOUT_SCRIPT, [])
        png = base64.b64decode(m.call("WebDriver:TakeScreenshot", {"full": False})["value"])
        (args.outdir / f"{name}.png").write_bytes(png)
        img = np.asarray(Image.open(io.BytesIO(png)).convert("RGB"))
        base, gaps, failures = frame_check.check_window(img, layout, args.page_colour, args.sidebar_colour)
        if not frame_check.close(base, args.toolbar_colour):
            failures.insert(
                0,
                f"theme: the toolbar is {frame_check.hexcolour(base)}, "
                f"want the theme's {frame_check.hexcolour(args.toolbar_colour)}",
            )
        report = {
            "state": name,
            "base": frame_check.hexcolour(base),
            "gaps": gaps,
            "layout": layout,
            "failures": failures,
        }
        (args.outdir / f"{name}.json").write_text(json.dumps(report, indent=1) + "\n")
        took = time.monotonic() - started
        gap_list = ", ".join(f"{k} {v}" for k, v in gaps.items())
        verdict = "FAIL" if failures else "ok"
        print(f"{name}: {verdict}, base {frame_check.hexcolour(base)}, gaps {gap_list} ({took:.1f}s)")
        for f in failures:
            print(f"  {name}: {f}")
        if failures:
            failed.append(name)

    m.call("Marionette:Quit", {"flags": ["eForceQuit"]})
    if failed:
        sys.exit(f"failed states: {', '.join(failed)}; screenshots in {args.outdir}")


if __name__ == "__main__":
    main()
