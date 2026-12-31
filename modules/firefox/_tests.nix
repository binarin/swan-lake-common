{
  pkgs,
  inputs,
  module,
  extensions,
  firefoxProfileSetup,
  orgCaptureExtension,
}:
let
  inherit (pkgs) lib;
  profileName = "dev-edition-default";
  secretsDir = "/run/secrets/firefox";
  singleFileId = extensions.single-file.id;

  hm = inputs.home-manager.lib.homeManagerConfiguration {
    inherit pkgs;
    modules = [
      module
      {
        options.impermanence.local-directories = lib.mkOption {
          type = lib.types.listOf lib.types.str;
          default = [ ];
        };
        config = {
          _module.args.osConfig.services.graphical-desktop.enable = false;
          home.username = "tester";
          home.homeDirectory = "/home/tester";
          home.stateVersion = "26.05";
          programs.man.enable = false;
          programs.firefox.profiles.${profileName}.extensionStorage = {
            single-file = {
              profile___Default_Settings__ = {
                saveToRestFormApi = true;
                saveToRestFormApiUrl = "https://karakeep.test/api/v1/bookmarks/singlefile";
                saveToRestFormApiToken._secretFile = "${secretsDir}/karakeep-token";
              };
              needsAbsentSecret._secretFile = "${secretsDir}/absent";
            };
            tubearchivist-companion.access = {
              url = "https://ta.test";
              port = "443";
              apiKey._secretFile = "${secretsDir}/tubearchivist-api-key";
            };
          };
        };
      }
    ];
  };
  firefoxCfg = hm.config.programs.firefox;
  profile = firefoxCfg.profiles.${profileName};
  userJs = hm.config.home.file."${firefoxCfg.profilesPath}/${profile.path}/user.js".source;
  managedStorage = lib.mapAttrsToList (_: file: file.source) (
    lib.filterAttrs (name: _: lib.hasPrefix ".mozilla/managed-storage/" name) hm.config.home.file
  );

  # check.html reports what the extension reads from storage.local and
  # storage.managed, then marks its storage.local so that a later run can
  # tell whether the helper kept it.
  checkJs = pkgs.writeText "check.js" ''
    (async () => {
      const local = await browser.storage.local.get();
      let managed = null;
      try {
        managed = await browser.storage.managed.get();
      } catch (e) {
        managed = { error: String(e) };
      }
      if (!("standInKept" in local)) {
        await browser.storage.local.set({ standInKept: "first-run" });
      }
      document.getElementById("out").textContent = JSON.stringify({ local, managed });
    })().catch(e => {
      document.getElementById("out").textContent = JSON.stringify({ error: String(e) });
    });
  '';

  # The build sandbox cannot reach addons.mozilla.org, so each AMO extension
  # is replaced by an unsigned stand-in with its id and declared commands.
  standIn =
    name: ext:
    let
      manifest = {
        manifest_version = 2;
        name = "${name} stand-in";
        version = "1.0";
        browser_specific_settings.gecko.id = ext.id;
        browser_action.default_title = name;
        sidebar_action.default_panel = "panel.html";
        permissions = [ "storage" ];
        commands = lib.mapAttrs (command: _: { description = command; }) (
          profile.extensionShortcuts.${name} or { }
        );
      };
    in
    pkgs.runCommand "firefox-stand-in-${name}" { nativeBuildInputs = [ pkgs.zip ]; } ''
      mkdir src && cd src
      cp ${pkgs.writeText "manifest.json" (builtins.toJSON manifest)} manifest.json
      echo '<!doctype html><title>${name}</title>' > panel.html
      echo '<!doctype html><pre id="out"></pre><script src="check.js"></script>' > check.html
      cp ${checkJs} check.js
      mkdir $out
      zip -X -q "$out/${ext.id}.xpi" manifest.json panel.html check.html check.js
    '';
  standIns = lib.mapAttrsToList standIn (lib.filterAttrs (_: ext: ext ? amoSlug) extensions);
