// Headless behaviour test of pi-with-extensions' pi-tui patches (SL-245): soft-wrapped rows rejoin in fullscreen
// selection copy, double-click follows a word across wrapped rows, every http(s) URL is an OSC 8 link on each
// row it wraps over, and a link opens on Ctrl+click only. Every existing absolute or ~/ path is an OSC 8 file: link
// the same way (SL-417). In fullscreen, a `[copy]` button on each code block's opening fence row copies the block's
// code on a plain click (SL-323, SL-328).
// Usage: node pi-tui-patches-test.mjs <patched pi-tui dist> <unpatched pi-tui dist>
import assert from "node:assert/strict";
import path from "node:path";

const [patchedDir, upstreamDir] = process.argv.slice(2).map((dir) => path.resolve(dir));
const tui = await import(path.join(patchedDir, "index.js"));
const upstream = await import(path.join(upstreamDir, "index.js"));
const utils = await import(path.join(patchedDir, "utils.js"));
const { Markdown, MouseRegion, Text, TuiAltScreen, ProcessTerminal, getOsc8LinkAtColumn, stripTerminalSequences } = tui;

/** Hyperlinks capability on or off, in both copies of pi-tui. */
function setHyperlinks(hyperlinks) {
    for (const module of [tui, upstream])
        module.setCapabilities({ images: null, trueColor: true, hyperlinks });
}

// Path links see a made-up machine: its hostname, home directory and the paths that exist on it.
const existingPaths = new Set(["/home/u", "/home/u/proj", "/home/u/proj/a.rs", "/etc/hosts", "/srv/b.txt:5",
    "/home/u/proj/a-very-long-directory-name-that-wraps/and-a-file-with-a-long-name.nix"]);
const existsCalls = [];
const pathLinkEnvironment = {
    hostname: "testhost",
    home: "/home/u",
    exists: (path) => { existsCalls.push(path); return existingPaths.has(path); },
};
utils.setPathLinkEnvironment(pathLinkEnvironment);

const OSC8_REGEX = /\x1b\]8;[^;\x07\x1b]*;[^\x07\x1b]*(?:\x07|\x1b\\)/g;
const stripOsc8 = (line) => line.replace(OSC8_REGEX, "");

const color = (code) => (text) => `\x1b[${code}m${text}\x1b[39m`;
const theme = {
    heading: color(35), link: color(34), linkUrl: color(36), code: color(33), codeBlock: (t) => t,
    codeBlockBorder: color(90), quote: (t) => t, quoteBorder: color(90), hr: color(90), listBullet: color(36),
    bold: (t) => `\x1b[1m${t}\x1b[22m`, italic: (t) => `\x1b[3m${t}\x1b[23m`, strikethrough: (t) => t,
    underline: (t) => `\x1b[4m${t}\x1b[24m`,
    // Fake syntax highlighting: colour identifiers, so rows carry SGR codes like real highlighted code, and URLs in
    // code are split by them.
    highlightCode: (code) => code.split("\n").map((line) => line.replace(/[A-Za-z_]+/g, (w) => `\x1b[33m${w}\x1b[39m`)),
    codeBlockIndent: "",
};

const longCode = "    indented_call(argument_alpha, argument_beta,    argument_gamma) + more_words_to_wrap_here";
// Longer than a row and without spaces: wrapped by breaking the word, with nothing dropped.
const longToken = "  path=/nix/store/" + "abcdefghij".repeat(7) + "/bin/pi";
const prose = "A paragraph of prose that is long enough to wrap over several rows of the narrow screen.";
const codeUrl = "https://example.com/a/long/path/to/page?query=value&other=x%20y#section-2";
const spanUrl = "https://example.org/docs/reference/configuration/settings?lang=en&version=2";
const blockUrl = "https://git.example.net/owner/repository/-/merge_requests/100?tab=diffs";
const markdownText = [
    "```js",
    "line one",
    longCode,
    longToken,
    "short",
    "```",
    "",
    prose,
    "",
    "| col a | col b |",
    "|---|---|",
    "| a long cell that wraps | another long cell that wraps |",
    "",
    `See \`${spanUrl}\` for details.`,
    "",
    "```sh",
    `curl -fsSL ${blockUrl}`,
    "```",
].join("\n");

const WIDTH = 30;
const HEIGHT = 80;

// 1. Rendering: the patched rows, markers and added OSC 8 links stripped, equal the upstream rows byte for byte.
for (const hyperlinks of [false, true]) {
    setHyperlinks(hyperlinks);
    for (const paddingX of [0, 1]) {
        const patchedLines = new Markdown(markdownText, paddingX, 0, theme).render(WIDTH);
        const upstreamLines = new upstream.Markdown(markdownText, paddingX, 0, theme).render(WIDTH);
        const strip = (line) => (hyperlinks ? stripOsc8(line) : line);
        assert.deepEqual(patchedLines.map((line) => strip(utils.stripSoftWrapMarkers(line))), upstreamLines.map(strip),
            `render hyperlinks=${hyperlinks} paddingX=${paddingX}`);
        if (!hyperlinks)
            assert.ok(patchedLines.every((line) => !line.includes("\x1b]8;")), "no links without the capability");
        assert.ok(patchedLines.some((line) => line.includes("\x1b_pi:w")), "some row carries a marker");
        // Table cells wrap inside a row: no markers on table rows.
        for (const line of patchedLines.filter((l) => l.includes("│")))
            assert.ok(!line.includes("\x1b_pi:w"), `table row has no marker: ${JSON.stringify(line)}`);
    }
}
console.log("ok render: patched rows minus markers and added links equal upstream rows; table rows unmarked");

