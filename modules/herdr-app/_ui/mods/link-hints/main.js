// link-hints: foot-style keyboard link hints ("URL mode"): every link on the
// focused terminal's screen gets a letter label; typing one opens that link,
// or copies it. Adapted from the example `hints` mod in the description of
// herdrdev/herdr-app#1151 (a draft by paulmiddelkoop, commit aa8489f):
// https://github.com/herdrdev/herdr-app/pull/1151
// It needs that PR's mod API (links(), setTerminalHints()) and our
// terminal.open_link command, which modules/herdr-app/link-hints.patch adds.
//
// Changes from the example:
// - Every link links() returns gets a label, files too, one per target (kind
//   and target), as in foot: a link that shows more than once has the same
//   label at each place. swl's #cd and #tab links to one folder differ in
//   their fragment, so they stay two. (A link links() gives as a file has lost
//   its fragment: #cd and #tab file:// links with an empty host would share
//   one; our swl names the host.)
// - The links are read once, when the mode starts. It ends on a resize, when
//   the focused terminal or the keyboard moves elsewhere, and when the
//   terminal ends; it doesn't follow new output.
// - Opening runs terminal.open_link on the first cell of the link's
//   bottom-most place, so it goes where Ctrl+click on that cell goes
//   (link_handlers mods such as swl-links, else the desktop), never xdg-open.
// - props.action "copy" copies the shared target instead (an OSC 8 link's URI,
//   a file's full path). Ctrl+Shift+Y opens it so through the link-hints-copy
//   mod, since keys.json's mod.open passes no props.
// - Labels show in capitals, as foot's, black on yellow; letters typed so far
//   stay on the labels that still match, dimmed. Typing takes the lowercase
//   letters and, with Shift, the capitals.
// - Esc, Ctrl+C and Ctrl+G cancel, and so do Ctrl+Shift+O and Ctrl+Shift+Y
//   while labels show (keys.json's mod:link-hints section sends "cancel");
//   t shows each link's target beside its label, and hides it again;
//   Backspace takes back a letter; any other key does nothing.
import { View, div } from "gpui-kit";
import { closeOverlay, focused, links, nextCommand, notify, panes, props, run, setTerminalHints, terminalRows, terminals, window } from "herdr";

// foot's default jump-label letters.
const LETTERS = "sadfjklewcmpgh";
// How often the mode checks whether it should end, ms.
const WATCH_MS = 200;

// As foot: every label as long as the most there are, so none is the start of another.
function labels(count) {
  let length = 1;
  while (LETTERS.length ** length < count) length++;
  return Array.from({ length: count }, (_, n) => {
    let label = "";
    for (let i = 0; i < length; i++, n = Math.floor(n / LETTERS.length)) label = LETTERS[n % LETTERS.length] + label;
    return label;
  });
}

// The terminal's size as far as mods see it: its rows (the pane's scroll
// window; null on the alternate screen) and columns (the cells of its first row).
function gridSize(terminal) {
  const pane = panes().find((p) => p.terminal === terminal && p.focused) ?? panes().find((p) => p.terminal === terminal);
  const rows = pane?.scroll?.len ?? null;
  const cells = terminalRows(terminal, 0, 1)?.rows?.[0]?.cells;
  const cols = cells ? cells.reduce((n, c) => n + (c.wide ? 2 : 1), 0) : null;
  return `${rows}x${cols}`;
}

// A label's text: setTerminalHints takes printable text only.
const printable = (text) => text.replace(/\p{Cc}/gu, "?");

