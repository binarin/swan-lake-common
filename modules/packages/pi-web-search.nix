let
  packageFn =
    {
      lib,
      stdenvNoCC,
      fetchFromGitHub,
      nodejs_24,
    }:
    stdenvNoCC.mkDerivation (finalAttrs: {
      pname = "pi-web-search";
      version = "1.7.0";

      src = fetchFromGitHub {
        owner = "ttttmr";
        repo = "pi-web-search";
        rev = "4277d3f3be5d2a2b6de911eec730516d14bc4084";
        hash = "sha256-xRU+CfukExfdWOrVNMPv857caaei5VijDYR5fGgiVdA=";
      };

      dontConfigure = true;
      dontBuild = true;

      # Pi loads the TypeScript sources directly and supplies the peers (pi-ai,
      # pi-coding-agent, pi-tui, typebox); there are no runtime dependencies.
      # Ship what the npm package ships. Upstream's unit tests are not run:
      # every test imports src/, which needs those peers at runtime, and the
      # pi package is a compiled binary without them.
      installPhase = ''
        runHook preInstall
        mkdir -p "$out"
        cp -r package.json src README.md "$out/"

        # Pi labels local index.ts extensions by their parent directory. Route
        # the manifest through a named directory so the extension list shows
        # "web-search" instead of "src".
        mkdir "$out/web-search"
        echo 'export { default } from "../src/index.ts";' > "$out/web-search/index.ts"
        ${lib.getExe nodejs_24} --input-type=module <<'JS'
        import fs from 'node:fs';
        const file = process.env.out + '/package.json';
        const pkg = JSON.parse(fs.readFileSync(file, 'utf8'));
        if (JSON.stringify(pkg.pi.extensions) !== JSON.stringify(['./src/index.ts']))
          throw new Error('unexpected pi.extensions: ' + JSON.stringify(pkg.pi.extensions));
        pkg.pi.extensions = ['./web-search/index.ts'];
        fs.writeFileSync(file, JSON.stringify(pkg, null, 2) + '\n');
        JS

        runHook postInstall
      '';

      doInstallCheck = true;
      nativeInstallCheckInputs = [ nodejs_24 ];
      installCheckPhase = ''
        runHook preInstallCheck
        cd "$out"
        node --input-type=module <<'JS'
        import assert from 'node:assert/strict';
        import fs from 'node:fs';
        const pkg = JSON.parse(fs.readFileSync('package.json', 'utf8'));
        assert.equal(pkg.version, '${finalAttrs.version}');
        assert.deepEqual(pkg.pi.extensions, ['./web-search/index.ts']);
        for (const path of pkg.pi.extensions) assert.ok(fs.existsSync(path), path);
        assert.equal(pkg.dependencies, undefined);
        assert.ok(!fs.existsSync('node_modules'), 'Bundled node_modules');
        for (const path of ['src/index.ts', 'src/web_search.ts', 'src/url_context.ts']) {
          assert.ok(fs.existsSync(path), path);
        }
        JS
        runHook postInstallCheck
      '';

      meta = {
        description = "Pi extension adding web_search and url_context tools backed by provider-native web search";
        homepage = "https://github.com/ttttmr/pi-web-search";
        license = lib.licenses.mit;
        platforms = lib.platforms.unix;
      };
    });
in
{
  perSystem =
    { pkgs, ... }:
    {
      packages.pi-web-search = pkgs.pi-web-search;
    };

  flake.overlays.pi-web-search = final: _prev: {
    pi-web-search = final.callPackage packageFn { };
  };
}
