{ inputs, ... }:
let
  packageFn =
    {
      lib,
      buildNpmPackage,
      fetchFromGitHub,
      nodejs_24,
      claude-code,
    }:
    buildNpmPackage (finalAttrs: {
      pname = "pi-claude-bridge";
      version = "0.13.3";

      src = fetchFromGitHub {
        owner = "elidickinson";
        repo = "pi-claude-bridge";
        rev = "a9a9b3a7a6dad7c7bb5603fa78c8484f0a2508a3";
        hash = "sha256-PtyAv+KSbL4ruNv0q1mEo0FkwCpPeutc+ocAudcduRY=";
      };

      # Tools a Pi tool registers or unregisters mid-turn (registerTool,
      # registerMcpServer) otherwise stay invisible to Claude Code until the
      # next user message. Local until it lands upstream (SL-0053).
      #
      # Claude Code 2.1.349 and later keep a unicode escape the model writes
      # in a tool argument, such as \u00e9, as typed instead of decoding it.
      # The bridge passes on the arguments Claude Code runs and records, so
      # only the test's expectation changes. Local until it lands upstream.
      #
      # Claude Code 2.1.354 records a turn resumed inline (the next prompt
      # after Esc during a tool) as having no tools, and the model is told so
      # for that turn, when the bridge's MCP server reaches it only through
      # the SDK's initialize. Declaring the server with --mcp-config too
      # keeps the tools in the turn's snapshot. Local only (SL-0739).
      patches = [
        ./pi-claude-bridge-midturn-tools.patch
        ./pi-claude-bridge-literal-escapes.patch
        ./pi-claude-bridge-inline-resume-tools.patch
      ];

      nodejs = nodejs_24;
      npmDepsHash = "sha256-CPwQO76XLihf2sSb5g1BeGKeVvBog7SrXEuNkFQNzQ0=";
      npmFlags = [ "--legacy-peer-deps" ];
      npmRebuildFlags = [ "--ignore-scripts" ];
      dontNpmBuild = true;

      # Use the Nix executable as the SDK's default on NixOS. The bridge
      # still honors pathToClaudeCodeExecutable as an alternate binary, and
      # uses its inline-resume protocol only with the default executable.
      postPatch = ''
        substituteInPlace src/cc-child.ts \
          --replace-fail 'let bundledExecutable: string | null | undefined;' \
            'let bundledExecutable: string | null | undefined = "${claude-code}/bin/claude";'
      '';

      # Offline SDK contract tests invoke query() directly, bypassing the
      # provider default above. Replace its platform binary for those too.
      postConfigure = ''
        find node_modules/@anthropic-ai -type f -name claude \
          -exec ln -sf ${claude-code}/bin/claude {} \;
      '';

      doCheck = true;
      checkPhase = ''
        runHook preCheck
        npm run test:unit
        runHook postCheck
      '';

      # Pi loads TypeScript resources directly. Only ship runtime dependencies;
      # the Pi host supplies its own packages through the extension loader.
      installPhase = ''
        runHook preInstall
        npm prune --omit=dev --ignore-scripts --legacy-peer-deps
        mkdir -p "$out"
        cp -r package.json src node_modules README.md LICENSE "$out/"

        # Pi labels local index.ts extensions by their parent directory. An
        # entry point in a named subdirectory gives a short label instead of
        # "src" or the store path, without moving upstream files that resolve
        # assets relative to src.
        node --input-type=module <<'JS'
        import fs from 'node:fs';
        const root = process.env.out;
        const pkg = JSON.parse(fs.readFileSync(root + '/package.json', 'utf8'));
        pkg.pi.extensions = ['./claude-bridge/index.ts'];
        fs.writeFileSync(root + '/package.json', JSON.stringify(pkg, null, 2) + '\n');
        fs.mkdirSync(root + '/claude-bridge');
        fs.writeFileSync(root + '/claude-bridge/index.ts', 'export { default } from "../src/index.ts";\n');
        JS

        runHook postInstall
      '';

      doInstallCheck = true;
      installCheckPhase = ''
        runHook preInstallCheck
        cd "$out"
        node --input-type=module <<'JS'
        import assert from 'node:assert/strict';
        import fs from 'node:fs';
        const pkg = JSON.parse(fs.readFileSync('package.json', 'utf8'));
        assert.equal(pkg.version, '${finalAttrs.version}');
        assert.deepEqual(pkg.pi.extensions, ['./claude-bridge/index.ts']);
        assert.equal(fs.readFileSync('claude-bridge/index.ts', 'utf8'), 'export { default } from "../src/index.ts";\n');
        for (const path of pkg.pi.extensions) assert.ok(fs.existsSync(path), path);
        for (const name of Object.keys(pkg.dependencies)) {
          await import(name === '@modelcontextprotocol/sdk' ? name + '/server/mcp.js' : name);
        }
        for (const name of Object.keys(pkg.peerDependencies)) {
          assert.ok(!fs.existsSync('node_modules/' + name), 'Bundled host peer: ' + name);
        }
        const { bundledClaudeExecutable } = await import('./src/cc-child.ts');
        assert.equal(bundledClaudeExecutable(), '${claude-code}/bin/claude');
        JS
        test -x ${claude-code}/bin/claude
        runHook postInstallCheck
      '';

      meta = {
        description = "Pi model provider using Claude Code through the Claude Agent SDK";
        homepage = "https://github.com/elidickinson/pi-claude-bridge";
        license = lib.licenses.mit;
        platforms = lib.platforms.linux;
      };
    });
in
{
  perSystem =
    { pkgs, ... }:
    {
      packages.pi-claude-bridge = pkgs.pi-claude-bridge;
    };

  flake.overlays.pi-claude-bridge = final: prev: {
    pi-claude-bridge = final.callPackage packageFn {
      claude-code =
        final.llm-agents.claude-code or (inputs.llm-agents.overlays.shared-nixpkgs final prev)
        .llm-agents.claude-code;
    };
  };
}
