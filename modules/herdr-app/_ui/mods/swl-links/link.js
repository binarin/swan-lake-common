// swl-links: Ctrl-clicks on links to directories, which any program may print
// (swl does, for its workspaces: tools/swl/src/workspace_link.rs).
//
// The contract for producers:
// - file://<host><path>#cd: the clicked terminal changes into <path>, by
//   typing `cd -- '<path>'` into it (hc send), but only while a shell is in
//   front of it and <path> is a directory there (test -d on the terminal's
//   machine); otherwise a toast says why and nothing is typed.
// - file://<host><path>#tab: a new tab opens at <path> in the clicked
//   terminal's space (the tab opens on the space's machine).
// - <path> is absolute, without a trailing slash, and percent-encoded: every
//   byte outside A-Za-z0-9-._~/ as %XX. <host> is the output of `uname -n` on
//   the machine that printed the link, percent-encoded the same way (without
//   the /); empty means the machine that opens the link. A link with another
//   host (hostname -f, other letter case) is a producer's bug: it gets the
//   toast for another machine.
// Both act only when the link names the clicked terminal's machine: its
// Herdr name, its `uname -n`, an empty host or localhost; a link from another
// machine (e.g. printed through ssh) gets a toast. A path with control
// characters is refused, since cd types it into a shell.
//
// For older swl output, a link to a workspace root (.../workspaces/<name>)
// without a fragment is a cd link too. Any other file: link (no fragment,
// another fragment) passes to the next handler, as an ordinary file link.
// The URI is parsed from link.raw, since link.path is null for another host.
import { checking, exec, hc, notify, panes, run, terminals } from "herdr";

// { host, path, action } of file://<host><path>[#<fragment>], host and path
// percent-decoded and the path without a trailing slash, action "cd" or
// "tab"; null for a link that is not one of these.
function parse(raw) {
  const m = /^file:\/\/([^/?#]*)(\/[^?#]*)(?:#(.*))?$/.exec(raw ?? "");
  if (!m) return null;
  let host, path;
  try {
    host = decodeURIComponent(m[1]);
    path = decodeURIComponent(m[2]).replace(/\/+$/, "") || "/";
  } catch {
    return null;
  }
  if (/[\u0000-\u001f\u007f]/.test(path)) return null;
  const fragment = m[3] ?? null;
  const action = fragment === "cd" || fragment === "tab" ? fragment
    : fragment === null && /\/workspaces\/[^/]+$/.test(path) ? "cd"
    : null;
  return action && { host, path, action };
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

// The hostname of a machine (null: this computer), as producers write it.
async function hostnameOf(machine) {
  const r = await exec("uname", ["-n"], { on: machine });
  if (r.code !== 0) throw new Error(`uname -n${machine ? ` on ${machine}` : ""}: ${r.stderr.trim()}`);
  return r.stdout.trim();
}

// Whether the link's host is the clicked terminal's machine: an empty host or
// localhost, that machine's Herdr name, or its hostname, matched exactly.
async function onClickedMachine(host, source) {
  if (host === "" || host === "localhost" || (source.machine && host === source.machine)) return true;
  return host === (await hostnameOf(source.machine));
}

const where = (source) => source.machine ?? "this computer";

// The toast for a link to a directory on another machine than the clicked
// terminal's, which is not acted on.
function elsewhere(title, dir, source) {
  notify({
    title,
    body: `It is on ${dir.host}, and this terminal on ${where(source)}.`,
    level: "warning",
  });
}

async function cd(dir, source) {
  if (!(await onClickedMachine(dir.host, source))) {
    elsewhere(`Not changing into ${dir.name}`, dir, source);
    return;
  }
  const program = programOf(source);
  if (!program?.shell) {
    notify({
      title: "Not at a shell prompt",
      body: `${program?.name ?? "A program"} is in front of this terminal, so nothing was typed to change into ${dir.name}.`,
      level: "warning",
    });
    return;
  }
  const test = await exec("test", ["-d", dir.path], { on: source.machine });
  if (test.code !== 0) {
    notify({
      title: `Not changing into ${dir.name}`,
      body: test.stderr.trim() || `${dir.path} is not a directory on ${where(source)}.`,
      level: "warning",
    });
    return;
  }
  const r = await hc(["send", address(source), `cd -- ${quote(dir.path)}`]);
  if (r.code !== 0) {
    notify({ title: `Could not change into ${dir.name}`, body: (r.stderr || r.stdout).trim(), level: "error" });
  }
}

async function newTab(dir, source) {
  if (!source.space) {
    notify({ title: `No tab for ${dir.name}`, body: "This terminal is not in a space.", level: "warning" });
    return;
  }
  if (!(await onClickedMachine(dir.host, source))) {
    elsewhere(`No tab for ${dir.name}`, dir, source);
    return;
  }
  run("tab.new", { space: source.space, folder: dir.path });
}

export async function handleLink({ link, source }) {
  const target = parse(link.raw);
  if (!target) return "pass";
  if (checking()) return "pass";
  const dir = { ...target, name: target.path.slice(target.path.lastIndexOf("/") + 1) || "/" };
  if (target.action === "tab") await newTab(dir, source);
  else await cd(dir, source);
  return "handled";
}