// 2. ProcessTerminal.write strips the markers before they reach stdout.
{
    const written = [];
    const originalWrite = process.stdout.write;
    process.stdout.write = (chunk) => { written.push(String(chunk)); return true; };
    try {
        new ProcessTerminal().write("a\x1b_pi:w%20\x07b\x1b_pi:w\x07c\x1b_pi:c\x07");
        new ProcessTerminal().write("```js   \x1b_pi:copy;bGluZQo=\x07\x1b[33m[copy]\x1b[39m\x1b_pi:copy;\x07!");
    }
    finally {
        process.stdout.write = originalWrite;
    }
    assert.deepEqual(written, ["abc\x1b_pi:c\x07", "```js   \x1b[33m[copy]\x1b[39m!"]);
}
console.log("ok terminal: ProcessTerminal.write strips soft-wrap and copy-label markers only");

// 3. URL detection.
setHyperlinks(true);
{
    const link = (url, text = url) => `\x1b]8;;${url}\x1b\\${text}\x1b]8;;\x1b\\`;
    const cases = [
        ["see https://example.com/foo.", `see ${link("https://example.com/foo")}.`],
        ["a https://example.com/x, b https://example.com/y; c", `a ${link("https://example.com/x")}, b ${link("https://example.com/y")}; c`],
        ["http://example.com:8080/a?b=c&d=e!", `${link("http://example.com:8080/a?b=c&d=e")}!`],
        ["is it https://example.com/?", `is it ${link("https://example.com/")}?`],
        ["(https://en.wikipedia.org/wiki/Swan_(disambiguation))", `(${link("https://en.wikipedia.org/wiki/Swan_(disambiguation)")})`],
        ["[https://example.com/a]", `[${link("https://example.com/a")}]`],
        ["'https://example.com/q'", `'${link("https://example.com/q")}'`],
        ["\"https://example.com/q\"", `"${link("https://example.com/q")}"`],
        ["<https://example.com/q>", `<${link("https://example.com/q")}>`],
        ["https://example.com/a:", `${link("https://example.com/a")}:`],
        ["https://example.com/ünïcode", `${link("https://example.com/%C3%BCn%C3%AFcode", "https://example.com/ünïcode")}`],
        ["HTTPS://EXAMPLE.COM/", link("HTTPS://EXAMPLE.COM/")],
        ["git+https://example.com/r.git", `git+${link("https://example.com/r.git")}`],
    ];
    for (const [input, expected] of cases)
        assert.equal(utils.linkifyPlainUrls(input), expected, `linkify ${JSON.stringify(input)}`);
    // Not linked: other schemes, bare domains, e-mail addresses, a scheme glued to a word, a scheme alone.
    for (const input of ["file:///etc/hosts", "ftp://example.com/x", "example.com/path", "www.example.com",
        "user@example.com", "mailto:user@example.com", "xhttps://example.com", "https:// nothing", "https://"])
        assert.equal(utils.linkifyPlainUrls(input), input, `not linked: ${input}`);
    // A URL split by SGR codes links whole, codes in place.
    assert.equal(utils.linkifyPlainUrls("\x1b[32mhttps://exa\x1b[1mmple.com/p\x1b[0m done"),
        `\x1b[32m${link("https://example.com/p", "https://exa\x1b[1mmple.com/p")}\x1b[0m done`);
    // Text already inside an OSC 8 link stays as it is, whichever terminator it uses; linking twice changes nothing.
    for (const linked of [link("https://example.com/target", "https://example.com/shown"),
        "\x1b]8;;https://example.com/t\x07https://example.com/shown\x1b]8;;\x07"]) {
        const text = `${linked} and https://example.com/other`;
        const once = utils.linkifyPlainUrls(text);
        assert.equal(once, `${linked} and ${link("https://example.com/other")}`);
        assert.equal(utils.linkifyPlainUrls(once), once);
    }
    setHyperlinks(false);
    assert.equal(utils.linkifyPlainUrls("see https://example.com/"), "see https://example.com/");
    setHyperlinks(true);
}
console.log("ok linkify: http(s) only, trailing punctuation and unbalanced brackets dropped, SGR-split, idempotent");

