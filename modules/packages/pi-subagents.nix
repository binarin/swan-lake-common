# Load with `pi -e /nix/store/...-pi-subagents-...`, or add the package's
# output path to programs.pi-coding-agent.settings.packages.
let
  packageFn =
    {
      lib,
      buildNpmPackage,
      fetchFromGitHub,
      nodejs_24,
      git,
    }:
    buildNpmPackage (finalAttrs: {
      pname = "pi-subagents";
      version = "0.90.0";

      src = fetchFromGitHub {
        owner = "nicobailon";
        repo = "pi-subagents";
        rev = "f8248a7d0851df3dec8313764bd0be89d261003d";
        hash = "sha256-I8vK89gZ2o6nTL3N0vvE2/BHJVGJMS4m/VspBlsGYvE=";
      };

      # Keep the child boundary in Pi's structured prompt when available,
      # falling back to appending to the rendered prompt.
      patches = [
        ./pi-subagents-child-boundary-section.patch
        # Upstream 0.91.0 fix: the compiled Pi binary supplies typebox only
        # through its loader aliases, which a lazy dynamic import misses, so
        # structured output validation failed. Drop on bump.
        ./pi-subagents-static-typebox.patch
      ];

      nodejs = nodejs_24;
      npmDepsHash = "sha256-qtYTJJ+BN715N9tzLOOPyAM5wymO0jfbVPi0HtRNkZo=";
      npmRebuildFlags = [ "--ignore-scripts" ];
      npmBuildScript = "build:pkg";

      # Upstream's tests for the patched prompt boundary and structured
      # output validation. Some tests need git.
      doCheck = true;
      nativeCheckInputs = [ git ];
      checkPhase = ''
        runHook preCheck
        node --experimental-strip-types --import ./test/support/isolated-temp-root.mjs --test \
          test/unit/child-prompt-sections.test.ts test/unit/subagent-prompt-runtime.test.ts \
          test/unit/host-peer-runtime-imports.test.ts test/unit/structured-output-rejection.test.ts \
          test/unit/typed-gate-output.test.ts test/unit/dynamic-fanout.test.ts
        runHook postCheck
      '';

      # This is a Pi resource package, not the upstream installer CLI (which
      # clones a mutable checkout into ~/.pi). Keep the manifest at $out so the
      # output itself can be used as a local Pi package.
      installPhase = ''
        runHook preInstall

        npm prune --omit=dev --ignore-scripts
        mkdir -p "$out"
        # Upstream needs these directories to build, but the engine discovers
        # bundled agents and prompts on disk even without manifest entries.
        rm -r dist-pkg/{agents,prompts,skills}
        cp -r dist-pkg/. "$out/"
        cp -r node_modules "$out/node_modules"

        # Pi labels index.js extensions by their parent directory, which is
        # "bundle" upstream. Route the manifest through a named directory so
        # the extension list shows "subagents".
        mkdir "$out/subagents"
        echo 'export { default } from "../bundle/index.js";' > "$out/subagents/index.js"
        node --input-type=module <<'JS'
        import fs from 'node:fs';
        const file = process.env.out + '/package.json';
        const pkg = JSON.parse(fs.readFileSync(file, 'utf8'));
        if (JSON.stringify(pkg.pi.extensions) !== JSON.stringify(['./bundle/index.js']))
          throw new Error('unexpected pi.extensions: ' + JSON.stringify(pkg.pi.extensions));
        pkg.pi = { extensions: ['./subagents/index.js'] };
        fs.writeFileSync(file, JSON.stringify(pkg, null, 2) + '\n');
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
        import { createRequire } from 'node:module';
        const require = createRequire(process.cwd() + '/package.json');
        const pkg = JSON.parse(fs.readFileSync('package.json', 'utf8'));
        assert.equal(pkg.version, '${finalAttrs.version}');
        assert.deepEqual(pkg.pi, { extensions: ['./subagents/index.js'] });
        for (const path of ['agents', 'prompts', 'skills']) {
          assert.ok(!fs.existsSync(path), 'Bundled resource: ' + path);
        }
        for (const name of Object.keys(pkg.dependencies)) require.resolve(name);
        for (const name of Object.keys(pkg.peerDependencies)) {
          assert.ok(!fs.existsSync('node_modules/' + name), 'Bundled host peer: ' + name);
        }
        for (const path of [...pkg.pi.extensions, 'bundle/index.js',
          'runner-peer-loader.mjs', 'runner-peer-preload.mjs', 'inspector-runner.mjs',
          'async-retention-discovery-worker.mjs',
          'src/runs/background/subagent-runner-bootstrap.js']) {
          assert.ok(fs.existsSync(path), path);
        }
        const { registerRequiredChildExtensions } = await import('./src/api/required-child-extensions.js');
        assert.equal(typeof registerRequiredChildExtensions, 'function');
        JS

        runHook postInstallCheck
      '';

      meta = {
        description = "Pi extension for single-agent delegation and scripted multi-agent workflows";
        homepage = "https://github.com/nicobailon/pi-subagents";
        changelog = "https://github.com/nicobailon/pi-subagents/blob/${finalAttrs.src.rev}/CHANGELOG.md";
        license = lib.licenses.mit;
        platforms = lib.platforms.unix;
      };
    });
in
{
  perSystem =
    { pkgs, ... }:
    {
      packages.pi-subagents = pkgs.callPackage packageFn { };
    };

  flake.overlays.pi-subagents = final: _prev: {
    pi-subagents = final.callPackage packageFn { };
  };
}
