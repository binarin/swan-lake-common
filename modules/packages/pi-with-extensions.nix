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
      # separators; with # @ : added, refs such as owner/repo#12, user@host
      # and file.nix:42 select whole (accepted cost: "Note:" selects with its
      # colon). pi is built by compiling the npm package's JS with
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
      piPatched = pi.overrideAttrs (old: {
        preInstall = ''
          substituteInPlace node_modules/@earendil-works/pi-tui/dist/tui-alt-screen.js \
            --replace-fail \
              'TERMINAL_WORD_SELECTION_JOINERS = new Set(["/", "-", "+", "\\", "~", "_", "."]);' \
              'TERMINAL_WORD_SELECTION_JOINERS = new Set(["/", "-", "+", "\\", "~", "_", ".", "#", "@", ":"]);'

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
              'return wrapped.length > 0 ? markSoftWrapContinuations(line, wrapped.map((line) => line.trimEnd())) : [""];'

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
                          lines.push(text);'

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
        ''
        + old.preInstall or "";
      });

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
      # joiners # @ : (a single copy of the Set, so no unpatched pi-tui).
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
            for joiner in '"#"' '"@"' '":"'; do
              grep -q -F "$joiner" joiners || {
                echo "word-selection joiners lack $joiner" >&2
                exit 1
              }
            done
            touch $out
          '';

      # The binary must carry each soft-wrap patch point (SL-245), in its only
      # copy of pi-tui.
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
              'findSoftWrapMarker(line)' \
              'data = stripSoftWrapMarkers(data);'; do
              count=$(grep -a -o -F "$fragment" "$binary" | wc -l)
              echo "$count $fragment"
              if [ "$count" != 1 ]; then
                echo "expected exactly one '$fragment' in the pi binary" >&2
                exit 1
              fi
            done
            touch $out
          '';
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