// 3b. Path detection: existing absolute and ~/ paths link to file://<hostname><absolute path>, shown as printed.
{
    const link = (url, text) => `\x1b]8;;${url}\x1b\\${text}\x1b]8;;\x1b\\`;
    const linkify = (text) => utils.linkifyPlainPaths(utils.linkifyPlainUrls(text));
    const cases = [
        ["/home/u/proj/a.rs", link("file://testhost/home/u/proj/a.rs", "/home/u/proj/a.rs")],
        ["see ~/proj/a.rs now", `see ${link("file://testhost/home/u/proj/a.rs", "~/proj/a.rs")} now`],
        // A :line or :line:column suffix stays in the link and the target, percent-encoded.
        ["at /home/u/proj/a.rs:12:5.", `at ${link("file://testhost/home/u/proj/a.rs%3A12%3A5", "/home/u/proj/a.rs:12:5")}.`],
        ["~/proj/a.rs:7", link("file://testhost/home/u/proj/a.rs%3A7", "~/proj/a.rs:7")],
        // A file whose name ends in :N links as itself.
        ["/srv/b.txt:5", link("file://testhost/srv/b.txt%3A5", "/srv/b.txt:5")],
        // Directories, with or without a trailing slash, link without one; ~/ alone is not a path.
        ["cd /home/u/proj/ or ~/proj", `cd ${link("file://testhost/home/u/proj", "/home/u/proj/")} or ${link("file://testhost/home/u/proj", "~/proj")}`],
        ["'/etc/hosts', (/etc/hosts) [/etc/hosts] \"/etc/hosts\" `/etc/hosts` x=/etc/hosts {/etc/hosts}",
            ["'%',", "(%)", "[%]", "\"%\"", "`%`", "x=%", "{%}"].map((p) => p.replace("%", link("file://testhost/etc/hosts", "/etc/hosts"))).join(" ")],
        // A path inside a URL is part of the URL's link.
        ["https://example.com/etc/hosts", link("https://example.com/etc/hosts", "https://example.com/etc/hosts")],
    ];
    for (const [input, expected] of cases)
        assert.equal(linkify(input), expected, `linkify path ${JSON.stringify(input)}`);
    // Bytes outside A-Za-z0-9-._~/ are percent-encoded.
    existingPaths.add("/srv/ünï");
    assert.equal(linkify("/srv/ünï"), link("file://testhost/srv/%C3%BCn%C3%AF", "/srv/ünï"));
    existingPaths.add("/srv/#1%,a+b=c@d!$&()");
    assert.equal(linkify("/srv/#1%,a+b=c@d!$&()"), link("file://testhost/srv/%231%25%2Ca%2Bb%3Dc%40d%21%24%26%28%29", "/srv/#1%,a+b=c@d!$&()"));
    // Not linked: missing paths (with or without a suffix), / alone, ~ and ~/ alone, relative paths and paths glued to
    // a word, ~user, other machines' paths (host:/path), file: URLs, comments.
    for (const input of ["/home/u/missing.rs", "/home/u/missing.rs:3", "/home/u/proj/a.rs:x", "/", "/ and /.", "~", "~/",
        "proj/a.rs", "u/proj/a.rs", "x/home/u/proj/a.rs", "~u/proj", "furfur:/etc/hosts", "file:///etc/hosts", "// etc/hosts",
        "//etc/hosts", "a.b/etc/hosts"])
        assert.equal(linkify(input), input, `path not linked: ${input}`);
    // A path split by SGR codes links whole, codes in place.
    assert.equal(utils.linkifyPlainPaths("\x1b[33m/home/u/\x1b[1mproj\x1b[0m/a.rs"),
        "\x1b[33m" + link("file://testhost/home/u/proj/a.rs", "/home/u/\x1b[1mproj\x1b[0m/a.rs"));
    // Text already inside an OSC 8 link stays as it is; linking twice changes nothing.
    const explicit = link("file:///elsewhere", "/etc/hosts");
    const once = utils.linkifyPlainPaths(`${explicit} and /etc/hosts`);
    assert.equal(once, `${explicit} and ${link("file://testhost/etc/hosts", "/etc/hosts")}`);
    assert.equal(utils.linkifyPlainPaths(once), once);
    // Without a usable home directory, ~/ paths do not link.
    utils.setPathLinkEnvironment({ home: "" });
    assert.equal(linkify("~/proj"), "~/proj");
    // Hostnames are percent-encoded too.
    utils.setPathLinkEnvironment({ ...pathLinkEnvironment, hostname: "zw/ünï" });
    assert.equal(linkify("/etc/hosts"), link("file://zw%2F%C3%BCn%C3%AF/etc/hosts", "/etc/hosts"));
    utils.setPathLinkEnvironment(pathLinkEnvironment);
    setHyperlinks(false);
    assert.equal(linkify("see /etc/hosts"), "see /etc/hosts");
    setHyperlinks(true);
    // Answers are cached: rendering the same paths again checks nothing; a failing check is a missing path.
    existsCalls.length = 0;
    const text = "/etc/hosts /home/u/proj/a.rs:3 /nope";
    const first = linkify(text);
    assert.deepEqual(existsCalls, ["/etc/hosts", "/home/u/proj/a.rs:3", "/home/u/proj/a.rs", "/nope"]);
    assert.equal(linkify(text), first);
    assert.equal(existsCalls.length, 4, "cached answers reused");
    utils.setPathLinkEnvironment({ exists: () => { throw new Error("EACCES"); } });
    assert.equal(linkify("/etc/hosts"), "/etc/hosts");
    utils.setPathLinkEnvironment(pathLinkEnvironment);
}
console.log("ok path links: existing absolute and ~/ paths, :line:column kept, percent-encoded, cached checks");

// 4. OSC 8 on every row of a wrapped URL: the link under each of its columns is the whole URL.
/** The columns of a row under a link to url. */
function linkedColumns(row, url) {
    const columns = [];
    for (let column = 0; column < tui.visibleWidth(row); column++) {
        if (getOsc8LinkAtColumn(row, column) === url)
            columns.push(column);
    }
    return columns;
}
/** The visible text under links to url, across rows, in order. */
function linkedText(rows, url) {
    return rows.map((row) => {
        const plain = stripTerminalSequences(row);
        return linkedColumns(row, url).map((column) => plain[column]).join("");
    }).join("");
}
function assertLinkedOnEveryRow(rows, url, label, shown = url) {
    const urlRows = rows.filter((row) => linkedColumns(row, url).length > 0);
    assert.ok(urlRows.length >= 2, `${label}: the URL wraps over several rows`);
    assert.equal(linkedText(rows, url), shown, `${label}: linked text across rows`);
}
for (const paddingX of [0, 1]) {
    const rows = new Markdown(markdownText, paddingX, 0, theme).render(WIDTH);
    assertLinkedOnEveryRow(rows, spanUrl, `inline code paddingX=${paddingX}`);
    assertLinkedOnEveryRow(rows, blockUrl, `fenced block paddingX=${paddingX}`);
    // Without highlighting the block takes the codeBlock path.
    const plainRows = new Markdown(markdownText, paddingX, 0, { ...theme, highlightCode: undefined }).render(WIDTH);
    assertLinkedOnEveryRow(plainRows, blockUrl, `fenced block without highlighting paddingX=${paddingX}`);
}
{
    // Tool output is a Text component; bash output may colour the URL in parts.
    const output = `fetching \x1b[36mhttps://downloads.example.com/releases/\x1b[1mv1.2.3\x1b[22m/archive.tar.gz\x1b[39m ok\nnext line`;
    const rows = new Text(output, 1, 0).render(WIDTH);
    const url = "https://downloads.example.com/releases/v1.2.3/archive.tar.gz";
    assertLinkedOnEveryRow(rows, url, "Text");
    assert.equal(stripTerminalSequences(rows.at(-1)).trim(), "next line");
    // A Markdown link keeps its single link; no link is nested in it.
    const linkRows = new Markdown(`Read [the docs](${spanUrl}) or ${codeUrl} now.`, 0, 0, theme).render(WIDTH);
    assert.equal(linkedText(linkRows, spanUrl), "the docs");
    assert.equal(linkedText(linkRows, codeUrl), codeUrl);
    assert.ok(linkRows.every((row) => (row.match(OSC8_REGEX) ?? []).filter((code) => !code.startsWith("\x1b]8;;\x1b")).length <= 2));
}
console.log("ok OSC 8: every row of a wrapped URL links the whole URL in inline code, fenced blocks and Text");

