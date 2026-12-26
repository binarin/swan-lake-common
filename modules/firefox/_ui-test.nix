# Screenshots the browser frame in every sidebar state and checks its
# colours, gaps and corners (_ui-test/ui_test.py). The inputs are only what
# the frame depends on, so that other changes reuse the cached result.
{
  pkgs,
  frameSettings,
  theme,
  sidebarId,
}:
let
  inherit (pkgs) lib;
  firefox = pkgs.firefox-devedition;
  python = pkgs.python3.withPackages (ps: [
    ps.numpy
    ps.pillow
  ]);
  pageColour = "#d04010";
  sidebarColour = "#3070c0";

  # Toolbar and frame differ, so that the gaps show which one they take.
  fixtureRoles = builtins.mapAttrs (_: _: "#506070") theme.roles // {
    frame = "#183028";
    toolbar = "#204838";
    contentSeparator = "#204838";
    field = "#102018";
    fieldFocus = "#102018";
    sidebar = "#102018";
    popup = "#102018";
    page = "#102018";
    frameText = "#e0f0e0";
    toolbarText = "#e0f0e0";
    icons = "#e0f0e0";
    text = "#e0f0e0";
  };
  fixtureTheme = theme.package pkgs {
    id = "ui-test-theme@binarin";
    name = "UI test";
    roles = fixtureRoles;
  };

  scripts = lib.fileset.toSource {
    root = ./.;
    fileset = lib.fileset.unions [
      ./_marionette.py
      ./_ui-test/frame_check.py
      ./_ui-test/test_frame_check.py
      ./_ui-test/ui_test.py
    ];
  };
  userChrome = builtins.path {
    path = ./userChrome.css;
    name = "userChrome.css";
  };

  frameCheck = pkgs.stdenvNoCC.mkDerivation {
    name = "firefox-frame-check";
    src = scripts;
    nativeBuildInputs = [ python ];
    dontBuild = true;
    doCheck = true;
    checkPhase = ''
      runHook preCheck
      (cd _ui-test && python3 -m unittest -v test_frame_check)
      runHook postCheck
    '';
    installPhase = ''
      runHook preInstall
      install -Dm644 _marionette.py _ui-test/frame_check.py _ui-test/ui_test.py -t $out
      runHook postInstall
    '';
  };

  userJs = pkgs.writeText "user.js" (
    lib.concatStrings (
      lib.mapAttrsToList (name: value: "user_pref(${builtins.toJSON name}, ${builtins.toJSON value});\n")
        (
          frameSettings
          // {
            "marionette.port" = 0;
            "xpinstall.signatures.required" = false;
            "extensions.autoDisableScopes" = 0;
          }
        )
    )
  );

  # Sidebery's id, so that userChrome.css treats its panel as Sidebery's.
  standInSidebar = pkgs.runCommand "firefox-ui-test-sidebar" { nativeBuildInputs = [ pkgs.zip ]; } ''
    mkdir src && cd src
    cp ${
      pkgs.writeText "manifest.json" (
        builtins.toJSON {
          manifest_version = 2;
          name = "Sidebery stand-in";
          version = "1.0";
          browser_specific_settings.gecko.id = sidebarId;
          sidebar_action.default_panel = "panel.html";
        }
      )
    } manifest.json
    echo '<!doctype html><title>Sidebery</title><style>html { background: ${sidebarColour}; }</style>' > panel.html
    mkdir $out
    zip -X -q "$out/${sidebarId}.xpi" manifest.json panel.html
  '';
  # A white canvas under a coloured body, as on many sites: corners that
  # antialias the two separately show the white through the edge.
  page = pkgs.writeText "page.html" ''
    <!doctype html><title>Page</title>
    <style>html { background: white; } body { margin: 0; min-height: 100vh; background: ${pageColour}; }</style>
  '';

  major = lib.toInt (lib.versions.major firefox.version);
in
if major < 163 then
  pkgs.runCommand "firefox-ui-test-skipped" { } ''
    echo "skipped: layout targets Firefox >= 163, got ${firefox.version}" | tee $out
  ''
else
  pkgs.runCommand "firefox-ui-test"
    {
      nativeBuildInputs = [
        firefox
        python
      ];
      FONTCONFIG_FILE = pkgs.makeFontsConf { fontDirectories = [ pkgs.dejavu_fonts ]; };
    }
    ''
      set -euo pipefail
      export HOME=$PWD/home
      mkdir -p "$HOME"
      dir=$PWD/profile
      mkdir -p "$dir/chrome" "$dir/extensions"
      cp ${userJs} "$dir/user.js"
      cp ${userChrome} "$dir/chrome/userChrome.css"
      cp ${standInSidebar}/*.xpi ${fixtureTheme}/share/mozilla/extensions/*/*.xpi "$dir/extensions/"

      # System access lets Marionette script and screenshot the chrome.
      MOZ_REMOTE_ALLOW_SYSTEM_ACCESS=1 firefox-devedition --headless --no-remote --marionette \
        --profile "$dir" file://${page} > firefox.log 2>&1 &
      ff=$!
      trap 'kill $ff 2>/dev/null || true' EXIT
      for _ in $(seq 600); do
        [ -s "$dir/MarionetteActivePort" ] && break
        kill -0 $ff || { cat firefox.log; exit 1; }
        sleep 0.2
      done
      [ -s "$dir/MarionetteActivePort" ] || { cat firefox.log; echo "Marionette did not start"; exit 1; }

      # Written to the build directory first: with --keep-failed, a failed
      # run's screenshots stay there.
      echo "Firefox ${firefox.version}" > report.txt
      python3 ${frameCheck}/ui_test.py "$(cat "$dir/MarionetteActivePort")" screenshots \
        --sidebar-id ${lib.escapeShellArg sidebarId} \
        --page-colour '${pageColour}' --sidebar-colour '${sidebarColour}' \
        --toolbar-colour '${fixtureRoles.toolbar}' \
        | tee -a report.txt \
        || { cat firefox.log; echo "screenshots: $PWD/screenshots"; exit 1; }
      wait $ff || true
      trap - EXIT
      mkdir $out
      cp -r screenshots report.txt $out/
    ''
