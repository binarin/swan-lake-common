// host-spaces: Herdr's spaces list (cloned from `spaces` 0.1.18) with a colored
// [alias] of the machine each space runs on, before its name (see host tags below).
// Overview: every space unfolds into its tabs (name, agents and their state).
// Toggled by the "Tabs" button in the header, the `host-spaces.toggle` key
// command (keys.json), or anything flipping shared "host-spaces.overview"
// (tmux-prefix's C-o e does).
//
// Workspace spaces: stable colored avatars, worktrees under their checkout,
// grouped by machine when more than one is known. After a space's name, the repo
// its first terminal is in now, only where unusual: branch, ahead/behind. Agent state lives in the agents list, not here. Click to
// switch, right-click for its menu. In the overview, a tab whose
// terminals report background runs (see below) shows a marker after its name.
//
// Drag a space to reorder it among its machine's spaces, or (in the overview)
// a tab among its space's tabs. Moved a few px, the row lifts: a copy follows
// the pointer anywhere in the window, and the other rows close up round a slot
// where it would land. Letting go over the list moves it there; elsewhere, or
// on Escape, or a move with no button held (let go outside the window), it
// stays. Every space row drags on its own, worktrees under a checkout too.
// A tab with one terminal pane can also be dropped among another space's tabs
// on the same machine, or on that space's row (last): it moves there, same
// terminal, program still running, name kept (see moving a tab below).
//
// It also sets the instance's window title (see window title below), since it
// is always in the layout.

import { View, div, svg } from "gpui-kit";
import { v_flex, h_flex, Popup, ScrollHandle } from "gpui-base";
import { spaces, machines, panes, agents, terminals, focused, run, openOverlay, exec, hc, theme, shared, setShared, settings, watchFolder, window, layout, readTextFile, appHome, nextCommand, props, closeOverlay, setWindowTitle, notify } from "herdr";

// ---- host tags: the same block in host-spaces, host-picker and host-agents; keep them in sync ----
// A colored [alias] for the machine a space or agent runs on, read from
// <app home>/host-tags.json (re-read every 3 s, so edits show at once):
//   { "hosts": { "local": { "alias": "local", "color": "ansi2" }, "claude-nixos-config": "cnc" } }
// Keys: Herdr's machine name (`hc machine ls`), that machine's host, or "local"
// for this computer. A plain string is only the alias. Colors: a theme name
// (ansi1..ansi15, accent, ...) or #rrggbb. A machine not listed shows its own
// name, in a palette color picked from that name, so it stays the same.
// (One copy per mod: a mod can't import a file outside its own folder.)
const TAG_FILE = "host-tags.json";
const TAG_POLL = 3000;
const TAG_PALETTE = ["ansi2", "ansi3", "ansi4", "ansi5", "ansi6", "ansi1"];

class HostTags {
  constructor() {
    this.text = null;
    this.table = {};
    this.hosts = {}; // machine name -> its host
  }

  start(cx) {
    const read = (cx) => cx.spawn(async (cx) => {
      let text = null;
      try { text = await readTextFile(`${appHome()}/${TAG_FILE}`); } catch {}
      if (text === this.text) return;
      this.text = text;
      try { this.table = JSON.parse(text ?? "{}").hosts ?? {}; } catch (e) { console.log(`host tags: ${TAG_FILE}: ${e}`); }
      cx.notify();
    });
    const machines = (cx) => cx.spawn(async (cx) => {
      try {
        const r = await hc(["machine", "ls", "--json"]);
        if (r.code !== 0) return;
        const hosts = Object.fromEntries((JSON.parse(r.stdout).machines ?? []).map((m) => [m.name, m.host]));
        if (JSON.stringify(hosts) === JSON.stringify(this.hosts)) return;
        this.hosts = hosts;
        cx.notify();
      } catch {}
    });
    read(cx);
    machines(cx);
    cx.timer.every(TAG_POLL, read);
    cx.timer.every(30000, machines);
  }

  // machine: null (or "") for this computer, else Herdr's machine name.
  of(machine) {
    const name = machine || null;
    const key = name ?? "local";
    let entry = this.table[key] ?? (name && this.table[this.hosts[name]]);
    if (typeof entry === "string") entry = { alias: entry };
    let sum = 0;
    for (const ch of key) sum += ch.codePointAt(0);
    return { alias: entry?.alias ?? key, color: entry?.color ?? TAG_PALETTE[sum % TAG_PALETTE.length] };
  }

  color(t, machine) {
    const c = this.of(machine).color;
    return c.startsWith("#") ? c : (t[c] ?? t.accent);
  }

  el(t, machine, size = 11) {
    return div().flex_none().text_size(size).font_semibold().text_color(this.color(t, machine)).child(`[${this.of(machine).alias}]`);
  }
}
// ---- end host tags ----

// Window title: <app home>/window-title.txt, written per instance by the Nix
// module ("Herdr (<Title>)"). The title does not outlive the app, so it is set
// on start, then again only when the file changes (re-read every 3 s). No file:
// Herdr's own title.
const TITLE_FILE = "window-title.txt";
const TITLE_POLL = 3000;

function startWindowTitle(cx) {
  let applied;
  const read = (cx) => cx.spawn(async () => {
    let text = null;
    try { text = await readTextFile(`${appHome()}/${TITLE_FILE}`); } catch {}
    const title = text?.trim() || null;
    if (title === applied) return;
    applied = title;
    setWindowTitle(title);
  });
  read(cx);
  cx.timer.every(TITLE_POLL, read);
}

// ---- background runs: the same block in host-tabs, host-agents and host-spaces; keep them in sync ----
// Work a program reports beside its own status, as OSC 7501 records in
// terminals(): pi-subagents sends one per async run (`subagents/<run>`) and per
// workflow step (`subagents/<run>.<step>`), while pi's own status goes idle as
// soon as its turn ends. Herdr ignores records; here they only draw a marker,
// and no status, alert or seen state changes.
// (One copy per mod: a mod can't import a file outside its own folder.)
const RUN_RANK = { working: 1, blocked: 2 };

// The working or blocked runs of these terminals: { state, count }, blocked
// winning, or null when there are none. A workflow's steps count as one run.
function backgroundRuns(list) {
  const runs = new Map();
  for (const term of list) {
    for (const [id, r] of Object.entries(term?.records ?? {})) {
      const rank = RUN_RANK[r?.state];
      if (!rank) continue;
      const run = `${term.address}\u0000${id.replace(/\.[^/]*$/, "")}`;
      runs.set(run, Math.max(runs.get(run) ?? 0, rank));
    }
  }
  if (!runs.size) return null;
  const blocked = [...runs.values()].filter((r) => r === RUN_RANK.blocked).length;
  return { state: blocked ? "blocked" : "working", count: runs.size, blocked };
}

// A layers glyph in the working (or blocked) color, with the count from two runs up.
function backgroundEl(t, runs, id) {
  const n = runs.count;
  const tip = `${n} background run${n === 1 ? "" : "s"}` + (runs.blocked ? `, ${runs.blocked} waiting for a reply` : "");
  return h_flex().id(id).flex_none().gap(2).items_center().text_size(10.5).font_semibold().text_color(t[runs.state] ?? t.dim)
    .tooltip(tip)
    .child(svg("mods/workspace-chrome/layers.svg").size(12).flex_none())
    .when(n > 1, (el) => el.child(String(n)));
}
// ---- end background runs ----


function find(node, id) {
  if (node?.id === id) return node;
  for (const child of node?.children ?? []) {
    const found = find(child, id);
    if (found) return found;
  }
  return null;
}

// The sidebar's rail goes by its width, not a flag: dragging its edge narrows it too.
const narrow = () => (find(layout(), "sidebar")?.size?.px ?? Infinity) < 160;

// Where a space is now: its first terminal's live folder, else where it was made.
// `ps`: panes(), read once by the caller (each read copies every pane).
function place(s, ps) {
  const tabs = new Set((s.tabs ?? []).map((c) => c.id));
  return ps.find((p) => tabs.has(p.tab) && p.cwd)?.cwd || s.folder;
}
const rowHeight = ({ tree }) => (tree ? 28 : 30);
const TAB_ROW = 24; // an overview tab row's height
const RAIL_CELL = 32;
const OVERVIEW = "host-spaces.overview";