// 4b. The same for paths: every row of a wrapped path links the whole target, in prose, code spans, fenced blocks and
// Text; with the links stripped, the rows are upstream's.
const longHomePath = "~/proj/a-very-long-directory-name-that-wraps/and-a-file-with-a-long-name.nix:12";
const longHomeTarget = "file://testhost/home/u/proj/a-very-long-directory-name-that-wraps/and-a-file-with-a-long-name.nix%3A12";
const longAbsolutePath = "/home/u/proj/a-very-long-directory-name-that-wraps/and-a-file-with-a-long-name.nix:3:9";
const longAbsoluteTarget = "file://testhost/home/u/proj/a-very-long-directory-name-that-wraps/and-a-file-with-a-long-name.nix%3A3%3A9";
const pathMarkdown = [
    `Edited ${longHomePath} as asked.`,
    "",
    `See \`${longAbsolutePath}\` and the directory ~/proj/ too.`,
    "",
    "```sh",
    `nvim ${longAbsolutePath}`,
    "```",
].join("\n");
for (const paddingX of [0, 1]) {
    const rows = new Markdown(pathMarkdown, paddingX, 0, theme).render(WIDTH);
    const upstreamRows = new upstream.Markdown(pathMarkdown, paddingX, 0, theme).render(WIDTH);
    assert.deepEqual(rows.map((row) => stripOsc8(utils.stripSoftWrapMarkers(row))), upstreamRows, `path render paddingX=${paddingX}`);
    assertLinkedOnEveryRow(rows, longHomeTarget, `prose path paddingX=${paddingX}`, longHomePath);
    // The code span and the fenced block both show the absolute path: each links it whole on every row.
    const absoluteRows = rows.filter((row) => linkedColumns(row, longAbsoluteTarget).length > 0);
    assert.ok(absoluteRows.length >= 4, `absolute path wraps in the code span and the block paddingX=${paddingX}`);
    assert.equal(linkedText(rows, longAbsoluteTarget), longAbsolutePath + longAbsolutePath, `code span and block paddingX=${paddingX}`);
    assert.equal(linkedText(rows, "file://testhost/home/u/proj"), "~/proj/");
}
{
    const output = `wrote \x1b[32m${longAbsolutePath.slice(0, 20)}\x1b[1m${longAbsolutePath.slice(20)}\x1b[0m\nmissing /home/u/proj/no-such-file-anywhere.txt`;
    const rows = new Text(output, 1, 0).render(WIDTH);
    assertLinkedOnEveryRow(rows, longAbsoluteTarget, "Text path", longAbsolutePath);
    assert.ok(rows.every((row) => (row.match(OSC8_REGEX) ?? []).every((code) => code === "\x1b]8;;\x1b\\" || code.includes(longAbsoluteTarget))),
        "the missing path is not linked");
}
console.log("ok OSC 8: every row of a wrapped path links its file: target in prose, code spans, fenced blocks and Text");

// 5. Selection copy, double-click and link clicks through TuiAltScreen, driven by SGR mouse input.
class FakeTerminal {
    writes = [];
    constructor(rows = HEIGHT) { this.rowCount = rows; }
    start(onInput, onResize) { this.onInput = onInput; this.onResize = onResize; }
    stop() {}
    async drainInput() {}
    write(data) { this.writes.push(data); }
    get columns() { return WIDTH; }
    get rows() { return this.rowCount; }
    get kittyProtocolActive() { return false; }
    moveBy() {} hideCursor() {} showCursor() {} clearLine() {} clearFromCursor() {} clearScreen() {}
    setTitle() {} setProgress() {} setProgramStatus() {}
}

const tick = () => new Promise((resolve) => setTimeout(resolve, 30));

async function makeScreen(paddingX, { component = new Markdown(markdownText, paddingX, 0, theme), height = HEIGHT, mouse } = {}) {
    const terminal = new FakeTerminal(height);
    const copies = [];
    const opened = [];
    const flashes = [];
    const screen = new TuiAltScreen(terminal, false, undefined, {
        copySelection: async (text) => { copies.push(text); return true; },
        openUrl: (url) => { opened.push(url); },
        mouse,
    });
    const flash = screen.flash.bind(screen);
    screen.flash = (message, durationMs) => { flashes.push(message); flash(message, durationMs); };
    screen.addChild(component);
    screen.start();
    await tick();
    const rows = screen.getScreenLines().map(stripTerminalSequences);
    return { screen, terminal, copies, opened, flashes, rows };
}

