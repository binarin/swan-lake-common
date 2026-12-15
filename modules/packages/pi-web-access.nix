let
  packageFn =
    {
      lib,
      buildNpmPackage,
      fetchFromGitHub,
      nodejs_24,
    }:
    let
      # Pass outside the sandbox. Most need DNS: the SSRF guard resolves the
      # host before the mocked fetch or fake curl runs.
      sandboxSkippedTests = [
        "answer mode keeps the transcript of a video analysis that attaches a thumbnail"
        "answer mode reports a text-only answer model for a single frame"
        "answer mode reports a text-only answer model for multiple frames"
        "answer mode sends a single frame to the answer model as images"
        "answer mode sends multiple frames to the answer model as images"
        "a session forked from history keeps the clones its results point at after the original session ends"
        "extension initialization preserves fetch identity and installs proxy transport on first proxied tool call"
        "fetch_content passes the explicit proxy through queued extraction"
        "GitHub document hints name the renamed retrieval tool in Pi and keep the MCP name"
        "GitHub document hints point only at gh when retrieval is disabled"
        "Parallel MCP web_fetch is available only through explicit hosted fetch routing"
        "source_check fetchContent uses the explicit proxy for result pages"
        "source_check retains a rejected page fetch in the artifact"
        # npm pack and npm install of the packed tarball.
        "packed installs keep typebox as a peer dependency (hosted by pi at runtime)"
        # Upstream's release script.
        "publish wrapper forwards SIGINT to npm, waits, and restores"
        "publish wrapper forwards SIGTERM to npm, waits, and restores"
      ];
    in
    buildNpmPackage (finalAttrs: {
      pname = "pi-web-access";
      version = "0.48.0";

      src = fetchFromGitHub {
        owner = "nicobailon";
        repo = "pi-web-access";
        rev = "896d75bec55e316726db287a870eb166c4e3f40c";
        hash = "sha256-kvxwqQzvUEvBU8URxTCe4hGbWiUa41TbsdtdiM6+GqE=";
      };

      nodejs = nodejs_24;
      npmDepsHash = "sha256-kmyoh7lvHssAhSBU2qKqk9ElGgm6Z5BZUtBjy1+hri4=";
      npmRebuildFlags = [ "--ignore-scripts" ];

      # Upstream's tests import the TypeScript sources and the host peers,
      # which are its dev dependencies, so they run before the prune. Their
      # fake gh, git, curl and npm are /usr/bin/env node scripts, which the
      # sandbox lacks.
      doCheck = true;
      checkPhase = ''
        runHook preCheck
        sed -i "s|#!/usr/bin/env node|#!$(command -v node)|" test/*.mjs
        npm test -- ${
          lib.escapeShellArgs (
            map (name: "--test-skip-pattern=^${lib.escapeRegex name}$") sandboxSkippedTests
          )
        }
        runHook postCheck
      '';

      # Ship the bundle npm publishes (dist/index.js; prepublishOnly points
      # pi.extensions at it), not the TypeScript sources. dist/mcp-cli.js, the
      # pi-web-access-mcp bin, is left out. The upgrade notice reads
      # ../CHANGELOG.md from dist/.
      installPhase = ''
        runHook preInstall

        npm prune --omit=dev --ignore-scripts
        mkdir -p "$out/dist"
        cp dist/index.js "$out/dist/"
        cp -r package.json node_modules CHANGELOG.md README.md LICENSE "$out/"

        # Pi labels index.js extensions by their parent directory. Route the
        # manifest through a named directory so the extension list shows
        # "web-access" instead of "dist".
        mkdir "$out/web-access"
        echo 'export { default } from "../dist/index.js";' > "$out/web-access/index.js"
        node --input-type=module <<'JS'
        import fs from 'node:fs';
        const file = process.env.out + '/package.json';
        const pkg = JSON.parse(fs.readFileSync(file, 'utf8'));
        if (JSON.stringify(pkg.pi.extensions) !== JSON.stringify(['./index.ts']))
          throw new Error('unexpected pi.extensions: ' + JSON.stringify(pkg.pi.extensions));
        pkg.pi.extensions = ['./web-access/index.js'];
        delete pkg.bin;
        fs.writeFileSync(file, JSON.stringify(pkg, null, 2) + '\n');
        JS

        runHook postInstall
      '';

      # Every package the bundle imports is a node builtin, a host peer, or
      # shipped in node_modules.
      doInstallCheck = true;
      installCheckPhase = ''
        runHook preInstallCheck
        cd "$out"
        node --input-type=module <<'JS'
        import assert from 'node:assert/strict';
        import fs from 'node:fs';
        import { builtinModules } from 'node:module';
        const pkg = JSON.parse(fs.readFileSync('package.json', 'utf8'));
        assert.equal(pkg.version, '${finalAttrs.version}');
        assert.deepEqual(pkg.pi.extensions, ['./web-access/index.js']);
        for (const path of pkg.pi.extensions) assert.ok(fs.existsSync(path), path);
        assert.equal(pkg.bin, undefined);
        assert.ok(!fs.existsSync('dist/mcp-cli.js'), 'Shipped the MCP bin');
        const peers = Object.keys(pkg.peerDependencies);
        for (const name of peers) {
          assert.ok(!fs.existsSync('node_modules/' + name), 'Bundled host peer: ' + name);
        }
        for (const name of Object.keys(pkg.dependencies)) {
          assert.ok(fs.existsSync('node_modules/' + name + '/package.json'), 'Missing dependency: ' + name);
        }
        const bundle = fs.readFileSync('dist/index.js', 'utf8');
        const specifiers = new Set();
        for (const m of bundle.matchAll(/(?:^|[\s;])(?:import|export)\s[^"';]*?from\s*"([^"]+)"|import\(\s*"([^"]+)"\s*\)/gm)) {
          specifiers.add(m[1] ?? m[2]);
        }
        assert.ok(specifiers.size > 0, 'no imports found in dist/index.js');
        for (const spec of specifiers) {
          if (spec.startsWith('node:') || builtinModules.includes(spec)) continue;
          const name = spec.startsWith('@') ? spec.split('/').slice(0, 2).join('/') : spec.split('/')[0];
          if (peers.includes(name)) continue;
          assert.ok(fs.existsSync('node_modules/' + name + '/package.json'), 'Unresolved import: ' + spec);
        }
        JS
        runHook postInstallCheck
      '';

      meta = {
        description = "Pi extension adding web_search, fetch_content, get_search_content and source_check tools";
        homepage = "https://github.com/nicobailon/pi-web-access";
        changelog = "https://github.com/nicobailon/pi-web-access/blob/${finalAttrs.src.rev}/CHANGELOG.md";
        license = lib.licenses.mit;
        platforms = lib.platforms.unix;
      };
    });
in
{
  perSystem =
    { pkgs, ... }:
    {
      packages.pi-web-access = pkgs.pi-web-access;
    };

  flake.overlays.pi-web-access = final: _prev: {
    pi-web-access = final.callPackage packageFn { };
  };
}
