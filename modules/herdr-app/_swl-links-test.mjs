// Runs the swl-links mod's handleLink against a stand-in "herdr" module
// (node_modules/herdr next to the copied link.js and mod.json, see
// _tests.nix), which records the commands run, the actions and the
// notifications shown.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { handleLink } from "./link.js";

const herdr = globalThis.herdrStub;
const patterns = JSON.parse(readFileSync(new URL("./mod.json", import.meta.url), "utf8"))
  .link_handlers.map((h) => new RegExp(h.pattern));

function reset() {
  herdr.checking = false;
  herdr.calls = [];
  herdr.notes = [];
  herdr.terminals = [{ address: "t1", program: { name: "zsh", shell: true } }];
  herdr.panes = [];
  herdr.hc = async (args) => {
    herdr.calls.push(["hc", ...args]);
    return { code: 0, stdout: "", stderr: "" };
  };
  herdr.exec = async (cmd, args) => {
    herdr.calls.push([cmd, ...args]);
    if (cmd === "uname") return { code: 0, stdout: "furfur\n", stderr: "" };
    return { code: 0, stdout: "", stderr: "" };
  };
  herdr.run = (action, props) => herdr.calls.push(["run", action, props]);
}

const url = (raw) => ({ kind: "url", raw, path: null });
const here = { machine: null, terminal: "t1", pane: "p1", space: "s1" };

// Clicks link and checks the answer, whether a handler pattern of mod.json
// takes it, and what ran (uname lookups left out).
async function click(raw, { result = "handled", calls = [], notes = [] } = {}) {
  assert.equal(patterns.some((p) => p.test(raw)), result === "handled", `mod.json patterns for ${raw}`);
  assert.equal(await handleLink({ link: url(raw), source: here }), result, raw);
  assert.deepEqual(herdr.calls.filter((c) => c[0] !== "uname"), calls, raw);
  assert.deepEqual(herdr.notes.map((n) => n.body), notes, raw);
  herdr.calls = [];
  herdr.notes = [];
}

reset();

const ws = "/home/u/workspaces/SL-0001-x";
const cd = [["test", "-d", ws], ["hc", "send", "t1", `cd -- '${ws}'`]];
await click(`file://${ws}#cd`, { calls: cd });
await click(`file://furfur${ws}#cd`, { calls: cd });
await click(`file://furfur${ws}/#tab`, { calls: [["run", "tab.new", { space: "s1", folder: ws }]] });
await click("file:///srv/it%27s#cd", { calls: [["test", "-d", "/srv/it's"], ["hc", "send", "t1", "cd -- '/srv/it'\\''s'"]] });
await click(`file://elsewhere${ws}#cd`, { notes: ["It is on elsewhere, and this terminal on this computer."] });

// A link without #cd or #tab is an ordinary file link, a workspace root's
// too: it passes to the next handler, which opens the directory.
for (const raw of [`file://${ws}`, `file://furfur${ws}`, `file://furfur${ws}/`, `file://${ws}#other`,
  "file:///home/u/a.rs%3A12", "https://example.com/#cd"]) {
  await click(raw, { result: "pass" });
}

// While Herdr only checks a link, nothing runs.
herdr.checking = true;
assert.equal(await handleLink({ link: url(`file://${ws}#cd`), source: here }), "pass");
assert.deepEqual(herdr.calls, []);

console.log("swl-links mod: ok");