function rowOf(rows, needle) {
    const row = rows.findIndex((r) => r.includes(needle));
    assert.ok(row !== -1, `row with ${needle}`);
    return row;
}

const press = (env, x, y) => env.terminal.onInput(`\x1b[<0;${x + 1};${y + 1}M`);
const release = (env, x, y) => env.terminal.onInput(`\x1b[<0;${x + 1};${y + 1}m`);

async function drag(env, from, to) {
    press(env, from.x, from.y);
    env.terminal.onInput(`\x1b[<32;${to.x + 1};${to.y + 1}M`);
    release(env, to.x, to.y);
    await tick();
    await tick();
    return env.copies.at(-1);
}

/** SGR mouse button bit for the Ctrl modifier. */
const CTRL = 16;

/** One click, with modifier bits, that does not count towards a double-click; returns what it copied, if anything. */
async function click(env, x, y, modifiers = 0) {
    env.screen.lastClick = undefined;
    const before = env.copies.length;
    env.terminal.onInput(`\x1b[<${modifiers};${x + 1};${y + 1}M`);
    env.terminal.onInput(`\x1b[<${modifiers};${x + 1};${y + 1}m`);
    await tick();
    await tick();
    return env.copies.length > before ? env.copies.at(-1) : undefined;
}

async function multiClick(env, x, y, count) {
    const before = env.copies.length;
    for (let i = 0; i < count; i++) {
        press(env, x, y);
        release(env, x, y);
    }
    await tick();
    await tick();
    env.screen.clearTextSelection();
    return env.copies.length > before ? env.copies.at(-1) : undefined;
}

