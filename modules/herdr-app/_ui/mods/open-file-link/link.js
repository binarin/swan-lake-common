// open-file-link: Ctrl-clicks on file: links and paths go to the
// `open-file-link` command (common's Emacs home module installs it), which
// opens local text files and directories in Emacs and everything else with
// xdg-open, and files on hosts listed in swanLake.emacs.fileLinkHosts in
// Emacs over TRAMP.
//
// A file: URL is handed over as is: the command reads its host and splits a
// :line[:column] suffix off the path itself. Its host, when empty or
// localhost, means the clicked terminal's machine, so for a terminal on
// another machine that machine goes along as --host. A path is handed over
// as Herdr resolved it, with the line and column Herdr parsed; one Herdr
// could not resolve passes to Herdr's own opener. Herdr resolves no paths on
// another machine: there the path goes along as printed, with --host, a
// relative one joined to the terminal's folder, and the command splits the
// :line[:column] off.
//
// Without the command (no Emacs module on this computer) every link passes.
import { checking, exec, notify } from "herdr";

// The arguments for open-file-link, or null to pass the link on.
function commandArgs(link, source) {
  if (link.kind === "url") {
    const m = /^file:(?:\/\/([^/?#]*))?\//.exec(link.raw);
    if (!m) return null;
    const host = m[1] ?? "";
    const remote = source.machine && (host === "" || host === "localhost");
    return remote ? ["--host", source.machine, "--", link.raw] : ["--", link.raw];
  }
  if (source.machine) {
    const raw = link.raw;
    const path = raw.startsWith("/") || raw.startsWith("~") || !source.cwd
      ? raw
      : `${source.cwd.replace(/\/+$/, "")}/${raw}`;
    return ["--host", source.machine, "--", path];
  }
  if (!link.path) return null;
  const position = link.line
    ? ["--line", String(link.line), ...(link.column ? ["--column", String(link.column)] : [])]
    : [];
  return [...position, "--", link.path];
}

export async function handleLink({ link, source }) {
  const args = commandArgs(link, source);
  if (!args) return "pass";
  if (checking()) return "pass";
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
