// A stand-in `herdr-app` CLI for host-spaces' MOVE_RUNNER (see
// _host-spaces-test.mjs): `ls` and `do <command> [json]` against a window kept
// in the JSON file $FAKE_STATE, answering as herdr-app 0.1.20 does (pretty
// JSON, {"error"} and exit 1 on a failure, the same key order in `ls`).
//
// State: { spaces: [{ id, name, active (its selected tab; default its first),
//   tabs: [{ id, name, named, terminals: [{ terminal, pane }] }] }],
//   shown, live: [running terminals], seq, sent: [[command, args]], toasts, homes,
//   lag: `ls` reads before a park or keep lands, parkFails, pending: [[reads left, change]] }
import { readFileSync, writeFileSync } from "node:fs";

const FILE = process.env.FAKE_STATE;
const st = JSON.parse(readFileSync(FILE, "utf8"));
const [verb, name, raw] = process.argv.slice(2);
st.homes.push(process.env.HERDR_APP_HOME ?? null);

const save = () => writeFileSync(FILE, JSON.stringify(st));
const answer = (out, code = 0) => {
  save();
  process.stdout.write(JSON.stringify(out, null, 2) + "\n");
  process.exit(code);
};
const fail = (error) => answer({ error }, 1);
const tabs = () => st.spaces.flatMap((s) => s.tabs);
const spaceOf = (tab) => st.spaces.find((s) => s.tabs.includes(tab));
const holder = (terminal) => tabs().find((t) => t.terminals.some((x) => x.terminal === terminal));
const selected = (s) => s.active ?? s.tabs[0]?.id;
const tabName = (t) => (t.named ? t.name : String(spaceOf(t).tabs.indexOf(t) + 1));

// A park or keep finishes in the background: after `lag` reads of `ls`.
function apply([kind, terminal, space, tab, pane]) {
  if (kind === "park") {
    const t = holder(terminal);
    if (!t) return;
    const s = spaceOf(t);
    const at = s.tabs.indexOf(t);
    s.tabs.splice(at, 1);
    // Its selected tab gone: the one sliding into its slot, or the last.
    if (selected(s) === t.id) s.active = (s.tabs[at] ?? s.tabs.at(-1))?.id;
    if (!s.tabs.length) {
      st.spaces.splice(st.spaces.indexOf(s), 1);
      // Herdr shows another space when the shown one closes.
      if (st.shown === s.id) st.shown = st.spaces[0]?.id ?? null;
    }
  } else {
    // A kept terminal's tab goes after the space's selected one, and is selected.
    const s = st.spaces.find((x) => x.id === space);
    if (!s) return;
    const at = s.tabs.findIndex((x) => x.id === selected(s));
    s.tabs.splice(at < 0 ? s.tabs.length : at + 1, 0, { id: tab, name: terminal, named: true, terminals: [{ terminal, pane }] });
    s.active = tab;
  }
}
function later(change) {
  if (st.lag > 0) st.pending.push([st.lag, change]);
  else apply(change);
}

if (verb === "ls") {
  for (const p of st.pending) if (--p[0] === 0) apply(p[1]);
  st.pending = st.pending.filter((p) => p[0] > 0);
  const world = {
    spaces: st.spaces.map((s) => ({
      id: s.id, name: s.name, folder: "/home/u", machine: null, active: s.id === st.shown,
      tabs: s.tabs.map((t) => ({
        id: t.id, name: tabName(t), active: t.id === selected(s), settled: false,
        terminals: t.terminals.map((x) => ({
          terminal: x.terminal, pane: x.pane, status: "idle", app: null,
          name: x.name ?? null, sub_agents: ["sub/" + x.terminal],
        })),
      })),
    })),
    recent: [{ name: "old", folder: "/tmp/old" }],
  };
  answer(world);
}
if (verb !== "do") fail("usage");

const args = raw ? JSON.parse(raw) : null;
st.sent.push([name, args]);
if (name.startsWith("host-spaces.move-failed ")) {
  st.toasts.push(name.slice("host-spaces.move-failed ".length));
  answer({ ok: true });
}
const changing = (terminal) => st.pending.some((p) => p[1][1] === terminal);
switch (name) {
  case "terminal.park":
    if (st.parkFails) fail("This terminal already has a pane change in progress.");
    later(["park", args.terminal]);
    answer({ pending: true, terminal: args.terminal });
    break;
  case "space.select":
    if (!st.spaces.some((s) => s.id === args.id)) fail("no such space");
    st.shown = args.id;
    answer({ ok: true });
    break;
  case "terminal.keep": {
    const t = holder(args.terminal);
    if (t) answer({ pane: t.terminals.find((x) => x.terminal === args.terminal).pane });
    if (!st.live.includes(args.terminal)) fail(`no running terminal "${args.terminal}"`);
    if (changing(args.terminal)) fail("This terminal already has a pane change in progress.");
    if (!st.shown) fail("no space to keep it in");
    const n = ++st.seq;
    later(["keep", args.terminal, st.shown, `tbnew${n}`, `pnew${n}`]);
    answer({ pending: true, terminal: args.terminal, pane: `pnew${n}`, tab: `tbnew${n}` });
    break;
  }
  case "tab.rename": {
    const t = tabs().find((x) => x.id === args.id);
    if (!t) fail("no such tab");
    t.name = args.name;
    t.named = args.name !== "";
    answer({ ok: true });
    break;
  }
  case "pane.rename": {
    const x = tabs().flatMap((t) => t.terminals).find((x) => x.pane === args.pane);
    if (!x) fail(`no pane "${args.pane}"`);
    x.name = args.name;
    answer({ ok: true });
    break;
  }
  case "tab.move": {
    const t = tabs().find((x) => x.id === args.id);
    if (!t) fail(`no tab "${args.id}"`);
    const s = spaceOf(t);
    s.tabs.splice(s.tabs.indexOf(t), 1);
    s.tabs.splice(Math.min(Math.max(args.index - 1, 0), s.tabs.length), 0, t);
    answer({ ok: true });
    break;
  }
  case "tab.select": {
    const t = tabs().find((x) => x.id === args.id);
    if (!t) fail("no such tab");
    spaceOf(t).active = t.id;
    answer({ ok: true });
    break;
  }
  case "pane.focus":
    answer({ ok: true });
    break;
  default:
    fail(`unknown command "${name}"`);
}