for (const paddingX of [0, 1]) {
    const env = await makeScreen(paddingX);
    const { rows } = env;
    const firstCode = rowOf(rows, "line one");
    const lastCode = rowOf(rows, "short");
    // A drag from column 0 selects the left margin of a row that starts a line, as upstream does;
    // continuation rows are copied from their marker on, so their margin is left out.
    const margin = " ".repeat(paddingX);
    const wholeBlock = [margin + "line one", longCode, longToken, margin + "short"].join("\n");
    // previousScreen path (selection outside a scroll view), before any "Copied!" flash covers rows.
    env.screen.selectionAnchor = { row: firstCode, col: 0 };
    env.screen.selectionFocus = { row: lastCode, col: WIDTH - 1 };
    assert.equal(env.screen.getActiveSelectionText(), wholeBlock, "previousScreen path");
    env.screen.clearTextSelection();
    console.log(`ok previousScreen selection (paddingX ${paddingX})`);

    // Whole code block: one source line per logical line, real newlines kept, leading whitespace kept.
    let copied = await drag(env, { x: 0, y: firstCode }, { x: WIDTH - 1, y: lastCode });
    assert.equal(copied, wholeBlock, `whole block paddingX=${paddingX}`);
    console.log(`ok copy whole block (paddingX ${paddingX}): ${JSON.stringify(copied)}`);

    // Only the wrapped line: from its first row to the end of its last row.
    // Upstream wraps the 4-space indent onto a row of its own, which renders empty.
    const longFirst = firstCode + 1;
    const callRow = rowOf(rows, "indented_call");
    // The row before "path=" is the empty row that the leading spaces of longToken wrap onto.
    const longLast = rowOf(rows, "path=") - 2;
    copied = await drag(env, { x: 0, y: longFirst }, { x: WIDTH - 1, y: longLast });
    assert.equal(copied, longCode, `long line paddingX=${paddingX}`);

    // Partial: start inside the first row, end inside a later row.
    const startCol = rows[callRow].indexOf("indented");
    const midRow = callRow + 1;
    const endCol = paddingX + 5;
    copied = await drag(env, { x: startCol, y: callRow }, { x: endCol, y: midRow });
    const rowText = rows[midRow].slice(paddingX).trimEnd();
    const expectedPartialEnd = longCode.indexOf(rowText) + 6;
    assert.equal(copied, longCode.slice(longCode.indexOf("indented"), expectedPartialEnd), `partial paddingX=${paddingX}`);
    console.log(`ok copy partial (paddingX ${paddingX}): ${JSON.stringify(copied)}`);

    // Partial: start inside a continuation row (it does not join to an unselected row).
    copied = await drag(env, { x: paddingX + 2, y: midRow }, { x: WIDTH - 1, y: longLast });
    assert.equal(copied, longCode.slice(longCode.indexOf(rowText) + 2), `start in continuation paddingX=${paddingX}`);
    console.log(`ok copy from mid continuation (paddingX ${paddingX}): ${JSON.stringify(copied)}`);

    // Prose wraps at spaces: the spaces dropped at the wraps come back.
    const proseFirst = rowOf(rows, "A paragraph");
    const proseLast = rowOf(rows, "screen.");
    copied = await drag(env, { x: 0, y: proseFirst }, { x: WIDTH - 1, y: proseLast });
    assert.equal(copied, margin + prose, `prose paddingX=${paddingX}`);
    console.log(`ok copy prose (paddingX ${paddingX}): ${JSON.stringify(copied)}`);

    // Table rows stay separate lines, as before the patch.
    const tableFirst = rowOf(rows, "a long");
    copied = await drag(env, { x: 0, y: tableFirst }, { x: WIDTH - 1, y: tableFirst + 1 });
    assert.equal(copied.split("\n").length, 2, `table rows stay separate: ${JSON.stringify(copied)}`);
    console.log(`ok copy table (paddingX ${paddingX}): ${JSON.stringify(copied)}`);

    // Double-click anywhere on a URL wrapped over several rows selects and copies the whole URL.
    const rawRows = env.screen.getScreenLines();
    for (const url of [spanUrl, blockUrl]) {
        const urlRows = rawRows.flatMap((row, index) => (linkedColumns(row, url).length > 0 ? [index] : []));
        assert.ok(urlRows.length >= 3, `${url} wraps over at least three rows`);
        const clicks = [
            [linkedColumns(rawRows[urlRows[0]], url)[2], urlRows[0]],
            [linkedColumns(rawRows[urlRows[1]], url)[3], urlRows[1]],
            [linkedColumns(rawRows[urlRows.at(-1)], url)[0], urlRows.at(-1)],
        ];
        for (const [x, y] of clicks) {
            copied = await multiClick(env, x, y, 2);
            assert.equal(copied, url, `double-click at ${x},${y} paddingX=${paddingX}`);
        }
        // Triple-click still selects the one row.
        copied = await multiClick(env, clicks[1][0], clicks[1][1], 3);
        assert.equal(copied, rows[urlRows[1]].trimEnd(), `triple-click selects one row paddingX=${paddingX}`);
    }
    assert.deepEqual(env.opened, [], `double- and triple-click open nothing paddingX=${paddingX}`);
    console.log(`ok double-click selects whole wrapped URLs without opening them, triple-click one row (paddingX ${paddingX})`);

    // A link opens on Ctrl+click only: a plain click on any row of a wrapped URL opens and copies nothing, a
    // Ctrl+click on any of its rows opens the whole target, and a Ctrl+click on plain text opens nothing.
    for (const url of [spanUrl, blockUrl]) {
        const urlRows = rawRows.flatMap((row, index) => (linkedColumns(row, url).length > 0 ? [index] : []));
        for (const y of urlRows) {
            const x = linkedColumns(rawRows[y], url)[0];
            assert.equal(await click(env, x, y), undefined, `plain click copies nothing at ${x},${y}`);
            assert.deepEqual(env.opened, [], `plain click opens nothing at ${x},${y} paddingX=${paddingX}`);
            assert.equal(await click(env, x, y, CTRL), undefined, `Ctrl+click copies nothing at ${x},${y}`);
            assert.deepEqual(env.opened, [url], `Ctrl+click opens the whole URL at ${x},${y} paddingX=${paddingX}`);
            env.opened.length = 0;
        }
    }
    await click(env, rows[lastCode].indexOf("short") + 1, lastCode, CTRL);
    assert.deepEqual(env.opened, [], `Ctrl+click on plain text opens nothing paddingX=${paddingX}`);
    console.log(`ok links open on Ctrl+click from every row of a wrapped URL, not on a plain click (paddingX ${paddingX})`);

    // Double-click on a word of a wrapped prose line selects that word only; on a lone row it behaves as upstream.
    const wrapRow = rowOf(rows, "wrap over");
    copied = await multiClick(env, rows[wrapRow].indexOf("wrap over"), wrapRow, 2);
    assert.equal(copied, "wrap");
    copied = await multiClick(env, rows[lastCode].indexOf("short") + 1, lastCode, 2);
    assert.equal(copied, "short");
    console.log(`ok double-click on a wrapped prose word and on an unwrapped row (paddingX ${paddingX})`);

    // No frame written to the (fake) terminal is missing anything but markers: the screen rows match upstream, once
    // the copy label on the opening fence is blanked.
    const upstreamRows = new upstream.Markdown(markdownText, paddingX, 0, theme).render(WIDTH).map(stripTerminalSequences);
    const unlabelledRows = rows.map((row) => row.replace(/(```\S*)   \[copy\]/, "$1         "));
    for (const row of upstreamRows)
        assert.ok(unlabelledRows.includes(row) || row.trim() === "", `screen shows upstream row ${JSON.stringify(row)}`);

    env.screen.stop();
}

// 6. Double-click joins words across the joiners # @ : ? = & % (and upstream's / - + \ ~ _ .).
{
    const env = await makeScreen(0);
    env.screen.children.length = 0;
    env.screen.addChild(new Text("see owner/repo#12 now\nat user@host:42?a=b&c=%20d end", 0, 0));
    env.screen.requestRender(true);
    await tick();
    const rows = env.screen.getScreenLines().map(stripTerminalSequences);
    const refRow = rowOf(rows, "owner");
    assert.equal(await multiClick(env, rows[refRow].indexOf("repo"), refRow, 2), "owner/repo#12");
    const hostRow = rowOf(rows, "user@");
    assert.equal(await multiClick(env, rows[hostRow].indexOf("a=b"), hostRow, 2), "user@host:42?a=b&c=%20d");
    env.screen.stop();
}
console.log("ok double-click joiners # @ : ? = & %");

// 6b. A Ctrl+click on any row of a wrapped path opens its file: target; a plain click opens nothing.
{
    const env = await makeScreen(0, { component: new Markdown(pathMarkdown, 0, 0, theme) });
    const rawRows = env.screen.getScreenLines();
    const pathRows = rawRows.flatMap((row, index) => (linkedColumns(row, longHomeTarget).length > 0 ? [index] : []));
    assert.ok(pathRows.length >= 2, "the path wraps on screen");
    for (const y of pathRows) {
        const x = linkedColumns(rawRows[y], longHomeTarget)[0];
        await click(env, x, y);
        assert.deepEqual(env.opened, [], `plain click on a path opens nothing at ${x},${y}`);
        await click(env, x, y, CTRL);
        assert.deepEqual(env.opened, [longHomeTarget], `Ctrl+click opens the path's target at ${x},${y}`);
        env.opened.length = 0;
    }
    env.screen.stop();
}
console.log("ok a wrapped path opens its file: target on Ctrl+click from every row");

// 7. Copy labels on code blocks (SL-323). Each block's code, as written: indentation, blank lines and tabs kept, no
// fences, no trailing newline.
const copyBlocks = [
    { fence: "```python", code: "def f():\n    return 1\n\n\n    # after two blank lines" },
    { fence: "```", code: "a plain block line that is long enough to wrap over several rows of the narrow screen" },
    { fence: "```sh", code: "echo in a list", markdown: "- item\n\n  ```sh\n  echo in a list\n  ```" },
    { fence: "```", code: "quoted", markdown: "> ```\n> quoted\n> ```" },
    { fence: "```go", code: "func f() {\n\tif x {\n\t\treturn\n\t}\n}" },
    { fence: "```text", code: "tilde fence", markdown: "~~~text\ntilde fence\n~~~" },
];
const copyMarkdown = ["Intro.", ...copyBlocks.map((block) => block.markdown ?? `${block.fence}\n${block.code}\n\`\`\``)]
    .join("\n\n") + "\n\nOutro.";
const COPY_MARKER_REGEX = /\x1b_pi:copy;[A-Za-z0-9+/]*={0,2}\x07/;
const COPY_LABEL = "[copy]";
const LABELLED_FENCE_REGEX = /```\S*   \[copy\]/;
// The label is a button (SL-328): bold in the inline-code colour, brackets included, not in the fence's style.
const COPY_LABEL_STYLED = theme.bold(theme.code(COPY_LABEL));
assert.notEqual(COPY_LABEL_STYLED, theme.codeBlockBorder(COPY_LABEL), "label style differs from the fence's");

// 7a. Rendering: labels only while shown; then only opening fence rows differ from upstream, by the [copy] label after
// the fence, styled as a button.
for (const paddingX of [0, 1]) {
    const render = (module) => new module.Markdown(copyMarkdown, paddingX, 0, theme).render(WIDTH).map(utils.stripSoftWrapMarkers);
    const upstreamRows = render(upstream);
    assert.deepEqual(render(tui), upstreamRows, `no labels while hidden paddingX=${paddingX}`);
    assert.equal(utils.setCodeCopyLabelsShown(true), true);
    const labelledRows = render(tui);
    utils.setCodeCopyLabelsShown(false);
    assert.equal(labelledRows.length, upstreamRows.length);
    const fences = [];
    labelledRows.forEach((row, index) => {
        if (row === upstreamRows[index])
            return;
        const marker = COPY_MARKER_REGEX.exec(row)?.[0];
        const unlabelled = marker === undefined ? row : row.replace(`   ${marker}${COPY_LABEL_STYLED}`, "");
        assert.notEqual(unlabelled, row, `only labels change rows: ${JSON.stringify(row)}`);
        assert.ok(!row.includes(theme.codeBlockBorder(COPY_LABEL)), "label not in the fence's style");
        assert.equal(unlabelled.trimEnd(), upstreamRows[index].trimEnd(), `label row otherwise upstream paddingX=${paddingX}`);
        assert.equal(tui.visibleWidth(row), WIDTH, "label row keeps the width");
        fences.push(stripTerminalSequences(row).trim().replace(/^[│-] /, "").trim());
    });
    assert.deepEqual(fences, copyBlocks.map((block) => `${block.fence}   ${COPY_LABEL}`), `one label per block paddingX=${paddingX}`);
}
console.log("ok copy labels: one per code block after the fence, none while hidden, other rows upstream");

/** The labels on a screen: x and y of the label's first cell, in screen order. */
function findLabels(env) {
    return env.screen.getScreenLines().map(stripTerminalSequences).flatMap((row, y) => {
        const match = LABELLED_FENCE_REGEX.exec(row);
        return match ? [{ x: match.index + match[0].length - COPY_LABEL.length, y }] : [];
    });
}
const copiedMessage = (code) => `Copied ${code.split("\n").length} line${code.includes("\n") ? "s" : ""}`;

// 7b. Clicking each label copies its own block through the selection's clipboard path and flashes the line count;
// every cell of the label, brackets included, works; cells beside it copy nothing.
for (const paddingX of [0, 1]) {
    const env = await makeScreen(paddingX, { component: new Markdown(copyMarkdown, paddingX, 0, theme) });
    const labels = findLabels(env);
    assert.equal(labels.length, copyBlocks.length, "every block shows a label on screen");
    for (const [index, { x, y }] of labels.entries()) {
        const { code } = copyBlocks[index];
        for (let cell = 0; cell < COPY_LABEL.length; cell++) {
            env.flashes.length = 0;
            assert.equal(await click(env, x + cell, y), code, `label ${index} cell ${cell} paddingX=${paddingX}`);
            assert.deepEqual(env.flashes, [copiedMessage(code)]);
        }
        for (const beside of [x - 1, x + COPY_LABEL.length, env.rows[y].indexOf("```") + 1])
            assert.equal(await click(env, beside, y), undefined, `click beside label ${index} at ${beside}`);
        // A label is not a link and a modified click is no label click.
        assert.equal(await click(env, x, y, CTRL), undefined, `Ctrl+click on label ${index}`);
        // A double-click copies the block twice, not the word.
        const before = env.copies.length;
        env.screen.lastClick = undefined;
        assert.equal(await multiClick(env, x + 1, y, 2), code, `double-click label ${index}`);
        assert.deepEqual(env.copies.slice(before), [code, code]);
    }
    assert.deepEqual(env.opened, [], "label clicks open nothing");
    // Clicks off the labels behave as before: a click on code or prose copies and flashes nothing.
    env.flashes.length = 0;
    for (const needle of ["return 1", "Intro", "quoted", "Outro"]) {
        const y = rowOf(env.rows, needle);
        assert.equal(await click(env, env.rows[y].indexOf(needle) + 1, y), undefined, `plain click on ${needle}`);
    }
    assert.deepEqual(env.flashes, [], "clicks off labels flash nothing");
    console.log(`ok copy label click copies its own block, beside or modified clicks copy nothing (paddingX ${paddingX})`);

    // A drag across a fence row selects as before and copies the row up to its label: a fenced block reads as written.
    const first = labels[0];
    const closing = env.rows.findIndex((row, index) => index > first.y && row.trim() === "```");
    let copied = await drag(env, { x: 0, y: first.y }, { x: WIDTH - 1, y: closing });
    const margin = " ".repeat(paddingX);
    assert.equal(copied, ["```python", ...copyBlocks[0].code.replaceAll("\t", "   ").split("\n"), "```"]
        .map((line) => (line === "" ? "" : margin + line)).join("\n"), `drag across a labelled block paddingX=${paddingX}`);
    // A drag that starts on the label is a selection, not a label click.
    copied = await drag(env, { x: first.x, y: first.y }, { x: WIDTH - 1, y: first.y + 1 });
    assert.equal(copied, "\n" + margin + "def f():", `drag from the label paddingX=${paddingX}`);
    // A triple-click on a fence row selects the row without its label.
    copied = await multiClick(env, env.rows[first.y].indexOf("python"), first.y, 3);
    assert.equal(copied, margin + "```python");
    console.log(`ok drag and triple-click across a fence row leave the label out (paddingX ${paddingX})`);

    // Labels only exist while the alternate screen does: the exit output and later renders have none. A throttled
    // frame is still pending when it stops, as one may be (a flash expiring, streamed output): stop() cancels its
    // timer but leaves renderRequested set, so a plain requestRender() after start() renders nothing.
    env.screen.requestRender();
    await new Promise((resolve) => process.nextTick(resolve));
    env.terminal.writes.length = 0;
    env.screen.stop();
    const exitOutput = env.terminal.writes.join("");
    assert.ok(exitOutput.includes("```python"), "exit output shows the blocks");
    assert.ok(!exitOutput.includes(COPY_LABEL) && !COPY_MARKER_REGEX.test(exitOutput), "exit output has no labels");
    assert.ok(!new Markdown(copyMarkdown, 0, 0, theme).render(WIDTH).some((row) => COPY_MARKER_REGEX.test(row)));
    // Back on the alternate screen (after Ctrl+Z or an external editor), the same components show the labels again.
    // Restart as pi does there: start(), then a forced render.
    env.screen.start();
    env.screen.requestRender(true);
    await tick();
    assert.equal(findLabels(env).length, copyBlocks.length, `labels after a restart paddingX=${paddingX}`);
    env.screen.stop();
}

