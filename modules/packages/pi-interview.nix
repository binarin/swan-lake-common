let
  packageFn =
    {
      lib,
      stdenvNoCC,
      fetchFromGitHub,
      nodejs_24,
    }:
    stdenvNoCC.mkDerivation (finalAttrs: {
      pname = "pi-interview";
      version = "0.14.1";

      src = fetchFromGitHub {
        owner = "nicobailon";
        repo = "pi-interview-tool";
        rev = "d1cd9194a892250cd26b0514a8c7b1051580fbb5";
        hash = "sha256-9A4JTzDnA6/2SmFRq+Aig/j199x08IzNN4KES5eFWy8=";
      };

      patches = [ ./pi-interview-cancellation-confirmation.patch ];

      dontConfigure = true;
      dontBuild = true;

      # Pi loads the TypeScript sources directly and supplies the peers (pi-ai,
      # pi-coding-agent, pi-tui, typebox); there are no runtime dependencies.
      # Ship what the npm package ships except bin/install.js, upstream's
      # installer into a mutable ~/.pi checkout.
      installPhase = ''
        runHook preInstall
        mkdir -p "$out"
        cp -r package.json index.ts schema.ts server.ts settings.ts form README.md "$out/"

        # Pi labels local index.ts extensions by their parent directory. Route
        # the manifest through a named directory so the extension list shows
        # "interview" instead of the store path.
        mkdir "$out/interview"
        echo 'export { default } from "../index.ts";' > "$out/interview/index.ts"
        ${lib.getExe nodejs_24} --input-type=module <<'JS'
        import fs from 'node:fs';
        const file = process.env.out + '/package.json';
        const pkg = JSON.parse(fs.readFileSync(file, 'utf8'));
        if (JSON.stringify(pkg.pi.extensions) !== JSON.stringify(['./index.ts']))
          throw new Error('unexpected pi.extensions: ' + JSON.stringify(pkg.pi.extensions));
        pkg.pi.extensions = ['./interview/index.ts'];
        delete pkg.bin;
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
        assert.deepEqual(pkg.pi.extensions, ['./interview/index.ts']);
        for (const path of pkg.pi.extensions) assert.ok(fs.existsSync(path), path);
        assert.equal(pkg.dependencies, undefined);
        assert.ok(!fs.existsSync('node_modules'), 'Bundled node_modules');
        assert.ok(!fs.existsSync('bin'), 'Shipped the upstream installer');
        for (const path of ['form/index.html', 'form/styles.css', 'form/script.js', 'form/themes']) {
          assert.ok(fs.existsSync(path), path);
        }
        JS
        runHook postInstallCheck
      '';

      meta = {
        description = "Pi extension adding an interview tool that gathers answers through a browser form";
        homepage = "https://github.com/nicobailon/pi-interview-tool";
        changelog = "https://github.com/nicobailon/pi-interview-tool/blob/${finalAttrs.src.rev}/CHANGELOG.md";
        license = lib.licenses.mit;
        platforms = lib.platforms.unix;
      };
    });
in
{
  perSystem =
    { pkgs, ... }:
    {
      packages.pi-interview = pkgs.pi-interview;
    };

  flake.overlays.pi-interview = final: _prev: {
    pi-interview = final.callPackage packageFn { };
  };
}