// Dragging: a row pressed and moved this many px (at zoom 1) lifts; less is a click.
const LIFT = 4;
// What a lifted row moves among: "space" rows of one machine, or "tab" rows of one space.
const dragGroup = (kind, owner) => JSON.stringify([kind, owner ?? null]);
// Where a lifted row lands among `members` ({ id, h } in list order, it at `from`),
// moved `dy` px from its place: past the middle of a neighbour, that one makes room.
// Measured from where the rows rest, so the slot opening doesn't move the thresholds.
function landing(members, from, dy) {
  const tops = [];
  let y = 0;
  for (const m of members) { tops.push(y); y += m.h; }
  const top = tops[from] + dy, bottom = top + members[from].h;
  let to = from;
  members.forEach((m, j) => {
    const mid = tops[j] + m.h / 2;
    if (j > from && bottom > mid) to++;
    if (j < from && top < mid) to--;
  });
  return to;
}
const inBounds = (p, b) => p.x >= b.x && p.y >= b.y && p.x < b.x + b.width && p.y < b.y + b.height;
// Where a lifted overview tab row lands in another space of its machine. `rows`:
// the machine's space rows as drawn ({ id, h, head, tabs }: h with its tab rows,
// head the space row alone, tabs how many), the tab at `tab` of space `from`, moved
// `dy` px. Its middle over another space's row: that space, last ({ space, to:
// its tab count, row: true }); over its tab rows: past the middle of one, that
// one makes room ({ space, to }). Over its own space or past the machine's
// spaces: null, so it stays among its own tabs. Measured from where the rows
// rest, as landing() is.
export function crossLanding(rows, from, tab, dy) {
  const tops = [];
  let y = 0;
  for (const r of rows) { tops.push(y); y += r.h; }
  const mid = tops[from] + rows[from].head + tab * TAB_ROW + dy + TAB_ROW / 2;
  const j = rows.findIndex((r, i) => mid >= tops[i] && mid < tops[i] + r.h);
  if (j < 0 || j === from) return null;
  const below = mid - tops[j] - rows[j].head;
  if (below < 0) return { space: j, to: rows[j].tabs, row: true };
  return { space: j, to: Math.min(Math.round(below / TAB_ROW), rows[j].tabs) };
}
// The one pane of tab `tab` when it can move to another space (`ps`: panes()):
// a terminal pane alone in its tab; null for a split or a mod pane.
export function movablePane(ps, tab) {
  const mine = ps.filter((p) => p.tab === tab);
  return mine.length === 1 && mine[0].terminal ? mine[0] : null;
}

// ---- moving a tab to another space
// Herdr has no tab.move into another space, so a move is app commands:
//   terminal.park  (its pane goes; the terminal keeps running in herdr-core,
//                   and a space left without tabs closes)
//   space.select   (show the target space)
//   terminal.keep  (a pane again: a new tab in the shown space, after its
//                   selected tab)
// then the tab's and pane's old names, tab.move to the slot it was dropped on
// (or, put back in its own space, to where it was), and focus. MOVE_RUNNER
// runs them as a process of its own, started with exec() and not awaited:
// Herdr cancels a view's pending host calls when the view goes (a reload, a
// layout switch), which would stop a move between park and keep and leave the
// terminal without a pane. Whatever goes wrong that it can see,
// the runner shows the terminal again (in the target space, else back in its
// own, else in the space shown) and sends this mod `move-failed <text>`, which
// shows a toast.
// It drives this window with the app's own binary (its parent process, else
// `herdr-app` on PATH: the wrapped instance binaries put none there) over the
// socket in the app home, passed in as HERDR_APP_HOME. The window runs every
// command against its own core, so the instance's HC_SESSION is not needed.
//
// The park, select, keep and rename route and the order the terminal is put
// back in are adapted from Vitalini/herdr-mods, mods/move-tab/move.js (commit
// e185722), Copyright 2026 Vitalii Borovyk, licensed under the Apache License,
// Version 2.0 (http://www.apache.org/licenses/LICENSE-2.0). Changed: no
// records or sweep, a lock per terminal only; `herdr-app ls` read by object
// nesting, not by key order; tab.move to the dropped slot; failures reported
// through this mod's command.
//
// sh -c MOVE_RUNNER host-spaces-move <app home> <terminal> <from space> <to space>
//   <its index in the target> <its index in its own space> (1-based; past the
//   end: last) <tab name as JSON, """" = unnamed> <pane name as JSON, "" = none>
//   <tab label> <target space label>
// Exit 0: moved. 3: that terminal is being moved already. Else not moved as asked.
// (No dollar-brace or backquote in it: it is a JS template.)
export const MOVE_RUNNER = String.raw`
H=$1 T=$2 FROM=$3 TO=$4 INDEX=$5 BACK=$6 TABNAME=$7 PANENAME=$8 LABEL=$9
shift 9
WHERE=$1
export HERDR_APP_HOME="$H"
APP=herdr-app
exe=$(readlink "/proc/$PPID/exe" 2>/dev/null)
if [ -n "$exe" ] && [ -x "$exe" ]; then
  case $("$exe" --version 2>/dev/null) in "herdr-app "*) APP=$exe ;; esac
fi
SHOW="HERDR_APP_HOME='$H' herdr-app do terminal.keep '{\"terminal\":\"$T\"}'"
app() { "$APP" do "$@" 2>&1; }
# A toast in the window (through host-spaces), and stderr.
say() {
  printf '%s\n' "$1" >&2
  "$APP" do "host-spaces.move-failed $1" >/dev/null 2>&1
}
# The error a command answered with, else all it printed, on one line.
why() {
  e=$(printf '%s\n' "$1" | sed -n 's/^ *"error": "\(.*\)",\{0,1\}$/\1/p' | head -n 1)
  [ -n "$e" ] || e=$(printf '%s' "$1" | tr '\n' ' ')
  printf '%s' "$e"
}
case "$T$FROM$TO" in *'"'*|*'\'*) say "Nothing was moved: an id with a quote."; exit 2 ;; esac
case $INDEX in *[!0-9]*) INDEX= ;; esac
case $BACK in *[!0-9]*) BACK= ;; esac
[ -n "$TABNAME" ] || TABNAME='""'

# One runner per terminal: a second drop of the same tab waits for none.
DIR=$XDG_RUNTIME_DIR
[ -n "$DIR" ] || DIR=$TMPDIR
[ -n "$DIR" ] || DIR=/tmp
DIR=$DIR/herdr-host-spaces-$(id -u)
mkdir -p -m 700 "$DIR" 2>/dev/null
if [ ! -d "$DIR" ] || [ -L "$DIR" ] || [ ! -O "$DIR" ]; then
  say "Nothing was moved: $DIR is not a folder of this user."
  exit 1
fi
L=$DIR/move-$(printf '%s' "$T" | tr / _).lock
if ! mkdir "$L" 2>/dev/null; then
  pid=$(cat "$L/pid" 2>/dev/null)
  # Without a pid yet, it was made a moment ago (or is a minute old and dead).
  if { [ -n "$pid" ] && kill -0 "$pid" 2>/dev/null; } \
    || { [ -z "$pid" ] && [ -z "$(find "$L" -maxdepth 0 -mmin +1 2>/dev/null)" ]; }; then
    say "«$LABEL» is being moved already."
    exit 3
  fi
  rm -rf "$L"
  mkdir "$L" 2>/dev/null || { say "«$LABEL» is being moved already."; exit 3; }
fi
trap 'rm -rf "$L"' EXIT
echo $$ > "$L/pid"

# The pane, tab and space (a line each) of terminal $T, from herdr-app ls; nothing
# when it has no pane, status 2 when the window did not answer. Read by nesting
# (spaces, their tabs, their terminals: objects 2, 3 and 4 deep), not key order.
locate() {
  ls_out=$("$APP" ls 2>/dev/null) || return 2
  printf '%s\n' "$ls_out" | awk -v t="$T" '
    function val(s) { sub(/^ *"[a-z_]+": "/, "", s); sub(/",?$/, "", s); return s }
    /[{]$/ { depth++; if (depth == 4) { pane = ""; term = "" }; next }
    /^ *[}],?$/ { if (depth == 4 && term == t && pane != "") { print pane; print tab; print space; exit } depth--; next }
    /^ *"id": "/ { if (depth == 2) space = val($0); else if (depth == 3) tab = val($0); next }
    depth == 4 && /^ *"pane": "/ { pane = val($0); next }
    depth == 4 && /^ *"terminal": "/ { term = val($0) }
  '
}
# Reads ls every 0.1 s, at most $2 times, until terminal $T has no pane ($1 =
# gone) or has one ($1 = here: it is then in P, TAB and SP).
wait_for() {
  n=0
  while [ "$n" -lt "$2" ]; do
    if at=$(locate); then
      if [ "$1" = gone ]; then
        [ -z "$at" ] && return 0
      elif [ -n "$at" ]; then
        P=$(printf '%s\n' "$at" | sed -n 1p)
        TAB=$(printf '%s\n' "$at" | sed -n 2p)
        SP=$(printf '%s\n' "$at" | sed -n 3p)
        return 0
      fi
    fi
    sleep 0.1
    n=$((n + 1))
  done
  return 1
}
# A pane for terminal $T again: in $TO, else back in $FROM (gone when that was
# its last tab), else in the space shown. A keep that lands late, after the next
# space was tried, is still found. Status 2: the terminal has ended.
show() {
  for S in "$TO" "$FROM" ""; do
    if [ -n "$S" ]; then app space.select "{\"id\":\"$S\"}" >/dev/null || continue; fi
    out=$(app terminal.keep "{\"terminal\":\"$T\"}")
    case $out in *"no running terminal"*) return 2 ;; esac
    wait_for here 100 && return 0
  done
  return 1
}

out=$(app terminal.park "{\"terminal\":\"$T\"}") || { say "Nothing was moved: $(why "$out")"; exit 1; }
# Parking finishes in the background (on another machine, after its core answers).
if ! wait_for gone 300; then
  say "«$LABEL» did not leave its space within 30 s; nothing was moved. If it disappears later, show it with: $SHOW"
  exit 1
fi
show
case $? in
  2) say "«$LABEL» was not moved: its terminal has ended."; exit 1 ;;
  1) say "«$LABEL» was taken out of its space but has no pane now. Show it with: $SHOW"; exit 1 ;;
esac
# terminal.keep names the new tab after the terminal: the old name back ("" = by its number).
app tab.rename "{\"id\":\"$TAB\",\"name\":$TABNAME}" >/dev/null
[ -z "$PANENAME" ] || app pane.rename "{\"pane\":\"$P\",\"name\":$PANENAME}" >/dev/null
# Its slot: where it was dropped, or where it was when it is back in its own space.
AT=
[ "$SP" = "$TO" ] && AT=$INDEX
[ "$SP" = "$FROM" ] && AT=$BACK
[ -z "$AT" ] || app tab.move "{\"id\":\"$TAB\",\"index\":$AT}" >/dev/null
app tab.select "{\"id\":\"$TAB\"}" >/dev/null
app pane.focus "{\"pane\":\"$P\"}" >/dev/null
[ "$SP" = "$TO" ] && exit 0
if [ "$SP" = "$FROM" ]; then say "«$LABEL» could not go to «$WHERE»; it is back in its space."
else say "«$LABEL» could not go to «$WHERE»; it is in the space that was shown."; fi
exit 1
`;