// 7c. In a scroll view, after scrolling, each label copies its own block, and a component that handles clicks (as tool
// output and thinking blocks do) gets clicks off the labels but not on them.
{
    const componentClicks = [];
    const region = new MouseRegion(new Markdown(copyMarkdown, 1, 0, theme), (event) => {
        if (event.type !== "click" || event.button !== "left")
            return undefined;
        componentClicks.push(event.y);
        return { handled: true };
    });
    const env = await makeScreen(1, { component: region, height: 9 });
    env.screen.scrollToTop();
    await tick();
    const copiedByBlock = new Map();
    let scrolledLabels = 0;
    for (let step = 0; step < 40 && copiedByBlock.size < copyBlocks.length; step++) {
        for (const { x, y } of findLabels(env)) {
            const rows = env.screen.getScreenLines().map(stripTerminalSequences);
            const index = copyBlocks.findIndex((block, i) => !copiedByBlock.has(i) && rows[y].includes(`${block.fence}   ${COPY_LABEL}`)
                && rows.slice(y + 1).some((row) => row.includes(block.code.split("\n")[0].slice(0, 10))));
            if (index === -1)
                continue;
            copiedByBlock.set(index, await click(env, x, y));
            if (env.screen.viewportTop > 0)
                scrolledLabels++;
        }
        env.screen.scrollBy(2);
        await tick();
    }
    assert.deepEqual([...copiedByBlock.keys()].sort(), copyBlocks.map((_, index) => index), "every label reached");
    for (const [index, copied] of copiedByBlock)
        assert.equal(copied, copyBlocks[index].code, `scrolled label ${index}`);
    assert.ok(scrolledLabels >= copyBlocks.length - 1, "labels clicked after scrolling");
    assert.deepEqual(componentClicks, [], "label clicks reach no component");
    const rows = env.screen.getScreenLines().map(stripTerminalSequences);
    const y = rows.findIndex((row) => row.trim() !== "" && !LABELLED_FENCE_REGEX.test(row));
    assert.equal(await click(env, rows[y].search(/\S/), y), undefined);
    assert.equal(componentClicks.length, 1, "a click off the labels reaches the component");
    env.screen.stop();
}
console.log("ok scrolled labels copy their own blocks; label clicks reach no component, other clicks do");

// 7d. Without the mouse there is nothing to click, so no labels.
{
    const env = await makeScreen(0, { component: new Markdown(copyMarkdown, 0, 0, theme), mouse: false });
    assert.deepEqual(findLabels(env), []);
    env.screen.stop();
}
console.log("ok no copy labels with the mouse off");
console.log("all pi-tui patch tests passed");
process.exit(0);
