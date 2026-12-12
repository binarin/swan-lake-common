// host-spaces' helpers for moving an overview tab to another space, and its
// MOVE_RUNNER against a stand-in herdr-app (_host-spaces-fake-app.mjs).
// Run from a folder holding main.js (the mod's), this file and
// fake-app.mjs (see _tests.nix): it writes stand-ins for the modules main.js
// imports (gpui-kit, gpui-base, herdr) into node_modules there first.
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { mkdirSync, mkdtempSync, readFileSync, writeFileSync, chmodSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

const here = import.meta.dirname;
const stub = (name, names) => {
  const dir = join(here, "node_modules", name);
  mkdirSync(dir, { recursive: true });
  writeFileSync(join(dir, "package.json"), JSON.stringify({ type: "module", main: "index.js" }));
  writeFileSync(join(dir, "index.js"), names.map((n) => (n === "View" ? "export class View {}" : `export const ${n} = () => null;`)).join("\n"));
};
writeFileSync(join(here, "package.json"), JSON.stringify({ type: "module" }));
stub("gpui-kit", ["View", "div", "svg"]);
stub("gpui-base", ["v_flex", "h_flex", "Popup", "ScrollHandle"]);
stub("herdr", ["spaces", "machines", "panes", "agents", "terminals", "focused", "run", "openOverlay", "exec", "hc", "theme", "shared", "setShared", "settings", "watchFolder", "window", "layout", "readTextFile", "appHome", "nextCommand", "props", "closeOverlay", "setWindowTitle", "notify"]);
const { crossLanding, movablePane, moveTabArgs, MOVE_RUNNER } = await import(join(here, "main.js"));

// ---- crossLanding: three spaces of 3, 2 and 1 tabs (24 px each), the last
// one a worktree row (28 px). Space a spans 0-102, b 102-180, c 180-232.
const rows = [
  { id: "a", h: 30 + 3 * 24, head: 30, tabs: 3 },
  { id: "b", h: 30 + 2 * 24, head: 30, tabs: 2 },
  { id: "c", h: 28 + 1 * 24, head: 28, tabs: 1 },
];
// a's third tab rests at 78-102 (middle 90).
assert.equal(crossLanding(rows, 0, 2, 0), null, "over its own space");
assert.equal(crossLanding(rows, 0, 0, -20), null, "over its own space row");
assert.deepEqual(crossLanding(rows, 0, 2, 20), { space: 1, to: 2, row: true }, "over b's row: last");
assert.deepEqual(crossLanding(rows, 0, 2, 50), { space: 1, to: 0 }, "over b's first tab's top half");
assert.deepEqual(crossLanding(rows, 0, 2, 70), { space: 1, to: 1 }, "past b's first tab's middle");
assert.deepEqual(crossLanding(rows, 0, 2, 85), { space: 1, to: 2 }, "past b's last tab's middle");
assert.deepEqual(crossLanding(rows, 0, 2, 90), { space: 2, to: 1, row: true }, "over c's row");
assert.equal(crossLanding(rows, 0, 2, 200), null, "past the machine's spaces");
// c's tab rests at 208-232 (middle 220).
assert.deepEqual(crossLanding(rows, 2, 0, -100), { space: 1, to: 2, row: true }, "up over b's row");
assert.deepEqual(crossLanding(rows, 2, 0, -50), { space: 1, to: 2 }, "up over b's last tab");
assert.deepEqual(crossLanding(rows, 2, 0, -200), { space: 0, to: 3, row: true }, "up over a's row");
assert.equal(crossLanding(rows, 2, 0, -300), null, "above the machine's spaces");

// ---- movablePane: one terminal pane alone in its tab.
const ps = [
  { pane: "p1", tab: "t1", terminal: "x1" },
  { pane: "p2", tab: "t2", terminal: "x2" },
  { pane: "p3", tab: "t2", terminal: "x3" },
  { pane: "p4", tab: "t3", terminal: null, mod: "board" },
];
assert.equal(movablePane(ps, "t1"), ps[0]);
assert.equal(movablePane(ps, "t2"), null, "a split tab");
assert.equal(movablePane(ps, "t3"), null, "a mod pane");
assert.equal(movablePane(ps, "t4"), null, "no such tab");

// ---- moveTabArgs: the runner's arguments (slots 1-based, last as past the end).
const from = { id: "spA", tabs: [{ id: "a1" }, { id: "a2" }] };
const into = { id: "spB", name: "B", tabs: [{ id: "u1" }, { id: "u2" }] };
const args = (tab, pane, to) => moveTabArgs("/home/u/.config/herdrs/sl", from, tab, pane, into, to).slice(2);
assert.deepEqual(args({ id: "a2", name: "2", named: false }, { terminal: "x1", name: null }, 1),
  ["host-spaces-move", "/home/u/.config/herdrs/sl", "x1", "spA", "spB", "2", "2", '""', "", "2", "B"]);
assert.deepEqual(args({ id: "a1", name: "build", named: true }, { terminal: "x1", name: "srv" }, 2),
  ["host-spaces-move", "/home/u/.config/herdrs/sl", "x1", "spA", "spB", "3", "1", '"build"', '"srv"', "build", "B"]);

// ---- MOVE_RUNNER against the stand-in app, found as `herdr-app` on PATH (its
// parent here is node, not herdr-app).
assert.equal(spawnSync("/bin/sh", ["-n", "-c", MOVE_RUNNER]).status, 0, "the runner parses");
const tmp = mkdtempSync(join(tmpdir(), "host-spaces-"));
const bin = join(tmp, "bin");
mkdirSync(bin);
writeFileSync(join(bin, "herdr-app"), `#!/bin/sh\nexec "${process.execPath}" "${join(here, "fake-app.mjs")}" "$@"\n`);
chmodSync(join(bin, "herdr-app"), 0o755);
const runtime = join(tmp, "run");
mkdirSync(runtime, { mode: 0o700 });
const HOME_ARG = "/home/u/.config/herdrs/sl";

const tab = (id, terminal, name = null) => ({ id, name: name ?? id, named: Boolean(name), terminals: [{ terminal, pane: `p-${terminal}` }] });
function world(extra = {}) {
  return {
    spaces: [
      { id: "spA", name: "A", tabs: [tab("tA1", "x1"), tab("tA2", "x2")] },
      { id: "spB", name: "B", tabs: [tab("tB1", "x3"), tab("tB2", "x4")] },
      { id: "spC", name: "C", tabs: [tab("tC1", "x5", "build")] },
    ],
    shown: "spA", live: ["x1", "x2", "x3", "x4", "x5"], seq: 0,
    sent: [], toasts: [], homes: [], lag: 2, parkFails: false, pending: [],
    ...extra,
  };
}
// Runs a move in `state` (`index` in the target, `back`: in its own space);
// returns the exit status and the state after it.
function move(state, from, terminal, to, index, back, tabName, paneName = "") {
  const file = join(tmp, "state.json");
  writeFileSync(file, JSON.stringify(state));
  const r = spawnSync("/bin/sh", ["-c", MOVE_RUNNER, "host-spaces-move", HOME_ARG, terminal, from, to, index, back, tabName, paneName, "Tab", "Target"], {
    env: { ...process.env, PATH: `${bin}:${process.env.PATH}`, FAKE_STATE: file, XDG_RUNTIME_DIR: runtime },
    encoding: "utf8",
  });
  const after = JSON.parse(readFileSync(file, "utf8"));
  return { status: r.status, stderr: r.stderr, ...after };
}
const ids = (st, space) => st.spaces.find((s) => s.id === space)?.tabs.map((t) => t.id);
const commands = (st) => st.sent.map(([c, a]) => (c.startsWith("host-spaces.") ? "toast" : `${c} ${JSON.stringify(a)}`));

// An unnamed tab into B's second slot: parked, kept in B (shown; Herdr puts
// it after B's selected tab, here its last), its number back as its name,
// moved to the slot, shown and focused; no toast.
const selectedB2 = (w) => ({ ...w, spaces: w.spaces.map((s) => (s.id === "spB" ? { ...s, active: "tB2" } : s)) });
let st = move(selectedB2(world()), "spA", "x1", "spB", "2", "1", '""');
assert.equal(st.status, 0, st.stderr);
assert.deepEqual(ids(st, "spA"), ["tA2"]);
assert.deepEqual(ids(st, "spB"), ["tB1", "tbnew1", "tB2"]);
assert.equal(st.shown, "spB");
assert.equal(st.spaces[1].tabs[1].named, false, "named after its number again");
assert.deepEqual(commands(st), [
  'terminal.park {"terminal":"x1"}',
  'space.select {"id":"spB"}',
  'terminal.keep {"terminal":"x1"}',
  'tab.rename {"id":"tbnew1","name":""}',
  'tab.move {"id":"tbnew1","index":2}',
  'tab.select {"id":"tbnew1"}',
  'pane.focus {"pane":"pnew1"}',
]);
assert.deepEqual([...new Set(st.homes)], [HOME_ARG], "every call goes to the instance's window");
assert.deepEqual(st.toasts, []);

// The only tab of C, named, with a named pane, last into B (kept after B's
// selected first tab, then moved last): C closes, the names come back.
st = move(world(), "spC", "x5", "spB", "3", "1", '"build"', '"srv"');
assert.equal(st.status, 0, st.stderr);
assert.equal(ids(st, "spC"), undefined, "its emptied space closed");
assert.deepEqual(ids(st, "spB"), ["tB1", "tB2", "tbnew1"]);
assert.equal(st.spaces[1].tabs[2].name, "build");
assert.equal(st.spaces[1].tabs[2].terminals[0].name, "srv");
assert.ok(commands(st).includes('tab.move {"id":"tbnew1","index":3}'));
assert.deepEqual(st.toasts, []);

// The target space is gone: back in its own space where it was, and a toast.
st = move(world(), "spA", "x1", "spGone", "1", "1", '""');
assert.equal(st.status, 1);
assert.deepEqual(ids(st, "spA"), ["tbnew1", "tA2"]);
assert.equal(st.shown, "spA");
assert.ok(commands(st).includes('tab.move {"id":"tbnew1","index":1}'));
assert.deepEqual(st.toasts, ["«Tab» could not go to «Target»; it is back in its space."]);

// Target and own space gone (the own one closed with its last tab): in the
// space shown, after its selected tab, not moved.
st = move(world(), "spC", "x5", "spGone", "1", "1", '"build"');
assert.equal(st.status, 1);
assert.deepEqual(ids(st, "spA"), ["tA1", "tbnew1", "tA2"]);
assert.ok(!commands(st).some((c) => c.startsWith("tab.move")));
assert.deepEqual(st.toasts, ["«Tab» could not go to «Target»; it is in the space that was shown."]);

// The terminal ended while parked: nothing to show, a toast.
st = move(world({ lag: 0, live: ["x2"] }), "spA", "x1", "spB", "3", "1", '""');
assert.equal(st.status, 1);
assert.deepEqual(ids(st, "spB"), ["tB1", "tB2"]);
assert.deepEqual(st.toasts, ["«Tab» was not moved: its terminal has ended."]);

// The park is refused: nothing changes, the app's error in a toast.
st = move(world({ parkFails: true }), "spA", "x1", "spB", "3", "1", '""');
assert.equal(st.status, 1);
assert.deepEqual(ids(st, "spA"), ["tA1", "tA2"]);
assert.deepEqual(commands(st), ['terminal.park {"terminal":"x1"}', "toast"]);
assert.deepEqual(st.toasts, ["Nothing was moved: This terminal already has a pane change in progress."]);

// A runner already moving that terminal (a live pid in its lock): this one stops.
const lock = join(runtime, `herdr-host-spaces-${process.getuid()}`, "move-x1.lock");
mkdirSync(lock, { recursive: true });
writeFileSync(join(lock, "pid"), `${process.pid}\n`);
st = move(world(), "spA", "x1", "spB", "3", "1", '""');
assert.equal(st.status, 3);
assert.deepEqual(commands(st), ["toast"]);
assert.deepEqual(st.toasts, ["«Tab» is being moved already."]);
// A dead one's lock is taken over.
writeFileSync(join(lock, "pid"), "999999999\n");
st = move(world(), "spA", "x1", "spB", "3", "1", '""');
assert.equal(st.status, 0, st.stderr);
assert.deepEqual(ids(st, "spB"), ["tB1", "tB2", "tbnew1"]);

console.log("host-spaces: PASS");
