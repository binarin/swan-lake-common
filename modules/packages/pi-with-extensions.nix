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
      piPatched = pi.overrideAttrs (old: {
        preInstall = ''
          substituteInPlace node_modules/@earendil-works/pi-tui/dist/tui-alt-screen.js \
            --replace-fail \
              'TERMINAL_WORD_SELECTION_JOINERS = new Set(["/", "-", "+", "\\", "~", "_", "."]);' \
              'TERMINAL_WORD_SELECTION_JOINERS = new Set(["/", "-", "+", "\\", "~", "_", ".", "#", "@", ":"]);'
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