// exec("/bin/sh", ...) arguments that move tab `tab` of space `from` (its one
// pane `pane`, a terminal) into space `into`, before its tab at `to` (0-based;
// its tab count: last). `home`: appHome().
export function moveTabArgs(home, from, tab, pane, into, to) {
  const back = from.tabs.findIndex((x) => x.id === tab.id) + 1;
  return ["-c", MOVE_RUNNER, "host-spaces-move", home, pane.terminal, from.id, into.id, String(to + 1), String(back),
    JSON.stringify(tab.named ? tab.name : ""), pane.name ? JSON.stringify(pane.name) : "", tab.name, into.name];
}
// A move takes a few seconds, but its waits can add up: exec's most, not its 30 s.
const MOVE_LIMIT = { timeout: 600000 };
// ---- end moving a tab ----

// Set while the C-o prefix popup is open: spaces show the number C-o C-1..9 selects.
const PREFIX_OPEN = "tmux-prefix.open";
const clean = (s) => (s ?? "").replace(/^[^\p{L}\p{N}]+/u, "").trim();
// A tab's name: one someone gave it, else what its lead pane says it is doing.
function tabName(tab, lead) {
  if (tab.named) return tab.name;
  // "π - mp-wip" (an agent's mark before its title) -> "mp-wip".
  let live = clean(lead?.title).replace(/^\S{1,2}\s+[-–]\s+/, "");
  const prog = lead?.program?.name;
  // A shell's "host:/some/path" or "user@host: ~/x" -> "Shell · path's last folder".
  const path = live.match(/^[^\s:]+:\s*([~/].*)$/)?.[1] ?? (/^[~/]/.test(live) ? live : null);
  if (path) return `${prog ?? "Shell"} · ${path.replace(/\/+$/, "").split("/").pop() || path}`;
  const telling = live && live !== prog && !live.includes("@");
  return telling ? live : prog ?? tab.name;
}
// A space's name and its git tail never shrink below this, so a short one ("api")
// stays readable instead of turning into an ellipsis next to a long branch.
const SIDE_MIN = 48;
const railCell = (el) => h_flex().flex_none().justify_center().child(el);
const where = (s, ps) => JSON.stringify([s.machine ?? null, place(s, ps)]);
const base = (path) => path.replace(/\/+$/, "").split("/").pop();
// A repo's name from its git folder: the folder holding .git, a bare repo's own
// name, or the folder holding a hidden bare repo (<project>/.bare).
const repoName = (common) => {
  if (common.endsWith("/.git")) return base(common.slice(0, -5));
  const own = base(common);
  return own === ".bare" ? base(common.slice(0, -own.length - 1)) : own.replace(/\.git$/, "");
};
// Changes made outside Herdr (an editor's save, a commit in another app): looked
// for this often, in repos the list shows, while the window is in front.
const FALLBACK = 60000;
// Places looked at together (two git runs each). All at once, a few hundred spaces
// run out of the app's open files (256 when started from the Dock on macOS) or
// past a machine core's 16 running execs, and those spaces wait for FALLBACK.
const AT_ONCE = 6;

// Both runs, finished: a place isn't done while one of its runs still holds a slot.
async function both(a, b) {
  const done = await Promise.allSettled([a, b]);
  const failed = done.find((d) => d.status === "rejected");
  if (failed) throw failed.reason;
  return done.map((d) => d.value);
}

// What a stored color name looks like on an avatar (the same in every mod
// that draws space avatars): one strong color per hue, light and dark alike.
const MARK = { ansi6: "#22a99a", ansi3: "#e3814f", ansi4: "#5b8def", ansi5: "#8b7cf6", ansi2: "#3fae6a", ansi1: "#d9649a" };

