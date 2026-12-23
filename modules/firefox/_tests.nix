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
        };
      }
    ];
  };
  firefoxCfg = hm.config.programs.firefox;
  profile = firefoxCfg.profiles.${profileName};
  userJs = hm.config.home.file."${firefoxCfg.profilesPath}/${profile.path}/user.js".source;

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
        commands = lib.mapAttrs (command: _: { description = command; }) profile.extensionShortcuts.${name};
      };
    in
    pkgs.runCommand "firefox-stand-in-${name}" { nativeBuildInputs = [ pkgs.zip ]; } ''
      mkdir src && cd src
      cp ${pkgs.writeText "manifest.json" (builtins.toJSON manifest)} manifest.json
      echo '<!doctype html><title>${name}</title>' > panel.html
      mkdir $out
      zip -X -q "$out/${ext.id}.xpi" manifest.json panel.html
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
    mkdir -p "$HOME"
    dir=$PWD/profile
    mkdir -p "$dir/extensions"
    cp ${userJs} "$dir/user.js"
    chmod u+w "$dir/user.js"
    cat >> "$dir/user.js" <<'EOF'
    user_pref("marionette.port", 0);
    EOF
    cp ${orgCaptureExtension}/share/mozilla/extensions/*/*.xpi "$dir/extensions/"
    for x in ${lib.escapeShellArgs standIns}; do cp "$x"/*.xpi "$dir/extensions/"; done

    jq --arg dir "$dir" '.profiles[${builtins.toJSON profileName}].dir = $dir' \
      ${firefoxCfg.profileSetupSpec} > spec.json
    ${lib.getExe firefoxProfileSetup} --spec spec.json ${profileName} | tee report
    grep -qx 'sidebery: _execute_sidebar_action = Alt+E' report
    grep -qx 'single-file: custom-command-0 = Alt+K' report
    cp "$dir/extension-settings.json" settings-after-first-run
    ${lib.getExe firefoxProfileSetup} --spec spec.json ${profileName} > report2
    cmp settings-after-first-run "$dir/extension-settings.json"
    if grep -v '(unchanged)$' report2; then echo "second run changed something"; exit 1; fi

    # System access lets Marionette run the check in the chrome context.
    MOZ_REMOTE_ALLOW_SYSTEM_ACCESS=1 firefox-devedition --headless --no-remote --marionette \
      --profile "$dir" about:blank > firefox.log 2>&1 &
    ff=$!
    trap 'kill $ff 2>/dev/null || true' EXIT
    for _ in $(seq 600); do
      [ -s "$dir/MarionetteActivePort" ] && break
      kill -0 $ff || { cat firefox.log; exit 1; }
      sleep 0.2
    done
    [ -s "$dir/MarionetteActivePort" ] || { cat firefox.log; echo "Marionette did not start"; exit 1; }
    python3 ${./_marionette_shortcuts.py} "$(cat "$dir/MarionetteActivePort")" spec.json ${profileName} \
      ${lib.escapeShellArgs (lib.mapAttrsToList (_: ext: ext.id) extensions)} \
      || { cat firefox.log; exit 1; }
    touch $out
  ''