export default class LinkHints extends View {
  init(_props, cx) {
    this.handle = cx.focus_handle();
    this.handle.focus();
    this.action = props().action === "copy" ? "copy" : "open";
    this.typed = "";
    this.showTargets = false;
    this.hints = []; // { label, places }: places are the links to one target; both bottom first
    this.terminal = focused()?.terminal ?? null;
    if (!this.terminal) {
      notify({ title: "No focused terminal", level: "info", timeout: 2000 });
      return this.close();
    }
    cx.spawn(async () => {
      for (;;) if ((await nextCommand()) === "cancel") this.close();
    });
    cx.spawn(async (cx) => {
      let found;
      try {
        found = await links(this.terminal);
      } catch (e) {
        notify({ title: "Could not read links", body: String(e), level: "error" });
        return this.close();
      }
      if (!found.length) {
        notify({ title: "No links on screen", level: "info", timeout: 2000 });
        return this.close();
      }
      // Bottom first: the newest output gets the first labels. One label per
      // target, ordered by the target's bottom-most place.
      const byTarget = new Map();
      for (const link of [...found].reverse()) {
        const key = `${link.kind} ${link.target}`;
        if (byTarget.has(key)) byTarget.get(key).push(link);
        else byTarget.set(key, [link]);
      }
      const names = labels(byTarget.size);
      this.hints = [...byTarget.values()].map((places, i) => ({ label: names[i], places }));
      this.size = gridSize(this.terminal);
      this.draw();
      cx.timer.every(WATCH_MS, () => this.watch());
    });
  }

  close() {
    if (this.closed) return;
    this.closed = true;
    closeOverlay(props().overlay);
  }

  // Ends the mode when what the labels were put on changes.
  watch() {
    if (this.closed) return;
    // Focus counts once seen: the popup takes the keyboard a moment after it
    // opens, and a window manager may never mark the window active.
    const keyboard = this.handle.is_focused();
    const active = window()?.active === true;
    if (keyboard) this.hadKeyboard = true;
    if (active) this.wasActive = true;
    const terminal = terminals().find((t) => t.address === this.terminal);
    if ((this.hadKeyboard && !keyboard)
      || (this.wasActive && !active)
      || focused()?.terminal !== this.terminal
      || terminal?.state !== "live"
      || gridSize(this.terminal) !== this.size) this.close();
  }

  draw() {
    // Left to right, so with targets shown each label's start stays on top of
    // the text of the one before it on its row.
    const hints = this.hints
      .filter(({ label }) => label.startsWith(this.typed))
      .flatMap(({ label, places }) => places.map((link) => ({
        row: link.spans[0].row,
        col: link.spans[0].col,
        text: this.showTargets ? `${label.toUpperCase()} ${printable(link.target)}` : label.toUpperCase(),
        typed: this.typed.length,
      })))
      .sort((a, b) => a.row - b.row || a.col - b.col);
    setTerminalHints(this.terminal, hints).catch(() => {});
  }

  act({ places: [link] }, cx) {
    if (this.action === "copy") {
      cx.write_to_clipboard(link.target);
      notify({ title: "Copied", body: link.target, level: "info", timeout: 2000 });
    } else {
      const { row, col } = link.spans[0];
      run("terminal.open_link", { terminal: this.terminal, row, col });
    }
    this.close();
  }

  key(e, cx) {
    cx.stop_propagation();
    const m = e.modifiers;
    if (e.key === "escape") return this.close();
    if (m.control && !m.alt && !m.shift && !m.platform && (e.key === "c" || e.key === "g")) return this.close();
    if (m.control || m.alt || m.platform || !this.hints.length) return;
    // Shift+s types s as s does.
    const key = e.key.toLowerCase();
    if (key === "backspace") {
      this.typed = this.typed.slice(0, -1);
      return this.draw();
    }
    if (key === "t") {
      this.showTargets = !this.showTargets;
      return this.draw();
    }
    if (key.length !== 1 || !LETTERS.includes(key)) return;
    const typed = this.typed + key;
    const matching = this.hints.filter(({ label }) => label.startsWith(typed));
    if (!matching.length) return;
    const hit = matching.find(({ label }) => label === typed);
    if (hit) return this.act(hit, cx);
    this.typed = typed;
    this.draw();
  }

  render() {
    return div().id("link-hints").size_full().track_focus(this.handle).on_key_down((e, cx) => this.key(e, cx));
  }
}
