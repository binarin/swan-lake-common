{ self, inputs, ... }:
let
  packageFn =
    {
      lib,
      symlinkJoin,
      runCommand,
      makeWrapper,
      python3,
      pi,
      pi-subagents,
      pi-claude-bridge,
    }:
    let
      # Double-click selection in fullscreen mode joins words across these
      # separators; with # @ : ? = & % added, refs such as owner/repo#12,
      # user@host, file.nix:42 and URLs with a query select whole (accepted
      # cost: "Note:" and "Why?" select with their punctuation). pi is built by compiling the npm package's JS with
      # `bun build --compile` in preInstall, so patch pi-tui's JS before that.
      # --replace-fail breaks the build when an update changes the line.
      #
      # Fullscreen selection copies a soft-wrapped line as the one source line
      # it is (SL-245). wrapSingleLine starts each continuation row with a
      # zero-width APC marker, \x1b_pi:w<URI-encoded whitespace>\x07, carrying
      # the whitespace the wrap dropped; getActiveSelectionText appends such a
      # row, from the marker's column on, to the row before it instead of
      # starting a new line. Table cells wrap within a row, so they drop the
      # markers, and a row with several markers joins nothing.
      # ProcessTerminal.write strips the markers, so terminals never see them.
      # Double-click follows the markers too: getSoftWrappedWordSelection
      # joins the rows of a wrapped line before finding the word, so a wrapped
      # URL selects whole. Triple-click still selects one row.
      #
      # Every http(s) URL pi displays is an OSC 8 link to itself (SL-245), so
      # terminals and pi's own click-to-open see the whole URL on each row it
      # wraps over. wrapTextWithAnsi, which Text (tool output) and every
      # Markdown line (prose, code spans, code blocks) go through, runs
      # linkifyPlainUrls first, only with the hyperlinks capability on. It
      # matches URLs in the visible text, so SGR codes from highlighting do
      # not split them, and leaves text already inside an OSC 8 link alone;
      # the wrapper's AnsiCodeTracker reopens a link on every row.
      #
      # In fullscreen a link opens only on Ctrl+click (SL-245): the press that
      # records pressedUrl must carry Ctrl (SGR mouse button bit 16), so a
      # plain click on a link is a click on text and double-clicking a URL to
      # copy it opens nothing. The release still has to land on the same cell.
      piTuiPatches = ''
        substituteInPlace node_modules/@earendil-works/pi-tui/dist/tui-alt-screen.js \
          --replace-fail \
            'TERMINAL_WORD_SELECTION_JOINERS = new Set(["/", "-", "+", "\\", "~", "_", "."]);' \
            'TERMINAL_WORD_SELECTION_JOINERS = new Set(["/", "-", "+", "\\", "~", "_", ".", "#", "@", ":", "?", "=", "&", "%"]);'

        substituteInPlace node_modules/@earendil-works/pi-tui/dist/utils.js \
          --replace-fail \
            'function wrapSingleLine(line, width) {' \
            '/** Soft-wrap continuation marker (patched in by pi-with-extensions, SL-245). */
        const SOFT_WRAP_MARKER_PREFIX = "\x1b_pi:w";
        const SOFT_WRAP_MARKER_REGEX = /\x1b_pi:w((?:%[0-9A-F]{2})*)\x07/;
        const SOFT_WRAP_MARKER_GLOBAL_REGEX = /\x1b_pi:w(?:%[0-9A-F]{2})*\x07/g;
        export function stripSoftWrapMarkers(str) {
            return str.includes(SOFT_WRAP_MARKER_PREFIX) ? str.replace(SOFT_WRAP_MARKER_GLOBAL_REGEX, "") : str;
        }
        /** The soft-wrap marker of a row, if it has exactly one: its visible column and the whitespace the wrap dropped. */
        export function findSoftWrapMarker(row) {
            const match = SOFT_WRAP_MARKER_REGEX.exec(row);
            if (!match || row.includes(SOFT_WRAP_MARKER_PREFIX, match.index + match[0].length))
                return undefined;
            try {
                return { column: visibleWidth(row.slice(0, match.index)), dropped: decodeURIComponent(match[1]) };
            }
            catch {
                return undefined;
            }
        }
        /** Mark every row after the first as a continuation, or none when the rows do not align with the source line. */
        function markSoftWrapContinuations(line, rows) {
            const source = stripTerminalSequences(line);
            const marked = [];
            let end = 0;
            for (let index = 0; index < rows.length; index++) {
                const text = stripTerminalSequences(rows[index]);
                const start = source.indexOf(text, end);
                if (start === -1)
                    return rows;
                const dropped = source.slice(end, start);
                if (dropped.trim() !== "")
                    return rows;
                marked.push(index === 0 ? rows[index] : SOFT_WRAP_MARKER_PREFIX + encodeURIComponent(dropped) + "\x07" + rows[index]);
                end = start + text.length;
            }
            return marked;
        }
        function wrapSingleLine(line, width) {' \
          --replace-fail \
            'return wrapped.length > 0 ? wrapped.map((line) => line.trimEnd()) : [""];' \
            'return wrapped.length > 0 ? markSoftWrapContinuations(line, wrapped.map((line) => line.trimEnd())) : [""];' \
          --replace-fail \
            'import { eastAsianWidth } from "get-east-asian-width";' \
            'import { eastAsianWidth } from "get-east-asian-width";
        import { getCapabilities, hyperlink } from "./terminal-image.js";' \
          --replace-fail \
            'export function wrapTextWithAnsi(text, width) {
            if (!text) {
                return [""];
            }' \
            '/** An http(s) URL in visible text, up to whitespace or a character that cannot be part of one. */
        const PLAIN_URL_REGEX = /(?<![A-Za-z0-9])https?:\/\/[^\s<>"`\x00-\x1f\x7f]+/gi;
        const PLAIN_URL_CLOSING_BRACKETS = { ")": "(", "]": "[", "}": "{" };
        function countOccurrences(str, char) {
            return str.split(char).length - 1;
        }
        /** A matched URL without trailing punctuation or unbalanced closing brackets and quotes; balanced parentheses stay. */
        function trimPlainUrl(url) {
            const cjkPunctuation = url.search(cjkPunctuationRegex);
            if (cjkPunctuation !== -1)
                url = url.slice(0, cjkPunctuation);
            for (;;) {
                const last = url[url.length - 1];
                const opening = PLAIN_URL_CLOSING_BRACKETS[last];
                if (".,;:!?".includes(last) ||
                    (opening && countOccurrences(url, opening) < countOccurrences(url, last)) ||
                    (last === "\x27" && countOccurrences(url, last) % 2 === 1))
                    url = url.slice(0, -1);
                else
                    return url;
            }
        }
        /**
         * Make every http(s) URL in text an OSC 8 hyperlink to itself when the terminal shows hyperlinks (patched in by
         * pi-with-extensions, SL-245). URLs are found in the visible text, so a URL split by SGR codes still links whole;
         * text already inside an OSC 8 link stays as it is.
         */
        export function linkifyPlainUrls(text) {
            if (!text.includes("://") || !getCapabilities().hyperlinks)
                return text;
            let visible = "";
            const rawIndices = [];
            let insideLink = false;
            for (let i = 0; i < text.length;) {
                const ansi = extractAnsiCode(text, i);
                if (ansi) {
                    const link = parseOsc8Hyperlink(ansi.code);
                    if (link !== undefined)
                        insideLink = link !== null;
                    i += ansi.length;
                    continue;
                }
                // Text inside a link becomes spaces, which no URL match crosses.
                visible += insideLink ? " " : text[i];
                rawIndices.push(i);
                i++;
            }
            let result = "";
            let copied = 0;
            for (const match of visible.matchAll(PLAIN_URL_REGEX)) {
                const url = trimPlainUrl(match[0]);
                if (!/^https?:\/\/[^/]/i.test(url))
                    continue;
                let target;
                try {
                    target = url.replace(/[^\x21-\x7e]+/g, encodeURI);
                }
                catch {
                    continue;
                }
                const start = rawIndices[match.index];
                const end = rawIndices[match.index + url.length - 1] + 1;
                result += text.slice(copied, start) + hyperlink(text.slice(start, end), target);
                copied = end;
            }
            return copied === 0 ? text : result + text.slice(copied);
        }
        export function wrapTextWithAnsi(text, width) {
            if (!text) {
                return [""];
            }
            text = linkifyPlainUrls(text);'

        substituteInPlace node_modules/@earendil-works/pi-tui/dist/components/markdown.js \
          --replace-fail \
            'import { applyBackgroundToLine, cjkPunctuationRegex, flattenLines, visibleWidth, wrapTextWithAnsi } from "../utils.js";' \
            'import { applyBackgroundToLine, cjkPunctuationRegex, flattenLines, stripSoftWrapMarkers, visibleWidth, wrapTextWithAnsi } from "../utils.js";' \
          --replace-fail \
            'const lines = wrapTextWithAnsi(text, Math.max(1, maxWidth));' \
            'const lines = wrapTextWithAnsi(text, Math.max(1, maxWidth)).map(stripSoftWrapMarkers);'

        substituteInPlace node_modules/@earendil-works/pi-tui/dist/tui-alt-screen.js \
          --replace-fail \
            'import { extractAnsiCode, getGraphemeCellRange, getOsc8LinkAtColumn, getWordSegmenter, sliceByColumn, stripTerminalSequences, truncateToWidth, visibleWidth, } from "./utils.js";' \
            'import { extractAnsiCode, findSoftWrapMarker, getGraphemeCellRange, getOsc8LinkAtColumn, getWordSegmenter, sliceByColumn, stripTerminalSequences, truncateToWidth, visibleWidth, } from "./utils.js";' \
          --replace-fail \
            'const columns = this.getSelectionColumns(line, row, selection);
                    lines.push(stripTerminalSequences(sliceByColumn(line, columns.start, Math.max(0, columns.end - columns.start), true)).trimEnd());' \
            'const softWrap = row > selection.start.row ? findSoftWrapMarker(line) : undefined;
                    const columns = this.getSelectionColumns(line, row, selection, softWrap?.column ?? 0);
                    const text = stripTerminalSequences(sliceByColumn(line, columns.start, Math.max(0, columns.end - columns.start), true)).trimEnd();
                    if (softWrap)
                        lines[lines.length - 1] += softWrap.dropped + text;
                    else
                        lines.push(text);' \
          --replace-fail \
            'const wordSegmenter = getWordSegmenter();' \
            'const wordSegmenter = getWordSegmenter();
        /** The cells [start, end) of the word at a column of a line, joined across TERMINAL_WORD_SELECTION_JOINERS as in getWordSelection. */
        function getJoinedWordRange(line, column) {
            const segments = [];
            let start = 0;
            for (const segment of wordSegmenter.segment(line)) {
                const end = start + visibleWidth(segment.segment);
                const joiner = TERMINAL_WORD_SELECTION_JOINERS.has(segment.segment);
                segments.push({ start, end, selectable: segment.isWordLike === true || joiner, joiner });
                start = end;
            }
            const clickedSegmentIndex = segments.findIndex((segment) => column >= segment.start && column < segment.end);
            if (clickedSegmentIndex < 0)
                return undefined;
            const canJoin = (left, right) => left.selectable && right.selectable && (left.joiner || right.joiner);
            let first = clickedSegmentIndex;
            while (first > 0 && canJoin(segments[first - 1], segments[first]))
                first--;
            let last = clickedSegmentIndex;
            while (last < segments.length - 1 && canJoin(segments[last], segments[last + 1]))
                last++;
            return { start: segments[first].start, end: segments[last].end };
        }' \
          --replace-fail \
            ': getOsc8LinkAtColumn(this.previousScreen[' \
            ': (event.button & 16) === 0 ? undefined : getOsc8LinkAtColumn(this.previousScreen[' \
          --replace-fail \
            'getWordSelection(point) {
                const line = stripTerminalSequences(this.getSelectionSourceLine(point));' \
            '/** The word at a point on a soft-wrapped line, followed into every row of that line, or undefined when the point is not on the text of such a row. */
            getSoftWrappedWordSelection(point) {
                const rowAt = (row) => this.getSelectionSourceLine({ ...point, row });
                let firstRow = point.row;
                while (findSoftWrapMarker(rowAt(firstRow)))
                    firstRow--;
                let lastRow = point.row;
                while (findSoftWrapMarker(rowAt(lastRow + 1)))
                    lastRow++;
                if (firstRow === lastRow)
                    return undefined;
                // The rows joined back into the source line; each piece records where a row sits in it, in cells.
                const pieces = [];
                let text = "";
                let offset = 0;
                for (let row = firstRow; row <= lastRow; row++) {
                    const line = rowAt(row);
                    const softWrap = row > firstRow ? findSoftWrapMarker(line) : undefined;
                    const column = softWrap?.column ?? 0;
                    const rowText = stripTerminalSequences(sliceByColumn(line, column, Math.max(0, visibleWidth(line) - column), true)).trimEnd();
                    const dropped = softWrap?.dropped ?? "";
                    offset += visibleWidth(dropped);
                    const width = visibleWidth(rowText);
                    pieces.push({ row, column, offset, width });
                    text += dropped + rowText;
                    offset += width;
                }
                const clicked = pieces[point.row - firstRow];
                if (point.col < clicked.column || point.col >= clicked.column + clicked.width)
                    return undefined;
                const word = getJoinedWordRange(text, clicked.offset + point.col - clicked.column);
                if (!word)
                    return undefined;
                const start = pieces.find((piece) => word.start < piece.offset + piece.width) ?? pieces[pieces.length - 1];
                const end = pieces.findLast((piece) => word.end > piece.offset) ?? pieces[0];
                return {
                    start: { ...point, row: start.row, col: start.column + Math.max(0, word.start - start.offset) },
                    end: { ...point, row: end.row, col: end.column + Math.min(end.width, word.end - end.offset), boundary: true },
                };
            }
            getWordSelection(point) {
                const softWrapped = this.getSoftWrappedWordSelection(point);
                if (softWrapped)
                    return softWrapped;
                const line = stripTerminalSequences(this.getSelectionSourceLine(point));'

        substituteInPlace node_modules/@earendil-works/pi-tui/dist/terminal.js \
          --replace-fail \
            'import { replaceControlCharacters } from "./utils.js";' \
            'import { replaceControlCharacters, stripSoftWrapMarkers } from "./utils.js";' \
          --replace-fail \
            'write(data) {
                process.stdout.write(data);' \
            'write(data) {
                data = stripSoftWrapMarkers(data);
                process.stdout.write(data);'
      '';

      piPatched = pi.overrideAttrs (old: {
        preInstall = piTuiPatches + old.preInstall or "";
      });

      # Runs lib/pi-tui-patches-test.mjs with node against the patched pi-tui
      # JS that piPatched compiles, from the same source and npm dependencies,
      # and against a copy of it taken before patching; nothing is compiled.
      piTuiPatchesTest = pi.overrideAttrs {
        pname = "pi-tui-patches-test";
        preInstall = ''
          cp -r node_modules/@earendil-works/pi-tui node_modules/@earendil-works/pi-tui-upstream
        ''
        + piTuiPatches
        + ''
          node ${../../lib/pi-tui-patches-test.mjs} \
            node_modules/@earendil-works/pi-tui/dist \
            node_modules/@earendil-works/pi-tui-upstream/dist
        '';
        installPhase = ''
          runHook preInstall
          touch $out
        '';
        doInstallCheck = false;
        dontFixup = true;
      };

      # A named directory with index.ts gives a short label in Pi's
      # extension list instead of the hashed store file name.
      subagentsClaudeBridge = runCommand "pi-subagents-claude-bridge" { } ''
        mkdir -p "$out/subagents-claude-bridge"
        substitute ${../../lib/pi-subagents-claude-bridge.ts} "$out/subagents-claude-bridge/index.ts" \
          --subst-var-by piSubagents ${pi-subagents} \
          --subst-var-by piClaudeBridge ${pi-claude-bridge}
      '';
    in
    symlinkJoin {
      name = "pi-with-extensions-${piPatched.version}";
      paths = [ piPatched ];
      nativeBuildInputs = [
        makeWrapper
        python3
      ];
      postBuild = ''
        # Older kernels (including Bentos) derive a bogus AT_PHDR from Bun's
        # unsorted PT_LOAD headers. Sorting is harmless on newer kernels too.
        # Copy both files privately and retain upstream's environment/assets.
        cp --remove-destination ${piPatched}/libexec/pi/pi "$out/libexec/pi/pi"
        chmod u+w "$out/libexec/pi/pi"
        python3 ${../../lib/sort-elf-load-segments.py} "$out/libexec/pi/pi"
        cp --remove-destination ${piPatched}/bin/pi "$out/bin/pi"
        chmod u+w "$out/bin/pi"
        substituteInPlace "$out/bin/pi" \
          --replace-fail 'exec "${piPatched}/libexec/pi/pi"' \
            "exec \"$out/libexec/pi/pi\""
        wrapProgram "$out/bin/pi" \
          --add-flags ${lib.escapeShellArg "--extension ${pi-subagents} --extension ${pi-claude-bridge} --extension ${subagentsClaudeBridge}/subagents-claude-bridge"}
      '';
      passthru = { inherit piTuiPatchesTest; };
      meta = piPatched.meta // {
        platforms = lib.intersectLists piPatched.meta.platforms lib.platforms.linux;
      };
    };
in
{
  perSystem =
    { pkgs, ... }:
    {
      packages.pi-with-extensions = pkgs.pi-with-extensions;

      # The binary that pi-with-extensions runs must carry the word-selection
      # joiners # @ : ? = & % (a single copy of the Set, so no unpatched
      # pi-tui).
      checks.pi-with-extensions-word-joiners =
        pkgs.runCommand "pi-with-extensions-word-joiners"
          {
            binary = "${pkgs.pi-with-extensions}/libexec/pi/pi";
          }
          ''
            grep -a -o 'TERMINAL_WORD_SELECTION_JOINERS = new Set([^;]*;' "$binary" >joiners
            cat joiners
            if [ "$(wc -l <joiners)" != 1 ]; then
              echo "expected exactly one TERMINAL_WORD_SELECTION_JOINERS Set" >&2
              exit 1
            fi
            for joiner in '"#"' '"@"' '":"' '"?"' '"="' '"&"' '"%"'; do
              grep -q -F "$joiner" joiners || {
                echo "word-selection joiners lack $joiner" >&2
                exit 1
              }
            done
            touch $out
          '';

      # The binary must carry each soft-wrap, URL-link and Ctrl+click patch
      # point (SL-245), in its only copy of pi-tui.
      checks.pi-with-extensions-soft-wrap-rejoin =
        pkgs.runCommand "pi-with-extensions-soft-wrap-rejoin"
          {
            binary = "${pkgs.pi-with-extensions}/libexec/pi/pi";
          }
          ''
            for fragment in \
              'function wrapSingleLine(' \
              'getActiveSelectionText() {' \
              'markSoftWrapContinuations(line, wrapped.map(' \
              'wrapTextWithAnsi(text, Math.max(1, maxWidth)).map(stripSoftWrapMarkers)' \
              'row > selection.start.row ? findSoftWrapMarker(line)' \
              'data = stripSoftWrapMarkers(data);' \
              'const softWrapped = this.getSoftWrappedWordSelection(point);' \
              'function getJoinedWordRange(line, column)' \
              'function linkifyPlainUrls(text)' \
              'text = linkifyPlainUrls(text);' \
              '(event.button & 16) === 0'; do
              count=$(grep -a -o -F "$fragment" "$binary" | wc -l)
              echo "$count $fragment"
              if [ "$count" != 1 ]; then
                echo "expected exactly one '$fragment' in the pi binary" >&2
                exit 1
              fi
            done
            touch $out
          '';

      # The patched pi-tui behaves as SL-245 asks: lib/pi-tui-patches-test.mjs
      # against the JS that pi-with-extensions compiles.
      checks.pi-with-extensions-tui-patches = pkgs.pi-with-extensions.piTuiPatchesTest;
    };

  flake.overlays.pi-with-extensions = final: prev: {
    pi-with-extensions = final.callPackage packageFn {
      # Remain usable as a standalone overlay, while respecting a caller's
      # overrides when these attributes already exist.
      pi = final.llm-agents.pi or (inputs.llm-agents.overlays.shared-nixpkgs final prev).llm-agents.pi;
      pi-subagents = final.pi-subagents or (self.overlays.pi-subagents final prev).pi-subagents;
      pi-claude-bridge =
        final.pi-claude-bridge or (self.overlays.pi-claude-bridge final prev).pi-claude-bridge;
    };
  };
}