in
pkgs.runCommand "firefox-profile-setup-test"
  {
    nativeBuildInputs = [
      pkgs.firefox-devedition
      pkgs.jq
      pkgs.python3
    ];
  }
  ''
    set -euo pipefail
    export HOME=$PWD/home
    mkdir -p "$HOME/.mozilla/managed-storage"
    for f in ${lib.escapeShellArgs managedStorage}; do
      cp "$f" "$HOME/.mozilla/managed-storage/$(jq -r .name "$f").json"
    done
    dir=$PWD/profile
    mkdir -p "$dir/extensions"
    cp ${userJs} "$dir/user.js"
    chmod u+w "$dir/user.js"
    cat >> "$dir/user.js" <<'EOF'
    user_pref("marionette.port", 0);
    EOF
    cp ${orgCaptureExtension}/share/mozilla/extensions/*/*.xpi "$dir/extensions/"
    for x in ${lib.escapeShellArgs standIns}; do cp "$x"/*.xpi "$dir/extensions/"; done

    secrets=$PWD/secrets
    mkdir "$secrets"
    echo first-token > "$secrets/karakeep-token"
    echo ta-key > "$secrets/tubearchivist-api-key"
    jq --arg dir "$dir" --arg secrets "$secrets" '
      .profiles[${builtins.toJSON profileName}].dir = $dir
      | walk(if type == "object" and has("_secretFile")
             then ._secretFile |= sub("^${secretsDir}"; $secrets) else . end)
    ' ${firefoxCfg.profileSetupSpec} > spec.json

    setup() { ${lib.getExe firefoxProfileSetup} --spec spec.json ${profileName}; }

    # A profile Firefox has never started.
    setup | tee report
    grep -qx 'sidebery: _execute_sidebar_action = Alt+E' report
    grep -qx 'single-file: custom-command-0 = Alt+K' report
    grep -qx 'single-file: storage profile___Default_Settings__ set' report
    grep -qx 'tubearchivist-companion: storage access set' report
    grep -q '^single-file: storage needsAbsentSecret skipped, secret unavailable: ' report
    grep -qx 'toolbar: nav-bar set' report
    grep -qx 'toolbar: unified-extensions-area set' report
    cp "$dir/extension-settings.json" settings-after-first-run
    setup > report2
    cmp settings-after-first-run "$dir/extension-settings.json"
    if grep -v -e '(unchanged)$' -e ' skipped, ' report2; then echo "second run changed something"; exit 1; fi

    ff=
    trap '[ -z "$ff" ] || kill $ff 2>/dev/null || true' EXIT
    # Starts Firefox, runs the checks with the given options and, with
    # --quit among them, waits for Firefox to exit.
    check() {
      rm -f "$dir/MarionetteActivePort"
      # System access lets Marionette run the checks in the chrome context.
      MOZ_REMOTE_ALLOW_SYSTEM_ACCESS=1 firefox-devedition --headless --no-remote --marionette \
        --profile "$dir" about:blank > firefox.log 2>&1 &
      ff=$!
      for _ in $(seq 600); do
        [ -s "$dir/MarionetteActivePort" ] && break
        kill -0 $ff || { cat firefox.log; exit 1; }
        sleep 0.2
      done
      [ -s "$dir/MarionetteActivePort" ] || { cat firefox.log; echo "Marionette did not start"; exit 1; }
      local managed=()
      for f in "$HOME"/.mozilla/managed-storage/*.json; do managed+=(--managed "$f"); done
      python3 ${./_marionette.py} "$(cat "$dir/MarionetteActivePort")" spec.json ${profileName} \
        ${
          lib.concatMapStringsSep " " (ext: "--active ${lib.escapeShellArg ext.id}") (
            lib.attrValues extensions
          )
        } \
        "''${managed[@]}" "$@" \
        || { cat firefox.log; exit 1; }
      if [[ " $* " == *" --quit "* ]]; then
        wait $ff || true
      fi
      ff=
    }

    check --quit --blank-pages --toolbar
    # Firefox has moved storage.js into IndexedDB.
    uuid=$(python3 -c '
    import json, re, sys
    for line in open(sys.argv[1]):
        m = re.match(r"user_pref\(\"extensions.webextensions.uuids\", (.*)\);$", line)
        if m:
            print(json.loads(json.loads(m.group(1)))[sys.argv[2]])
    ' "$dir/prefs.js" ${lib.escapeShellArg singleFileId})
    idb="$dir/storage/default/moz-extension+++$uuid^userContextId=4294967295"
    [ -d "$idb" ] || { echo "no IndexedDB for SingleFile at $idb"; ls "$dir/storage/default"; exit 1; }
    [ ! -e "$dir/browser-extension-data/${singleFileId}/storage.js" ] || { echo "storage.js not imported"; exit 1; }

    # A profile whose storage is already in IndexedDB.
    echo second-token > "$secrets/karakeep-token"
    setup | tee report3
    grep -qx 'single-file: storage profile___Default_Settings__ set' report3
    grep -qx 'single-file: storage rewritten from IndexedDB' report3
    grep -qx 'tubearchivist-companion: storage access set (unchanged)' report3
    # Firefox kept the layout as written.
    grep -qx 'toolbar: nav-bar set (unchanged)' report3
    grep -qx 'toolbar: unified-extensions-area set (unchanged)' report3
    grep -qx 'toolbar: TabsToolbar set (unchanged)' report3
    # A state Firefox wrote, rearranged as if by hand, and with built-in
    # buttons marked seen as by an earlier helper that marked every declared
    # widget: the helper puts the declared buttons back and unmarks them.
    python3 - "$dir/prefs.js" spec.json <<'EOF'
    import json, re, sys
    path, spec = sys.argv[1:]
    first = json.load(open(spec))["profiles"][${builtins.toJSON profileName}]["toolbar"]["nav-bar"][0]
    text = open(path).read()
    pattern = r'user_pref\("browser\.uiCustomization\.state", (".*")\);'
    state = json.loads(json.loads(re.search(pattern, text).group(1)))
    nav = state["placements"]["nav-bar"]
    nav.remove(first)
    nav.append(first)
    state["placements"]["unified-extensions-area"].reverse()
    state["seen"] += ["back-button", "downloads-button"]
    line = "user_pref(\"browser.uiCustomization.state\", %s);" % json.dumps(json.dumps(state))
    text = re.sub(pattern, lambda _: line, text)
    text, n = re.subn(r'(?m)^user_pref\("swan-lake\.profile-setup\.toolbar-seen-cleaned", true\);\n', "", text)
    assert n == 1, "no cleanup marker in prefs.js"
    open(path, "w").write(text)
    EOF
    setup | tee report3b
    grep -qx 'toolbar: nav-bar set' report3b
    grep -qx 'toolbar: unified-extensions-area set' report3b
    grep -qx 'toolbar: TabsToolbar set (unchanged)' report3b
    # Firefox has put developer-button, an API widget, back into seen too.
    grep -qx 'toolbar: dropped from seen: back-button, .*downloads-button' report3b
    [ ! -e "$idb" ] || { echo "IndexedDB of SingleFile not removed"; exit 1; }
    check --quit --toolbar --local ${lib.escapeShellArg singleFileId}=standInKept='"first-run"'
    [ -d "$idb" ] || { echo "storage.js not imported again"; exit 1; }

    setup > report4
    if grep -v -e '(unchanged)$' -e ' skipped, ' report4; then echo "run after the import changed something"; exit 1; fi
    touch $out
  ''
