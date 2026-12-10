// open-file-link: Ctrl-clicks on file: links and paths go to the
// `open-file-link` command (common's Emacs home module installs it), which
// opens text files and directories in Emacs and everything else with
// xdg-open.
//
// A terminal on this computer: a file: URL is handed over as is (the command
// checks its host and splits a :line[:column] suffix off the path itself); a
// path as Herdr resolved it, with the line and column Herdr parsed; one Herdr
// could not resolve passes to Herdr's own opener.
//
// A terminal on another machine: a link opens only when it points at that
// machine, since a program there may print any link text with any target. A
// path does (Herdr resolves none there, so it goes along as printed, a
// relative one joined to the terminal's folder); a file: URL does when its
// host is empty, localhost, the machine's Herdr name or its `uname -n`. Such
// a link opens in Emacs over TRAMP, under /rpc:<host>: with the host Herdr's
// machine list (`hc machine ls`) gives the machine, and the command splits
// the :line[:column] off. A link to another host, or a machine without a
// host, gets a notification and opens nothing.
//
// Without the command (no Emacs module on this computer) every link passes.
import { checking, exec, hc, notify } from "herdr";

// How long a machine's host and `uname -n` are reused, in milliseconds.
const CACHE_TTL = 60000;
const cache = new Map();

// The value of fetch(), reused for CACHE_TTL under key; a failure is not kept.
async function cached(key, fetch) {
  const hit = cache.get(key);
  if (hit && Date.now() - hit.at < CACHE_TTL) return hit.value;
  const value = await fetch();
  cache.set(key, { at: Date.now(), value });
  return value;
}

// The host Herdr reaches machine by, or null when its entry has none.
function hostOf(machine) {
  return cached(`host:${machine}`, async () => {
    const r = await hc(["machine", "ls", "--json"]);
    if (r.code !== 0) throw new Error(`hc machine ls: ${(r.stderr || r.stdout).trim()}`);
    const entry = (JSON.parse(r.stdout).machines ?? []).find((m) => m.name === machine);
    return entry?.host || null;
  });
}

// The `uname -n` of machine, as a file: URL printed there names it.
function hostnameOf(machine) {
  return cached(`uname:${machine}`, async () => {
    const r = await exec("uname", ["-n"], { on: machine });
    if (r.code !== 0) throw new Error(`uname -n on ${machine}: ${r.stderr.trim()}`);
    return r.stdout.trim();
  });
}

// For a terminal on another machine: { host, path } of the link, host the
// file: URL's ("" for a path) and path as on that machine, both
// percent-decoded from a URL (null when they cannot be); null to pass the
// link on.
function remoteTarget(link, source) {
  if (link.kind === "url") {
    const m = /^file:(?:\/\/([^/?#]*))?(\/[^?#]*)/.exec(link.raw);
    if (!m) return null;
    try {
      return { host: decodeURIComponent(m[1] ?? ""), path: decodeURIComponent(m[2]) };
    } catch {
      return { host: null, path: null };
    }
  }
  const raw = link.raw;
  const path = raw.startsWith("/") || raw.startsWith("~") || !source.cwd
    ? raw
    : `${source.cwd.replace(/\/+$/, "")}/${raw}`;
  return { host: "", path };
}

// The arguments for open-file-link for a terminal on this computer, or null
// to pass the link on.
function localArgs(link) {
  if (link.kind === "url") {
    return /^file:(?:\/\/[^/?#]*)?\//.test(link.raw) ? ["--", link.raw] : null;
  }
  if (!link.path) return null;
  const position = link.line
    ? ["--line", String(link.line), ...(link.column ? ["--column", String(link.column)] : [])]
    : [];
  return [...position, "--", link.path];
}

// The arguments for open-file-link for target on the clicked terminal's
// machine, or null after a notification saying why it does not open.
async function remoteArgs(target, source) {
  const machine = source.machine;
  const { host, path } = target;
  const refuse = (title, body) => {
    notify({ title, body, level: "warning" });
    return null;
  };
  if (path === null) return refuse("Not opening the link", "Its percent-encoding is not valid UTF-8.");
  const name = path.replace(/\/+$/, "").split("/").pop() || path;
  // Host names compare ignoring letter case, Herdr's machine names exactly.
  const lower = host.toLowerCase();
  if (lower !== "" && lower !== "localhost" && host !== machine
      && lower !== (await hostnameOf(machine)).toLowerCase()) {
    return refuse(`Not opening ${name}`, `The link points at ${host}, but the terminal is on ${machine}.`);
  }
  const sshHost = await hostOf(machine);
  if (!sshHost) return refuse(`Not opening ${name}`, `Herdr's machine list gives no host for ${machine}.`);
  return ["--tramp-prefix", `/rpc:${sshHost}:`, "--", path];
}

export async function handleLink({ link, source }) {
  const target = source.machine ? remoteTarget(link, source) : null;
  const local = source.machine ? null : localArgs(link);
  if (!target && !local) return "pass";
  if (checking()) return "pass";
  let args = local;
  if (target) {
    try {
      args = await remoteArgs(target, source);
    } catch (e) {
      notify({ title: "Could not open the link", body: String(e.message ?? e), level: "error" });
      return "handled";
    }
    if (!args) return "handled";
  }
  let r;
  try {
    r = await exec("open-file-link", args);
  } catch {
    return "pass";
  }
  if (r.code !== 0) {
    notify({ title: "Could not open the link", body: (r.stderr || r.stdout).trim(), level: "error" });
  }
  return "handled";
}
