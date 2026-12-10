// Runs the open-file-link mod's handleLink against a stand-in "herdr" module
// (node_modules/herdr next to the copied link.js, see _tests.nix), which
// records the commands run and the notifications shown.
//
// Machines: zw (host zwaansnavel.ts, `uname -n` Zwaansnavel), nohost (an
// entry without a host); any other machine is not in Herdr's list.
import assert from "node:assert/strict";
import { handleLink } from "./link.js";

const herdr = globalThis.herdrStub;
const machines = [{ name: "zw", host: "zwaansnavel.ts" }, { name: "nohost" }];
const unames = { zw: "Zwaansnavel" };

function reset() {
  herdr.checking = false;
  herdr.calls = [];
  herdr.notes = [];
  herdr.hc = async (args) => {
    herdr.calls.push(["hc", ...args]);
    return { code: 0, stdout: JSON.stringify({ machines }), stderr: "" };
  };
  herdr.exec = async (cmd, args, opts) => {
    herdr.calls.push([cmd, ...args, ...(opts?.on ? [`on:${opts.on}`] : [])]);
    if (cmd === "uname") {
      return unames[opts?.on] ? { code: 0, stdout: `${unames[opts.on]}\n`, stderr: "" }
        : { code: 1, stdout: "", stderr: "unreachable" };
    }
    return { code: 0, stdout: "", stderr: "" };
  };
}

const url = (raw) => ({ kind: "url", raw, path: null });
const file = (raw, path = null, line = null, column = null) => ({ kind: "file", raw, path, line, column });
const on = (machine, cwd = "/home/u/proj/") => ({ machine, cwd, terminal: "t1", pane: "p1" });

// Clicks link in a terminal on source and checks the answer, the
// open-file-link command run and the notification bodies; returns the other
// commands run (uname and hc).
async function click(link, source, { result = "handled", opened, notes = [] }) {
  const got = await handleLink({ link, source });
  const what = `${link.raw} on ${source.machine ?? "this computer"}`;
  assert.equal(got, result, what);
  assert.deepEqual(
    herdr.calls.filter((c) => c[0] === "open-file-link"),
    opened ? [["open-file-link", ...opened]] : [],
    what,
  );
  assert.deepEqual(herdr.notes.map((n) => n.body), notes, what);
  const lookups = herdr.calls.filter((c) => c[0] !== "open-file-link");
  herdr.calls = [];
  herdr.notes = [];
  return lookups;
}

reset();

// A terminal on this computer: file: URLs as they are, paths as Herdr
// resolved them; the command checks a URL's host, so nothing is looked up.
const localLookups = [
  await click(url("file://elsewhere/srv/a.txt"), on(null), { opened: ["--", "file://elsewhere/srv/a.txt"] }),
  await click(url("file:///srv/a.txt:2"), on(null), { opened: ["--", "file:///srv/a.txt:2"] }),
  await click(file("a.txt:2:5", "/home/u/proj/a.txt", 2, 5), on(null),
    { opened: ["--line", "2", "--column", "5", "--", "/home/u/proj/a.txt"] }),
  await click(file("missing.txt", null), on(null), { result: "pass" }),
  await click(url("file:relative"), on(null), { result: "pass" }),
];
assert.deepEqual(localLookups.flat(), []);

// Another machine: links pointing at it open under its host's prefix.
const prefix = ["--tramp-prefix", "/rpc:zwaansnavel.ts:", "--"];
assert.deepEqual(
  await click(url("file:///home/u/a.rs:2:5"), on("zw"), { opened: [...prefix, "/home/u/a.rs:2:5"] }),
  [["hc", "machine", "ls", "--json"]],
);
await click(url("file://localhost/home/u/a.rs"), on("zw"), { opened: [...prefix, "/home/u/a.rs"] });
await click(url("file://zw/home/u/a.rs#cd"), on("zw"), { opened: [...prefix, "/home/u/a.rs"] });
assert.deepEqual(
  await click(url("file://zwaansnavel/home/u/sp%20ace/a.rs:2"), on("zw"), { opened: [...prefix, "/home/u/sp ace/a.rs:2"] }),
  [["uname", "-n", "on:zw"]],
);
await click(url("file://Zwaansnavel/home/u/dir"), on("zw"), { opened: [...prefix, "/home/u/dir"] });
await click(file("Cargo.toml:2"), on("zw"), { opened: [...prefix, "/home/u/proj/Cargo.toml:2"] });
await click(file("/etc/hosts:2"), on("zw"), { opened: [...prefix, "/etc/hosts:2"] });
await click(file("~/notes.txt"), on("zw"), { opened: [...prefix, "~/notes.txt"] });

// Any other host: a notification, nothing opens.
await click(url("file://nosuchhost/home/u/a.rs"), on("zw"),
  { notes: ["The link points at nosuchhost, but the terminal is on zw."] });
await click(url("file://nohost/home/u/a.rs"), on("zw"),
  { notes: ["The link points at nohost, but the terminal is on zw."] });
await click(url("file://%FF/home/u/a.rs"), on("zw"), { notes: ["Its percent-encoding is not valid UTF-8."] });

// A machine without a host in Herdr's list.
await click(file("/etc/hosts"), on("nohost"), { notes: ["Herdr's machine list gives no host for nohost."] });
await click(file("/etc/hosts"), on("gone"), { notes: ["Herdr's machine list gives no host for gone."] });

// A machine whose `uname -n` cannot be read: an error, nothing opens.
await click(url("file://other/etc/hosts"), on("nohost"), { notes: ["uname -n on nohost: unreachable"] });

// The machine list and `uname -n` are reused.
assert.deepEqual(await click(url("file://zwaansnavel/a"), on("zw"), { opened: [...prefix, "/a"] }), []);

// While Herdr only checks a link, nothing runs.
herdr.checking = true;
await click(url("file://nosuchhost/a"), on("zw"), { result: "pass" });
await click(url("file:///a"), on(null), { result: "pass" });
herdr.checking = false;

// Without the command, every link passes.
herdr.exec = async () => { throw new Error("not found"); };
await click(url("file:///a"), on(null), { result: "pass" });

console.log("open-file-link mod: ok");
