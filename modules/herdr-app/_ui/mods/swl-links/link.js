// swl-links: Ctrl-clicks on the workspace links swl prints with colour
// (tools/swl/src/workspace_link.rs). A workspace's name (or path) links to
// file://<host><root>, and the [tab] after it to the same URI with #tab:
// - the name changes the clicked terminal into the workspace, by typing
//   `cd -- '<root>'` into it (hc send), but only while a shell is in front of
//   it; with anything else there (an agent, an editor, ssh) a toast says so
//   and nothing is typed.
// - [tab] opens a new tab at the workspace root in the clicked terminal's
//   space (the tab opens on the space's machine).
// Both only when the link names the clicked terminal's machine; a link from
// another machine (e.g. swl run through ssh) gets a toast.
// <host> is the hostname of the machine swl ran on; empty means the machine
// that opens the link. The URI is parsed from link.raw, since link.path is
// null for another host. Any other link the rules in mod.json let through
// (a plain path, another fragment) passes to the next handler.
import { checking, exec, hc, notify, panes, run, terminals } from "herdr";

// { host, path, fragment } of file://<host><path>[#<fragment>], host and path
// percent-decoded and the path without a trailing slash, when it names a
// workspace root (.../workspaces/<name>); otherwise null. A path with control
// characters is refused too, since cd types it into a shell.
function parse(raw) {
  const m = /^file:\/\/([^/?#]*)(\/[^?#]*)(?:#(.*))?$/.exec(raw ?? "");
  if (!m) return null;
  let host, path;
  try {
    host = decodeURIComponent(m[1]);
    path = decodeURIComponent(m[2]).replace(/\/+$/, "");
  } catch {
    return null;
  }
  if (/[\u0000-\u001f\u007f]/.test(path) || !/\/workspaces\/[^/]+$/.test(path)) return null;
  return { host, path, fragment: m[3] ?? null };
}

// The word for a shell: single quotes, each ' as '\''.
const quote = (s) => `'${s.replace(/'/g, "'\\''")}'`;

// The clicked terminal as hc names it: machine/tN on another machine.
function address(source) {
  return source.machine && !source.terminal.includes("/") ? `${source.machine}/${source.terminal}` : source.terminal;
}

// The program in front of the clicked terminal (its Program), or null.
function programOf(source) {
  const addr = address(source);
  return terminals().find((x) => x.address === addr)?.program
    ?? panes().find((p) => p.pane === source.pane)?.program
    ?? null;
}

// The hostname of a machine (null: this computer), as swl reads its own.
async function hostnameOf(machine) {
  const r = await exec("uname", ["-n"], { on: machine });
  if (r.code !== 0) throw new Error(`uname -n${machine ? ` on ${machine}` : ""}: ${r.stderr.trim()}`);
  return r.stdout.trim();
}

// Whether the link's host is the clicked terminal's machine: an empty host or
// localhost, that machine's Herdr name, or its hostname.
async function onClickedMachine(host, source) {
  if (host === "" || host === "localhost" || (source.machine && host === source.machine)) return true;
  return host === (await hostnameOf(source.machine));
}

const where = (source) => source.machine ?? "this computer";

// The toast for a link to a workspace on another machine than the clicked
// terminal's, which is not acted on.
function elsewhere(title, ws, source) {
  notify({
    title,
    body: `It is on ${ws.host}, and this terminal on ${where(source)}.`,
    level: "warning",
  });
}

async function cd(ws, source) {
  if (!(await onClickedMachine(ws.host, source))) {
    elsewhere(`Not changing into ${ws.name}`, ws, source);
    return;
  }
  const program = programOf(source);
  if (!program?.shell) {
    notify({
      title: "Not at a shell prompt",
      body: `${program?.name ?? "A program"} is in front of this terminal, so nothing was typed to change into ${ws.name}.`,
      level: "warning",
    });
    return;
  }
  const r = await hc(["send", address(source), `cd -- ${quote(ws.path)}`]);
  if (r.code !== 0) {
    notify({ title: `Could not change into ${ws.name}`, body: (r.stderr || r.stdout).trim(), level: "error" });
  }
}

async function newTab(ws, source) {
  if (!source.space) {
    notify({ title: `No tab for ${ws.name}`, body: "This terminal is not in a space.", level: "warning" });
    return;
  }
  if (!(await onClickedMachine(ws.host, source))) {
    elsewhere(`No tab for ${ws.name}`, ws, source);
    return;
  }
  run("tab.new", { space: source.space, folder: ws.path });
}

export async function handleLink({ link, source }) {
  const target = parse(link.raw);
  if (!target || (target.fragment !== null && target.fragment !== "tab")) return "pass";
  if (checking()) return "pass";
  const ws = { ...target, name: target.path.slice(target.path.lastIndexOf("/") + 1) };
  if (target.fragment === "tab") await newTab(ws, source);
  else await cd(ws, source);
  return "handled";
}