// Keep the whole leading emoji in the avatar (same rule in spaces and picker).
// Newer pictographs such as 🖥 may be drawn as emoji without VS16. A trailing
// selector, modifier or joiner can signal that we matched only part of a glyph.
const EMOJI = /^(?:[#*0-9]\uFE0F?\u20E3|\p{Regional_Indicator}{2}|(?:\p{Emoji_Presentation}|(?=[\u{1F000}-\u{1FFFF}])\p{Extended_Pictographic}|\p{Extended_Pictographic}(?=\uFE0F)|\p{Emoji_Modifier_Base}(?=\p{Emoji_Modifier}))\uFE0F?[\p{Emoji_Modifier}\u{E0020}-\u{E007F}]*(?:\u200D\p{Extended_Pictographic}\uFE0F?\p{Emoji_Modifier}?)*)(?![\p{Grapheme_Extend}\p{Emoji_Modifier}\u200D])/u;
function spaceAvatar(name) {
  return EMOJI.exec(name)?.[0] ?? ([...name][0]?.toUpperCase() ?? "?");
}

// A space speaks up only when something in it needs you.
export function glyph(status) {
  return status === "blocked" || status === "done" ? "●" : "·";
}

export function tone(t, status) {
  return t[status] ?? t.unknown;
}

// Space and overview-tab menus, based on Herdr's menu 0.1.14.
const UNREAD = "host-agents.unread";
const canMark = (a) => a.status === "idle" || a.status === "done";
const marks = () => shared(UNREAD) ?? {};
const targets = () => {
  const p = props();
  return agents().filter((a) => p.tab === "space" ? a.space === p.target.id : a.tab === p.target.id);
};

function setUnread(on) {
  const next = { ...marks() };
  const at = Date.now();
  for (const a of targets()) {
    if (!on) delete next[a.address];
    else if (canMark(a) && !next[a.address]) next[a.address] = { at, left: !a.focused };
  }
  setShared(UNREAD, next);
}

function items(git) {
  const { tab, target: tg } = props();
  const mine = targets(), unread = marks();
  const attention = [
    ...(mine.some((a) => canMark(a) && !unread[a.address]) ? [["Mark unread", "unread", {}]] : []),
    ...(mine.some((a) => unread[a.address]) ? [["Mark read", "read", {}]] : []),
  ];
  if (tab === "tab") return [
    ...attention,
    ["Rename", "tab.rename", { id: tg.id }],
    ["New tab", "tab.new", { space: tg.space }],
    ["Close", "tab.close", { id: tg.id }],
  ];
  return [
    ...attention,
    ["Rename", "space.rename", { id: tg.id }],
    ...(git ? [["New worktree", "worktree", { space: tg.id, action: "new" }], ["Open worktree", "worktree", { space: tg.id, action: "open" }]] : []),
    ...(git === "linked" ? [["Remove worktree", "worktree", { space: tg.id, action: "remove" }]] : []),
    ["Close", "space.close", { id: tg.id }],
  ];
}

function initMenu(cx) {
  const state = { at: 0, git: null, handle: cx.focus_handle() };
  state.handle.focus();
  const p = props();
  const space = p.tab === "space" && spaces().find((s) => s.id === p.target.id);
  const tabs = new Set((space?.tabs ?? []).map((t) => t.id));
  const folder = space && (panes().find((p) => tabs.has(p.tab) && p.cwd)?.cwd || space.folder);
  if (folder) cx.spawn(async (cx) => {
    try {
      const top = await exec("git", ["rev-parse", "--show-toplevel"], { cwd: folder, on: space.machine });
      const common = await exec("git", ["rev-parse", "--path-format=absolute", "--git-common-dir"], { cwd: folder, on: space.machine });
      if (top.code === 0 && common.code === 0) state.git = common.stdout.trim() === `${top.stdout.trim()}/.git` ? "main" : "linked";
    } catch {}
    cx.notify();
  });
  return state;
}

function choose(state, i) {
  const it = items(state.git)[i];
  if (!it) return;
  closeOverlay(props().overlay);
  if (it[1] === "unread" || it[1] === "read") setUnread(it[1] === "unread");
  else if (it[1] === "worktree") openOverlay({ mod: "worktree", kind: "dialog", ...(it[2].action === "open" ? { width: 560, height: 480 } : { width: 440, height: 260 }), props: it[2] });
  else run(it[1], it[2]);
}

function menuIcon(command) {
  const name = command === "unread" || command === "read" ? "circle-check"
    : command.endsWith(".close") ? "x" : command.endsWith(".rename") ? "square-pen"
    : command === "worktree" ? "git-branch" : "plus";
  return `mods/workspace-chrome/${name}.svg`;
}

function renderMenu(state) {
  const t = theme(), list = items(state.git);
  state.at = Math.min(state.at, list.length - 1);
  return v_flex().id("space-menu").track_focus(state.handle).w_full().min_h(0).p(5).bg(t.popover).text_size(12.8)
    .on_key_down((e, cx) => {
      if (e.key === "down") state.at = (state.at + 1) % list.length;
      else if (e.key === "up") state.at = (state.at + list.length - 1) % list.length;
      else if (e.key === "enter") choose(state, state.at);
      else if (e.key === "escape") closeOverlay(props().overlay);
      else return;
      cx.notify();
    })
    .children(list.map((it, i) => v_flex()
      .when(i > 0 && it[1].endsWith(".close"), (el) => el.child(div().mx(7).my(4).h(1).bg(t.border)))
      .child(h_flex().id(`sm-${i}`).h(31).px(8).gap(9).rounded(7).items_center().text_color(t.foreground)
        .when(i === state.at, (el) => el.bg(t.selected))
        .hover((s) => s.bg(t.hover))
        .on_click(() => choose(state, i))
        .child(svg(menuIcon(it[1])).size(14).flex_none().text_color(t.muted))
        .child(div().flex_1().child(it[0])))));
}

export default class Spaces extends View {
  init(_props, cx) {
    if (props()?.contextMenu) { this.contextMenu = initMenu(cx); return; }
    this.git = {}; // where() -> { name, branch, ahead, behind, repo, linked }, null: not a repo
    this.checked = {}; // where() -> when it was last looked at
    this.unsure = new Set(); // where()s git couldn't answer for (a machine away)
    this.pending = new Set(); // where()s to look at next
    this.busy = {}; // pane -> an agent working or a program in front of its shell
    this.ready = {}; // machine -> its layout was readable at the last look
    this.at = {}; // space -> its where() at the last look
    this.watching = new Map(); // local repos' pending folder watches
    // Spaces made while this runs wait (at most a moment) for their git, so a
    // worktree appears under its repo instead of jumping there.
    this.shown = new Set(spaces().map((s) => s.id));
    this.born = {};
    // The left press on a space or overview tab row, until let go: { kind, id,
    // machine | space, down, bounds, scrolled, lifted }; once lifted also
    // { inside, to, at, pane }.
    this.drag = null;
    this.keys = cx.focus_handle(); // holds the keyboard while a row is lifted, for Escape
    this.groups = new Map(); // dragGroup() -> its rows as last drawn: [{ id, h }]
    this.liftedCopy = null; // the lifted row's copy, as last drawn
    this.scroll = ScrollHandle.new(); // the list's position: the active space is brought into view through it
    this.activeAt = -1; // the active space's place among the list's children (headers and rows), -1 when not drawn
    this.machines = [];
    try {
      this.reconnecting = JSON.parse(localStorage.getItem("machines.reconnecting") ?? "{}");
      if (!this.reconnecting || typeof this.reconnecting !== "object" || Array.isArray(this.reconnecting)) this.reconnecting = {};
      for (const state of Object.values(this.reconnecting)) state.busy = false;
    } catch { this.reconnecting = {}; }
    try { this.folded = new Set(JSON.parse(localStorage.getItem("machines.folded") ?? "[]")); } catch { this.folded = new Set(); }
    this.tags = new HostTags();
    this.tags.start(cx);
    startWindowTitle(cx);
    cx.spawn(async (cx) => {
      for (;;) {
        const c = await nextCommand();
        if (c === "toggle") setShared(OVERVIEW, !shared(OVERVIEW));
        // From MOVE_RUNNER: what kept a tab from moving as it was dropped.
        else if (c.startsWith("move-failed ")) notify({ title: "Move tab", body: c.slice("move-failed ".length), level: "error" });
        cx.notify();
      }
    });
    this.refreshMachines(cx);
    cx.timer.every(15000, cx => this.refreshMachines(cx));
    // Refresh only when the refs could have changed (see `due`).
    cx.timer.every(250, (cx) => this.checkNew(cx));
  }

  checkNew(cx) {
    const now = Date.now();
    const sp = spaces();
    for (const s of sp) if (!this.shown.has(s.id)) this.born[s.id] ??= now;
    const due = this.due(now, sp, panes());
    if (due.size) this.refreshGit(due, cx);
    if (sp.some((s) => !this.shown.has(s.id)) || this.orderingDue(now)) cx.notify();
  }

  // Places whose git could have changed: new ones (a new space, a cd), where a
  // command or an agent's turn just ended (a checkout, a commit, edits), those on
  // a machine that is back, and repos in view whose fallback is due.
  due(now, sp, ps) {
    // Moved there: what it knew of that place may be old.
    const at = {};
    for (const s of sp) at[s.id] = where(s, ps);
    const keys = new Set(Object.values(at).filter((k) => JSON.parse(k)[1]));
    for (const k of Object.keys(this.git)) if (!keys.has(k)) {
      delete this.git[k];
      delete this.checked[k];
      this.unsure.delete(k);
    }
    const repos = new Set(Object.values(this.git).filter(Boolean).map((g) => g.repo));
    for (const [repo, pending] of this.watching) if (!repos.has(JSON.stringify([null, repo]))) {
      this.watching.delete(repo);
      pending.cancel();
    }
    const due = new Set([...keys].filter((k) => !(k in this.git)));
    for (const [id, k] of Object.entries(at)) if (this.at[id] && this.at[id] !== k && keys.has(k)) due.add(k);
    this.at = at;
    const spaceOf = {};
    for (const s of sp) for (const t of s.tabs ?? []) spaceOf[t.id] = s;
    const busy = {};
    for (const p of ps) {
      if (!p.terminal || !spaceOf[p.tab]) continue;
      busy[p.pane] = p.status === "working" || !(p.program?.shell || p.program?.agent);
      if (this.busy[p.pane] && !busy[p.pane]) this.sameRepo(at[spaceOf[p.tab].id], keys).forEach((k) => due.add(k));
    }
    this.busy = busy;
    for (const m of machines()) {
      const ready = m.layout === "ready";
      if (ready && this.ready[m.name] === false) for (const k of keys) if (JSON.parse(k)[0] === m.name) due.add(k);
      this.ready[m.name] = ready;
    }
    if (window().active) {
      for (const k of keys) {
        const asks = this.git[k] || this.unsure.has(k);
        if (asks && !this.folded.has(JSON.parse(k)[0]) && now - (this.checked[k] ?? 0) > FALLBACK) due.add(k);
      }
    }
    return due;
  }

  // `key` and the other places in its repo (a commit there moves their ahead/behind).
  sameRepo(key, keys) {
    const repo = this.git[key]?.repo;
    return [key, ...(repo ? [...keys].filter((k) => this.git[k]?.repo === repo) : [])];
  }

  refreshMachines(cx) {
    cx.spawn(async cx => {
      try { const r = await hc(["machine", "ls", "--json"]); if (r.code === 0) this.machines = (JSON.parse(r.stdout).machines ?? []).filter((m) => !m.temporary); } catch {}
      cx.notify();
    });
  }

  rebuilt(machine) {
    return machine?.state === "unreachable" && /^a different core answers there \("[^"]+"\)$/.test(machine.why ?? "");
  }

  reconnect(machine, cx) {
    const name = machine.name;
    if (this.reconnecting[name]?.busy) return;
    const state = this.reconnecting[name] ??= { machine, removed: false };
    state.busy = true;
    state.error = null;
    localStorage.setItem("machines.reconnecting", JSON.stringify(this.reconnecting));
    cx.notify();
    cx.spawn(async cx => {
      try {
        const ask = async args => {
          const r = await hc([...args, "--json"]);
          if (r.code !== 0) {
            let error;
            try { error = JSON.parse(r.stdout || r.stderr).error?.message; } catch {}
            throw new Error(error || r.stderr || r.stdout || "Couldn't connect.");
          }
        };
        if (!state.removed) {
          await ask(["machine", "rm", name]);
          state.removed = true;
          localStorage.setItem("machines.reconnecting", JSON.stringify(this.reconnecting));
        }
        const args = ["machine", "add"];
        if (machine.via) args.push("--via", machine.target);
        else args.push(machine.target);
        args.push("--name", name);
        if (machine.session) args.push("--session", machine.session);
        if (machine.temporary) args.push("--temp");
        await ask(args);
        this.folded.delete(name);
        localStorage.setItem("machines.folded", JSON.stringify([...this.folded]));
        delete this.reconnecting[name];
      } catch (e) {
        state.error = String(e.message ?? e);
        state.busy = false;
      }
      localStorage.setItem("machines.reconnecting", JSON.stringify(this.reconnecting));
      this.refreshMachines(cx);
      cx.notify();
    });
  }

  // One look at a time, each place once however often it was asked for meanwhile.
  refreshGit(keys, cx) {
    for (const k of keys) this.pending.add(k);
    if (this.refreshing) return;
    this.refreshing = true;
    cx.spawn(async (cx) => {
      while (this.pending.size) {
        const keys = [...this.pending];
        this.pending.clear();
        let next = 0;
        await Promise.all(Array.from({ length: Math.min(AT_ONCE, keys.length) }, async () => {
          while (next < keys.length) await this.check(keys[next++], cx);
        }));
      }
      this.refreshing = false;
      cx.notify();
    });
  }

  // One place's git: branch, ahead/behind, its repo.
  async check(key, cx) {
    const [on, cwd] = JSON.parse(key);
    this.checked[key] = Date.now();
    this.unsure.delete(key);
    try {
      // Ref-only reads avoid scanning the worktree or waking its index watch.
      // Two reads: a folder name may itself contain a newline.
      const [r, common] = await both(
        exec("git", ["rev-parse", "--path-format=absolute", "--show-toplevel"], { cwd, on }),
        exec("git", ["rev-parse", "--path-format=absolute", "--git-common-dir"], { cwd, on }),
      );
      if (r.code !== 0 || common.code !== 0) {
        // Only git's own "no" is remembered as no repo; anything else is asked again.
        if (!/not a git repository/i.test(r.code !== 0 ? r.stderr : common.stderr)) {
          this.unsure.add(key);
          this.git[key] ??= null;
        } else this.git[key] = null;
        return;
      }
      // The repo's own .git folder names it; a worktree's top differs from it.
      const top = r.stdout.replace(/\n$/, ""), repo = common.stdout.replace(/\n$/, "");
      const [branch, counts] = await both(
        exec("git", ["symbolic-ref", "-q", "HEAD"], { cwd, on }),
        exec("git", ["rev-list", "--left-right", "--count", "HEAD...@{upstream}"], { cwd, on }),
      );
      const name = repoName(repo);
      const [ahead, behind] = counts.code === 0 ? counts.stdout.trim().split(/\s+/).map(Number) : [0, 0];
      const info = { name, branch: branch.code === 0 ? branch.stdout.trim().replace(/^refs\/heads\//, "") : "(detached)", ahead, behind, repo: JSON.stringify([on, repo]), linked: repo !== `${top}/.git` };
      this.git[key] = info;
      if (!on) this.watch(repo, cx);
    } catch {
      // Couldn't ask (the machine is away): keep what it showed, look again later.
      this.git[key] ??= null;
      this.unsure.add(key);
    }
  }

  watch(repo, cx) {
    if (this.watching.has(repo)) return;
    const pending = watchFolder(repo);
    this.watching.set(repo, pending);
    cx.spawn(async (cx) => {
      let current = pending;
      try {
        for (;;) {
          await current;
          if (this.watching.get(repo) !== current) return;
          const mine = JSON.stringify([null, repo]);
          const keys = Object.keys(this.git).filter((k) => this.git[k]?.repo === mine);
          if (!keys.length) break;
          this.refreshGit(keys, cx);
          current = watchFolder(repo);
          this.watching.set(repo, current);
        }
      } catch {}
      if (this.watching.get(repo) === current) this.watching.delete(repo);
    });
  }

  menu(w) {
    // A popup is as tall as its items; height is only the most.
    openOverlay({ mod: "host-spaces", kind: "popup", width: 200, height: 320, props: { contextMenu: true, tab: "space", target: { id: w.id } } });
  }

  orderingDue(now) {
    return this.ordering && now - this.ordering.at >= 1000
      && this.ordering.machines.every(name => machines().some(m => m.name === name && m.layout === "ready"));
  }

  // Spaces in order, each worktree space moved under its main checkout's.
  ordered() {
    const sp = spaces(), ps = panes();
    const ready = (w) => this.shown.has(w.id) || where(w, ps) in this.git || Date.now() - (this.born[w.id] ??= Date.now()) > 1500;
    for (const w of sp) if (!this.shown.has(w.id) && ready(w)) this.shown.add(w.id);
    const list = sp.map((w, i) => ({ w, i, g: this.git[where(w, ps)] ?? null }));
    const mains = new Set(list.filter((r) => r.g && !r.g.linked).map((r) => r.g.repo));
    const nested = (r) => r.g?.linked && mains.has(r.g.repo);
    const out = [];
    const placed = new Set(); // repos whose worktrees are listed (under the first of its spaces)
    for (const r of list) {
      if (nested(r)) continue;
      out.push({ ...r, tree: null });
      if (!r.g || r.g.linked || placed.has(r.g.repo)) continue;
      placed.add(r.g.repo);
      const kids = list.filter((k) => nested(k) && k.g.repo === r.g.repo);
      kids.forEach((k, n) => out.push({ ...k, tree: n === kids.length - 1 ? "└─" : "├─" }));
    }
    // Simulate the batch so later indexes include earlier moves. An attempted
    // write can lose a sync conflict: allow the echo to settle before retrying.
    const order = sp.map(w => w.id);
    const target = out.map(r => r.w.id);
    const key = JSON.stringify([order, target, machines()]);
    if (order.every((id, i) => id === target[i])) {
      this.ordering = null;
    } else if (this.ordering?.key !== key || this.orderingDue(Date.now())) {
      const moved = new Set();
      this.ordering = { key, at: Date.now(), machines: [] };
      for (let i = 0; i < out.length; i++) {
        const from = order.indexOf(out[i].w.id);
        if (from === i) continue;
        run("space.move", { id: out[i].w.id, index: i + 1 });
        moved.add(out[i].w.machine ?? null);
        order.splice(i, 0, order.splice(from, 1)[0]);
      }
      this.ordering.machines = [...moved];
    }
    return out.filter(r => this.shown.has(r.w.id));
  }

  // The rows, under a header per machine once one isn't this computer.
  grouped(t, collapsed) {
    const rows = this.ordered();
    const overview = !collapsed && Boolean(shared(OVERVIEW));
    const ps = overview ? panes() : [];
    const ags = overview ? agents() : [];
    const byAddress = new Map(overview ? terminals().map((x) => [x.address, x]) : []);
    const draw = (r, lifted = false) => (r.slot ? [r.slot] : collapsed ? [this.compact(r, t)]
      : [this.row(r, t, lifted), ...(overview ? this.tabRows(r, t, ps, ags, byAddress, lifted) : [])]);
    // Where the active space's row lands among the children this returns: the list scrolls by its direct
    // children, and machine headers, login notes, loading rows and the overview's tab rows count too.
    this.activeAt = -1;
    let before = 0;
    this.groups = new Map();
    this.liftedCopy = null;
    // Machine m's rows drawn, the first of them landing at child `at`. While one
    // of them is lifted, it is drawn as the copy, and a slot where it would land.
    const drawFrom = (m, mine, at) => {
      let list = mine;
      if (!collapsed) {
        // head: the space row alone, tabs: its overview tab rows (see crossLanding).
        const members = mine.map((r) => {
          const tabs = overview ? (r.w.tabs ?? []).length : 0;
          return { id: r.w.id, h: rowHeight(r) + tabs * TAB_ROW, head: rowHeight(r), tabs };
        });
        this.groups.set(dragGroup("space", m), members);
        const d = this.drag?.lifted && this.drag.kind === "space" && this.drag.machine === m ? this.drag : null;
        const from = d ? mine.findIndex((r) => r.w.id === d.id) : -1;
        if (from >= 0) {
          this.liftedCopy = draw(mine[from], true);
          list = mine.filter((_r, j) => j !== from);
          list.splice(Math.min(d.inside ? d.to : from, list.length), 0, { slot: this.slot(d, members[from].h, t, Boolean(d.inside)) });
        }
      }
      return list.flatMap((r) => {
        const els = draw(r);
        if (r.w?.active) this.activeAt = at;
        at += els.length;
        return els;
      });
    };
    const remote = [...new Set([...rows.map(r => r.w.machine).filter(Boolean), ...this.machines.map(m => m.name), ...Object.keys(this.reconnecting)])].sort();
    const loading = m => {
      const layout = machines().find(k => k.name === m)?.layout;
      return layout === "loading" || (!layout && this.machines.some(k => k.name === m && k.state === "connected"))
        || spaces().some(s => (s.machine ?? null) === m && !this.shown.has(s.id));
    };
    const loadingRow = m => h_flex().id(`machine-loading-${m ?? "local"}`).h(28).flex_none().px(collapsed ? 0 : 8).items_center().when(collapsed, el => el.justify_center()).text_size(12).text_color(t.dim).child(collapsed ? "…" : "Loading…");
    if (!remote.length) {
      if (loading(null) && !rows.length) return [loadingRow(null)];
      return drawFrom(null, rows, 0);
    }
    const machineNames = [null, ...remote];
    return machineNames.flatMap((m) => {
      const mine = rows.filter((r) => (r.w.machine ?? null) === m);
      const repair = this.reconnecting[m];
      const machine = this.machines.find(k => k.name === m) ?? repair?.machine;
      const connected = !m || machine?.state === "connected";
      const rebuilt = this.rebuilt(machine) || !!repair;
      const login = machine?.state === "needs_login" ? `hc machine login ${m}` : null;
      const folded = this.folded.has(m);
      const icon = svg(`mods/workspace-chrome/${m ? "server" : "monitor"}.svg`).size(13).flex_none();
      const badge = div().absolute().right(-3).bottom(-2).size(6).rounded(3).border_1().border_color(t.chrome).bg(connected ? t.ansi2 : t.dim);
      const head = h_flex().id(`machine-${m ?? "local"}`).h(26).flex_none().px(collapsed ? 0 : 8).gap(7).items_center().text_size(11).text_color(t.dim)
        .when(collapsed, el => el.mt(4).w(RAIL_CELL).justify_center().rounded(6).tooltip(login ? `${m} needs a login: run ${login}. Click for Copy.` : m ? `${m} · ${connected ? "connected" : (machine?.state ?? "asleep").replace(/_/g, " ")}` : "This computer"))
        .cursor_pointer().hover(s => s.bg(t.hover))
        .on_click((_e, cx) => {
          if (collapsed && login) { run("app.settings", { section: "machines" }); return; }
          folded ? this.folded.delete(m) : this.folded.add(m);
          localStorage.setItem("machines.folded", JSON.stringify([...this.folded]));
          cx.notify();
        })
        .when(machine?.keeps_running_after_logout === false, el => el.child(div().id(`machine-logout-${m}`)
          .flex_none().text_color(t.blocked).tooltip("Agents stop when you disconnect. Click for the fix.")
          .on_click((_e, cx) => { cx.stop_propagation(); openOverlay({ mod: "machine-add", kind: "dialog", width: 560 }); }).child("⚠")))
        .when(!collapsed, el => el.child(icon.text_color(this.tags.color(t, m))))
        .when(collapsed, el => el.child(div().relative().flex_none().child(icon.text_color(this.tags.color(t, m))).when(Boolean(m), el => el.child(badge))))
        .when(!collapsed, el => el.child(this.tags.el(t, m)).child(div().flex_1().truncate().child(m ?? "This computer"))
          .when(!connected && !rebuilt && !login, el => el.child(div().flex_none().child((machine?.state ?? "asleep").replace(/_/g, " "))))
          .when(rebuilt, el => el.child(h_flex().flex_none().gap(3).items_center()
            .child(div().max_w(140).truncate().child(repair?.error || "rebuilt ·"))
            .child(div().id(`machine-connect-${m}`).text_color(repair?.error ? t.blocked : t.muted)
              .hover(s => s.text_color(t.foreground))
              .tooltip(repair?.error || "This machine was rebuilt or replaced. Click to connect to the new one.")
              .on_click((_e, cx) => { cx.stop_propagation(); this.reconnect(machine, cx); })
              .child(repair?.busy ? "Connecting…" : "Connect"))))
          .when(connected, el => el.child(div().id(`machine-add-${m ?? "local"}`).flex_none().px(4).rounded(4).hover(s => s.bg(t.hover).text_color(t.foreground))
            .on_click((_e, cx) => { cx.stop_propagation(); run("space.new", { machine: m ?? "" }); }).child("+")))
          .child(div().size(6).rounded(3).flex_none().bg(connected ? t.ansi2 : t.dim))
          .child(svg(`mods/workspace-chrome/chevron-${folded ? "right" : "down"}.svg`).size(11).flex_none()));
      const empty = h_flex().id(`machine-new-${m ?? "local"}`).h(28).flex_none().px(collapsed ? 0 : 8).gap(7).items_center().rounded(7)
        .text_size(12).text_color(t.dim).hover(s => s.bg(t.hover).text_color(t.foreground))
        .on_click(() => run("space.new", { machine: m ?? "" }))
        .when(collapsed, el => el.w(RAIL_CELL).rounded(6).justify_center().tooltip(`New space on ${m ?? "this computer"}`)
          .child(h_flex().size(18).rounded(5).border_1().border_color(t.dim).items_center().justify_center()
            .child(svg("mods/workspace-chrome/plus.svg").size(10))))
        .when(!collapsed, el => el.child(svg("mods/workspace-chrome/plus.svg").size(12)).child("New space there"));
      if (!collapsed && rebuilt) { before += 1; return [head]; }
      const cell = collapsed ? railCell : (el) => el;
      const guidance = !collapsed && login ? [v_flex().px(8).pb(6).gap(3).flex_none()
        .child(div().text_size(11).text_color(t.blocked).child("needs a login: run"))
        .child(h_flex().gap(5).items_center()
          .child(div().flex_1().min_w(0).truncate().tooltip(login).text_size(11).text_color(t.muted).child(login))
          .child(div().id(`machine-login-copy-${m}`).flex_none().px(5).py(2).rounded(4)
            .text_size(11).text_color(t.foreground).bg(t.raised).cursor_pointer().hover(s => s.bg(t.hover))
            .on_click((_e, cx) => { cx.stop_propagation(); cx.write_to_clipboard(login); this.copiedLogin = login; cx.notify(); })
            .child(this.copiedLogin === login ? "Copied" : "Copy")))] : [];
      const items = [cell(head), ...guidance, ...(folded ? [] : mine.length ? drawFrom(m, mine, before + 1 + guidance.length) : [loading(m) ? loadingRow(m) : cell(empty)])];
      before += items.length;
      return items;
    });
  }

  // Only what's unusual, after the name: "herdr \u00b7 spike \u21912 \u21931". The repo or
  // branch goes when the name already says it (a worktree is named after its branch),
  // and master/main go: nearly every space is on one. When the row is full, it
  // and the name both start from their text's width and give way in proportion.
  gitTail(g, tree, name, t) {
    const raw = g.branch ?? "detached";
    const fullName = name.toLowerCase();
    const emoji = EMOJI.exec(name)?.[0];
    const label = emoji ? name.slice(emoji.length).trim().toLowerCase() : fullName;
    const same = (a) => {
      const text = a.toLowerCase();
      return text === fullName || text === label;
    };
    const branch = same(raw) || raw === "master" || raw === "main" ? "" : raw;
    const repo = tree || same(g.name) ? "" : g.name;
    const where = [repo, branch].filter(Boolean).join(" \u00b7 ");
    return h_flex()
      .flex_auto()
      .min_w(where ? SIDE_MIN : 0)
      .gap(5)
      .justify_end()
      .items_center()
      .text_size(11.5)
      .text_color(t.dim)
      .when(Boolean(where), (el) => el.child(div().min_w(0).truncate().child(where)))
      .when(g.ahead > 0, (el) => el.child(div().flex_none().text_color(t.ansi2).child(`\u2191${g.ahead}`)))
      .when(g.behind > 0, (el) => el.child(div().flex_none().text_color(t.ansi1).child(`\u2193${g.behind}`)));
  }

  // A space's row; `lifted`: its copy following the pointer, which takes no input.
  row({ w, g, tree }, t, lifted = false) {
    const on = w.active;
    const colors = shared("space.colors") ?? {};
    const color = colors[w.id] ?? "ansi6";
    const fill = color.startsWith("#") ? color : (MARK[color] ?? t[color]);
    return v_flex()
      .id(lifted ? `space-lifted-${w.id}` : `space-${w.id}`)
      .px(8)
      .h(rowHeight({ tree }))
      .flex_none()
      .justify_center()
      .rounded(8)
      .when(on, (el) => el.bg(t.selected))
      .when(lifted && !on, (el) => el.bg(t.hover))
      // A tab from another space would go here, last.
      .when(!lifted && this.dropsOn(w.id)?.row === true, (el) => el.border_1().border_color(t.accent))
      // Rows passing under a lifted one don't light up.
      .when(!on && !lifted && !this.drag?.lifted, (el) => el.hover((s) => s.bg(t.hover)))
      .when(!lifted, (el) => el
        .on_mouse_down("left", (e, cx) => this.press(e, cx, { kind: "space", id: w.id, machine: w.machine ?? null }))
        .on_mouse_down("right", () => this.menu(w)))
      .child(
        h_flex()
          .gap(9)
          .items_center()
          .when(Boolean(tree), el => el.pl(22).child(svg("mods/workspace-chrome/branch.svg").size(13).flex_none().text_color(t.dim)))
          .when(Boolean(this.number(w)), el => el.child(h_flex().h(16).min_w(16).px(3).flex_none().rounded(4).bg(t.accent).items_center().justify_center()
            .text_size(10.5).font_bold().text_color(t.accent_foreground).child(this.number(w))))
          .when(!tree, el => el.child(h_flex().size(18).flex_none().rounded(5).bg(fill).items_center().justify_center().text_size(10.5).font_bold().text_color("#ffffff").child(spaceAvatar(w.name))))
          .child(h_flex().flex_initial().gap(5).items_center()
            .child(this.tags.el(t, w.machine))
            .child(div().flex_initial().min_w(SIDE_MIN).truncate().text_color(t.foreground).child(w.name)))
          .child(g ? this.gitTail(g, tree, w.name, t) : div().flex_1()),
      );
  }

  // The number C-o C-<n> selects this space with, while the prefix popup is open.
  number(w) {
    if (!shared(PREFIX_OPEN)) return null;
    const n = spaces().findIndex((s) => s.id === w.id) + 1;
    return n >= 1 && n <= 9 ? String(n) : null;
  }

  // The overview's rows under a space: one per tab. While one of them is
  // lifted, it is drawn as the copy, and a slot where it would land; its own
  // space keeps the slot where it was while it would go to another space,
  // which opens one among its tabs.
  // `lifted`: the rows of a lifted space's copy.
  tabRows({ w, tree }, t, ps, ags, byAddress, lifted = false) {
    const tabs = w.tabs ?? [];
    const row = (tab, i, copy) => this.tabRow(w, tree, tab, i, t, ps, ags, byAddress, copy);
    if (lifted) return tabs.map((tab, i) => row(tab, i, true));
    this.groups.set(dragGroup("tab", w.id), tabs.map((tab) => ({ id: tab.id, h: TAB_ROW })));
    const into = this.dropsOn(w.id);
    if (into && !into.row) {
      const els = tabs.map((tab, i) => row(tab, i, false));
      els.splice(into.to, 0, this.slot(this.drag, TAB_ROW, t, true, "tab-slot-into"));
      return els;
    }
    const d = this.drag?.lifted && this.drag.kind === "tab" && this.drag.space === w.id ? this.drag : null;
    const from = d ? tabs.findIndex((tab) => tab.id === d.id) : -1;
    if (from < 0) return tabs.map((tab, i) => row(tab, i, false));
    this.liftedCopy = [row(tabs[from], from, true)];
    const els = tabs.flatMap((tab, i) => (i === from ? [] : [row(tab, i, false)]));
    els.splice(Math.min(d.inside ? d.to : from, els.length), 0, this.slot(d, TAB_ROW, t, Boolean(d.inside && !d.into)));
    return els;
  }

  // Where the lifted tab would go when space `id` is another one it is over:
  // { space, to, row } (see crossLanding), else null.
  dropsOn(id) {
    const into = this.drag?.lifted ? this.drag.into : null;
    return into?.space === id ? into : null;
  }

  // One overview tab row; `lifted`: its copy following the pointer, which takes no input.
  tabRow(w, tree, tab, i, t, ps, ags, byAddress, lifted) {
    const mine = ags.filter((a) => a.tab === tab.id);
    const tabPanes = ps.filter((p) => p.tab === tab.id);
    const lead = tabPanes.find((p) => p.program?.agent) ?? tabPanes.find((p) => p.focused) ?? tabPanes[0];
    const here = w.active && tab.active;
    const st = tab.status;
    const runs = backgroundRuns(tabPanes.filter((p) => p.terminal).map((p) => byAddress.get(p.terminal)));
    const mark = st === "working" ? svg("mods/workspace-chrome/spinner.svg").size(10).flex_none().text_color(t.working).spin(900)
      : st === "blocked" || st === "done" ? div().size(7).mx(1.5).flex_none().rounded(4).bg(t[st])
      : st === "idle" ? div().size(7).mx(1.5).flex_none().rounded(4).border(1.5).border_color(t.idle ?? t.dim)
      : div().w(10).flex_none();
    const agentChip = (a) => h_flex().flex_none().gap(3).items_center()
      .child(div().text_size(10.5).text_color(a.status === "idle" ? t.dim : (t[a.status] ?? t.dim)).child(a.program?.name ?? a.app ?? "agent"));
    return h_flex()
      .id(lifted ? `space-tab-lifted-${tab.id}` : `space-tab-${tab.id}`)
      .h(TAB_ROW)
      .flex_none()
      .pl(tree ? 50 : 36)
      .pr(8)
      .gap(7)
      .rounded(6)
      .items_center()
      .text_size(12)
      .when(here || lifted, (el) => el.bg(t.hover))
      .when(!lifted && !this.drag?.lifted, (el) => el.hover((s) => s.bg(t.hover)))
      .when(!lifted, (el) => el
        .on_mouse_down("left", (e, cx) => this.press(e, cx, { kind: "tab", id: tab.id, space: w.id, machine: w.machine ?? null }))
        .on_mouse_down("right", (_e, cx) => { cx.stop_propagation(); openOverlay({ mod: "host-spaces", kind: "popup", width: 200, height: 220, props: { contextMenu: true, tab: "tab", target: { id: tab.id, space: w.id } } }); }))
      .child(div().w(12).flex_none().text_size(10.5).text_color(shared(PREFIX_OPEN) && w.active ? t.accent : t.dim).when(Boolean(shared(PREFIX_OPEN)) && w.active, el => el.font_bold()).child(String(i + 1)))
      .child(mark)
      .child(div().flex_shrink(1).min_w(0).truncate()
        .text_color(here ? t.foreground : st === "blocked" ? t.blocked : t.muted)
        .when(here, (el) => el.font_semibold())
        .child(tabName(tab, lead) + (tab.zoomed ? "  Z" : "")))
      .when(Boolean(runs), (el) => el.child(backgroundEl(t, runs, `space-tab-${lifted ? "lifted-" : ""}runs-${tab.id}`)))
      .child(div().flex_1())
      .when(st === "blocked", (el) => el.child(div().flex_none().px(5).h(16).rounded(4).bg(t.blocked + "26").text_size(10).font_semibold().text_color(t.blocked).flex().items_center().child("Needs you")))
      .children(mine.slice(0, 3).map(agentChip))
      .when(mine.length > 3, (el) => el.child(div().text_size(10.5).text_color(t.dim).child(`+${mine.length - 3}`)))
      .when(tabPanes.length > 1, (el) => el.child(div().flex_none().text_size(10.5).text_color(t.dim).child(`${tabPanes.length}▦`)));
  }

  // A left press on a space or overview tab row (`what`: { kind, id, machine, space? }).
  // It stays a click until it moves LIFT px; see follow().
  press(e, cx, what) {
    this.drag = { ...what, down: e.position, bounds: e.bounds ?? null, scrolled: this.scroll.offset().y, lifted: false };
    cx.notify();
  }

  // The pointer anywhere in the window while a row is pressed (`released`: let
  // go). Positions are window px; the list's offset and row heights are px at zoom 1.
  follow(e, cx, released) {
    const d = this.drag;
    if (!d) return;
    // No button held: it was let go outside the window.
    if (!released && e.pressed_button !== "left") return this.drop(cx);
    const zoom = settings().zoom || 1;
    if (!d.lifted) {
      if (released) {
        this.drag = null;
        if (!d.bounds || inBounds(e.position, d.bounds)) run(d.kind === "tab" ? "tab.select" : "space.select", { id: d.id });
        cx.notify();
        return;
      }
      if (!d.bounds || Math.max(Math.abs(e.position.x - d.down.x), Math.abs(e.position.y - d.down.y)) < LIFT * zoom) return;
      d.lifted = true;
      d.pane = focused()?.pane ?? null;
      // A tab that can go to another space (see movablePane); any other only reorders.
      d.movable = d.kind === "tab" && Boolean(movablePane(panes(), d.id));
      this.keys.focus();
    }
    const members = this.groups.get(dragGroup(d.kind, d.kind === "tab" ? d.space : d.machine)) ?? [];
    const from = members.findIndex((m) => m.id === d.id);
    if (from < 0) return this.drop(cx);
    const p = e.local_position, b = e.bounds;
    const inside = Boolean(p && b) && p.x >= 0 && p.y >= 0 && p.x < b.width && p.y < b.height;
    const dy = (e.position.y - d.down.y) / zoom + this.scroll.offset().y - d.scrolled;
    const into = inside && d.movable ? this.across(d, dy) : null;
    const to = inside && !into ? landing(members, from, dy) : from;
    if (released) {
      if (into) this.moveAcross(d, into);
      else if (to !== from) this.move(d, members[to].id);
      return this.drop(cx);
    }
    d.inside = inside;
    d.to = to;
    d.into = into;
    // The copy keeps the pointer where it took the row.
    d.at = { x: ((p?.x ?? 0) - (d.down.x - d.bounds.x)) / zoom, y: ((p?.y ?? 0) - (d.down.y - d.bounds.y)) / zoom };
    cx.notify();
  }

  // The press ends; a lifted row gives the keyboard back to the pane that had it.
  drop(cx) {
    const d = this.drag;
    this.drag = null;
    if (d?.lifted && d.pane) run("pane.focus", { pane: d.pane });
    cx.notify();
  }

  // Moves the dragged space or tab to where `target` is now (1-based indexes
  // over spaces(), or over its space's tabs, settled ones included).
  move(d, target) {
    if (d.kind === "tab") {
      const index = (spaces().find((s) => s.id === d.space)?.tabs ?? []).findIndex((x) => x.id === target);
      if (index >= 0) run("tab.move", { id: d.id, index: index + 1 });
    } else {
      const index = spaces().findIndex((s) => s.id === target);
      if (index >= 0) run("space.move", { id: d.id, index: index + 1 });
    }
  }

  // The other space of its machine the lifted tab `d` is over, moved `dy` px:
  // crossLanding()'s answer with the space's id, or null.
  across(d, dy) {
    const rows = this.groups.get(dragGroup("space", d.machine)) ?? [];
    const from = rows.findIndex((r) => r.id === d.space);
    const tab = (this.groups.get(dragGroup("tab", d.space)) ?? []).findIndex((m) => m.id === d.id);
    if (from < 0 || tab < 0) return null;
    const at = crossLanding(rows, from, tab, dy);
    return at && { ...at, space: rows[at.space].id };
  }

  // Moves the dragged tab into another space (`into`: { space, to }, see
  // crossLanding) by starting MOVE_RUNNER, which goes on without this view.
  moveAcross(d, into) {
    const sp = spaces();
    const from = sp.find((s) => s.id === d.space), target = sp.find((s) => s.id === into.space);
    const tab = from?.tabs.find((x) => x.id === d.id);
    if (!tab || !target || (target.machine ?? null) !== (from.machine ?? null)) return;
    const pane = movablePane(panes(), d.id);
    if (!pane) {
      notify({ title: "Move tab", body: "Only a tab with one terminal pane can move to another space.", level: "info" });
      return;
    }
    exec("/bin/sh", moveTabArgs(appHome(), from, tab, pane, target, into.to), MOVE_LIMIT)
      .catch((e) => notify({ title: "Move tab", body: `The move did not start: ${e?.message ?? e}`, level: "error" }));
  }

  // Where the lifted row would land: its height, outlined (`lit`) while it would go there.
  slot(d, h, t, lit, id = `${d.kind}-slot`) {
    return div().id(id).h(h).flex_none().rounded(d.kind === "tab" ? 6 : 8)
      .when(lit, (el) => el.border_1().border_color(t.accent));
  }

  compact({ w, i }, t) {
    return railCell(h_flex()
      .id(`space-${w.id}`)
      .relative()
      .w(RAIL_CELL)
      .h(26)
      .rounded(6)
      .justify_center()
      .items_center()
      .when(w.active, (el) => el.bg(t.selected))
      .when(!w.active, (el) => el.hover((s) => s.bg(t.hover)))
      .on_click(() => run("space.select", { id: w.id }))
      .on_mouse_down("right", () => this.menu(w))
      .child(div().text_color(this.tags.color(t, w.machine)).when(w.active, (el) => el.font_bold()).child(String(i + 1)))
      .child(div().absolute().right(5).text_color(tone(t, w.status)).child(glyph(w.status))));
  }

  render() {
    if (this.contextMenu) return renderMenu(this.contextMenu);
    const t = theme();
    const collapsed = narrow();
    const palette = ["ansi6", "ansi3", "ansi4", "ansi5", "ansi2", "ansi1"];
    const sp = spaces();
    const ids = new Set(sp.map(p => p.id));
    const kept = Object.fromEntries(Object.entries(shared("space.colors") ?? {}).filter(([id]) => ids.has(id)));
    let changed = Object.keys(kept).length !== Object.keys(shared("space.colors") ?? {}).length;
    for (const p of sp) {
      if (kept[p.id] || p.name === "~") continue;
      const uses = c => Object.values(kept).filter(v => v === c).length;
      kept[p.id] = palette.reduce((best, c) => uses(c) < uses(best) ? c : best);
      changed = true;
    }
    if (changed) setShared("space.colors", kept);
    const list = this.grouped(t, collapsed);
    const lifted = this.drag?.lifted ? this.drag : null;
    const copy = lifted && this.liftedCopy;
    // Bring the active space into view when it, or its place in the list, changes; a row already in view stays put.
    // Not while a row is lifted: the list stays where the pointer found it.
    const active = sp.find(p => p.active)?.id;
    if (!lifted && (active !== this.revealed || this.activeAt !== this.revealedAt)) {
      this.revealed = active;
      this.revealedAt = this.activeAt;
      if (this.activeAt >= 0) this.scroll.scroll_to_item(this.activeAt);
    }
    return v_flex().size_full().min_h(0).bg(t.chrome).text_size(13)
      .child(h_flex().h(31).pl(16).pr(10).items_center().justify_between().text_size(11.5).text_color(t.dim)
        .when(collapsed, el => el.pl(0).pr(0).justify_center())
        .when(!collapsed, el => el.child("Spaces").child(div().flex_1()).child(div().id("space-overview").h(22).px(7).mr(2).flex().items_center().rounded(6)
          .when(Boolean(shared(OVERVIEW)), el => el.bg(t.selected).text_color(t.foreground))
          .hover(s => s.bg(t.hover).text_color(t.foreground))
          .tooltip("Show every space's tabs (C-o e)")
          .on_click(() => setShared(OVERVIEW, !shared(OVERVIEW)))
          .child(shared(OVERVIEW) ? "Tabs ▾" : "Tabs ▸")))
        .child(div().id("space-new").size(26).flex_none().flex().items_center().justify_center().rounded(6).hover(s => s.bg(t.hover).text_color(t.foreground))
          .on_click(() => run("space.new")).child(svg("mods/workspace-chrome/plus.svg").size(14))))
      // The list's area: pointer positions are taken relative to it, and the lifted copy is placed in it.
      .child(v_flex().id("space-list-area").relative().flex_1().min_h(0)
        .when(Boolean(this.drag), el => el.on_window_mouse_move((e, cx) => this.follow(e, cx, false)))
        .on_window_mouse_up("left", (e, cx) => this.follow(e, cx, true))
        .when(Boolean(lifted), el => el.track_focus(this.keys)
          .on_key_down((e, cx) => { if (e.key === "escape") { cx.stop_propagation(); this.drop(cx); } }))
        .child(v_flex().flex_1().min_h(0).px(collapsed ? 0 : 8).pb(14).overflow_y_scrollbar().mode("always").track_scroll(this.scroll)
          // A block above (another mod's) growing, or the window resizing, shrinks this list and can push the active space out.
          .on_size_change((_size, cx) => { if (!this.drag?.lifted && this.activeAt >= 0) { this.scroll.scroll_to_item(this.activeAt); cx.notify(); } })
          .children(list))
        // A popup layer, so the copy shows over the rest of the window too.
        .when(Boolean(this.drag), el => el.child(Popup.new("space-lift-layer", div().size(0)).absolute().size(0)
          .left(lifted?.at?.x ?? 0).top(lifted?.at?.y ?? 0)
          .when(Boolean(copy), layer => layer.content(v_flex().w(lifted.bounds.width / (settings().zoom || 1)).rounded(8)
            .bg(t.chrome).border_1().border_color(t.border).shadow_md().children(copy))))));
  }
}
