{
  pkgs,
  inputs,
  module,
}:
let
  inherit (pkgs) lib;

  # Prints the env the wrapper sets; stands in for the real (heavy) app.
  stub = pkgs.runCommand "herdr-app-stub" { meta.mainProgram = "herdr-app"; } ''
    mkdir -p $out/bin $out/share/icons/hicolor/scalable/apps
    cat > $out/bin/herdr-app <<'EOF'
    #!${pkgs.runtimeShell}
    echo "$HERDR_APP_HOME|$HERDR_APP_ID|$HC_SESSION"
    echo "''${HERDR_APP_WORD_SEPARATORS-unset}"
    EOF
    chmod +x $out/bin/herdr-app
    echo '<svg/>' > $out/share/icons/hicolor/scalable/apps/herdr-app.svg
  '';

  hm =
    extra:
    inputs.home-manager.lib.homeManagerConfiguration {
      inherit pkgs;
      modules = [
        module
        {
          home.username = "tester";
          home.homeDirectory = "/home/tester";
          home.stateVersion = "26.05";
          programs.man.enable = false;
          programs.herdr-app.package = stub;
          programs.herdr-app.instances.sl = "Swan Lake";
        }
        extra
      ];
    };

  # Same shape as nixos-config's per-user impermanence options.
  impermanenceStub = {
    options.impermanence.persist-directories = lib.mkOption {
      type = with lib.types; listOf str;
      default = [ ];
    };
  };

  plain = hm { };
  persisted = hm impermanenceStub;
  upstreamSeparators = hm { programs.herdr-app.wordSeparators = null; };
  fails = extra: !(builtins.tryEval (hm extra).activationPackage.drvPath).success;

  settingsFallback = pkgs.writeText "settings.json" ''{"font_size": 22}'';
  withSettings = hm {
    programs.herdr-app.instances.bk = "BK";
    home.localCheckoutLinks.checkouts.cfg = "/home/tester/cfg";
    programs.herdr-app.settings = {
      checkout = "cfg";
      source = "herdr/settings.json";
      fallback = settingsFallback;
    };
  };
  settingsLinks = withSettings.config.home.localCheckoutLinks.files;

  uiModDirs = lib.attrNames (lib.filterAttrs (_: t: t == "directory") (builtins.readDir ./_ui/mods));
  withUi = hm {
    programs.herdr-app.instances.bk = "BK";
    programs.herdr-app.ui = {
      enable = true;
      hostTags = {
        local = {
          alias = "local";
          color = "ansi2";
        };
        db3.alias = "db";
        vps = "v";
      };
    };
  };
  uiFiles = withUi.config.home.file;

  # Mods with terminal link rules (mod.json link_handlers, code in link.js),
  # and the ones the shipped layout turns on (its root link_handlers).
  modJson = m: builtins.fromJSON (builtins.readFile (./_ui/mods + "/${m}/mod.json"));
  linkMods = lib.filter (m: modJson m ? link_handlers) uiModDirs;
  layoutLinkMods =
    (builtins.fromJSON (builtins.readFile ./_ui/layouts/main-hosts.json)).link_handlers or [ ];

  # A block copied into several mods (a mod can't import outside its folder),
  # between "// ---- <name>" and "// ---- end <name> ----": exactly once in
  # each, and the same everywhere.
  sharedBlock =
    name: mods:
    let
      blockOf =
        m:
        let
          parts = lib.splitString "// ---- ${name}" (builtins.readFile (./_ui/mods + "/${m}/main.js"));
          rest = lib.splitString "// ---- end ${name} ----" (lib.last parts);
        in
        if lib.length parts == 2 && lib.length rest == 2 then lib.head rest else null;
      blocks = map blockOf mods;
    in
    lib.all (b: b != null && b == lib.head blocks) blocks;
  withUiCheckout = hm {
    home.localCheckoutLinks.checkouts.common = "/home/tester/common";
    programs.herdr-app.ui = {
      enable = true;
      checkout = "common";
      keys = false;
    };
  };
  uiCheckoutLinks = withUiCheckout.config.home.localCheckoutLinks.files;

  expect = cond: msg: lib.assertMsg cond "herdr-app test: ${msg}";
in
assert expect
  (lib.elem ./word-separators.patch plain.options.programs.herdr-app.package.default.patches)
  "the default package carries the word separators patch";
assert expect (
  persisted.config.impermanence.persist-directories == [
    ".config/herdrs/sl"
    ".local/state/herdr-core/sl"
    ".config/herdrs/shared"
  ]
) "instance home, core state and shared directory are persisted";
assert expect (fails {
  programs.herdr-app.instances."-x" = "X";
}) "invalid instance name is rejected";
assert expect (fails {
  programs.herdr-app.sharedDirectory = ".config/herdrs/sl/x";
}) "shared directory inside an instance home is rejected";
assert expect (
  plain.config.home.localCheckoutLinks.files == { }
) "settings stay per instance by default";
assert expect (
  lib.attrNames settingsLinks == [
    ".config/herdrs/bk/settings.json"
    ".config/herdrs/sl/settings.json"
  ]
  && settingsLinks.".config/herdrs/sl/settings.json".source == "herdr/settings.json"
  && settingsLinks.".config/herdrs/sl/settings.json".checkout == "cfg"
) "every instance's settings.json links to the shared checkout file";
assert expect (
  lib.all (m: uiFiles.".config/herdrs/shared/mods/${m}".recursive or false) uiModDirs
  && uiFiles ? ".config/herdrs/shared/layouts/main-hosts.json"
  && uiFiles ? ".config/herdrs/sl/keys.json"
) "ui ships every mod under _ui/mods (as real folders), the layout and keys.json";
assert expect (
  lib.elem "swl-links" linkMods
  && lib.sort lib.lessThan layoutLinkMods == linkMods
  && lib.all (m: builtins.pathExists (./_ui/mods + "/${m}/link.js")) linkMods
  && lib.all (m: (modJson m).link_handlers != [ ]) linkMods
) "the layout turns on every mod with link rules (swl-links among them), each with a link.js";
assert expect (
  builtins.fromJSON uiFiles.".config/herdrs/sl/host-tags.json".text == {
    hosts = {
      local = {
        alias = "local";
        color = "ansi2";
      };
      db3.alias = "db";
      vps.alias = "v";
    };
  }
) "host tags are written per instance, strings as aliases, unset colors left out";
assert expect (
  uiFiles.".config/herdrs/sl/window-title.txt".text == "Herdr (Swan Lake)"
  && uiFiles.".config/herdrs/bk/window-title.txt".text == "Herdr (BK)"
) "each instance's window title is written to its home";
assert expect (
  lib.all (
    m:
    removeAttrs uiCheckoutLinks.".config/herdrs/shared/mods/${m}" [ "enable" ] == {
      checkout = "common";
      source = "modules/herdr-app/_ui/mods/${m}";
      fallback = ./_ui/mods + "/${m}";
      type = "directory";
    }
  ) uiModDirs
  && !(uiCheckoutLinks ? ".config/herdrs/sl/keys.json")
  && !(withUiCheckout.config.home.file ? ".config/herdrs/shared/mods/host-spaces")
  && withUiCheckout.config.home.file ? ".config/herdrs/sl/host-tags.json"
) "with a checkout, the ui links from it (keys only when asked), host tags stay generated";
assert expect (
  !(plain.config.home.file ? ".config/herdrs/sl/host-tags.json")
  && !(plain.config.home.file ? ".config/herdrs/sl/window-title.txt")
) "no ui unless enabled";
assert expect (sharedBlock "host tags" [
  "host-spaces"
  "host-picker"
  "host-agents"
]) "the host tags block is the same in every mod that has it";
assert expect (sharedBlock "background runs" [
  "host-tabs"
  "host-agents"
  "host-spaces"
]) "the background runs block is the same in every mod that has it";
pkgs.runCommand "herdr-app-instances" { } ''
  p=${plain.config.home.path}
  out_=$("$p/bin/herdr-sl")
  [ "$out_" = ${lib.escapeShellArg "/home/tester/.config/herdrs/sl|herdr-sl|sl\n'\"`()[]{}<>,;|│"} ] || { echo "env: $out_"; exit 1; }
  out_=$(${withSettings.config.home.path}/bin/herdr-bk)
  [ "$(head -1 <<<"$out_")" = "/home/tester/.config/herdrs/bk|herdr-bk|bk" ] || { echo "env: $out_"; exit 1; }
  out_=$(${upstreamSeparators.config.home.path}/bin/herdr-sl)
  [ "$(tail -1 <<<"$out_")" = unset ] || { echo "env: $out_"; exit 1; }
  d="$p/share/applications/herdr-sl.desktop"
  grep -qx 'Name=Herdr (Swan Lake)' "$d"
  grep -qx 'Exec=herdr-sl' "$d"
  grep -qx 'StartupWMClass=herdr-sl' "$d"
  grep -qx 'Icon=herdr-app' "$d"
  [ -e "$p/share/icons/hicolor/scalable/apps/herdr-app.svg" ]
  f=${plain.config.home-files}
  for d in mods themes layouts; do
    t=$(readlink "$(readlink "$f/.config/herdrs/sl/$d")")
    [ "$t" = "/home/tester/.config/herdrs/shared/$d" ] || { echo "$d -> $t"; exit 1; }
  done
  grep -qx 'mkdir -p /home/tester/.config/herdrs/shared/mods /home/tester/.config/herdrs/shared/themes /home/tester/.config/herdrs/shared/layouts || true' "$(readlink -f "$p/bin/herdr-sl")"
  # Builds the local-checkout-links manifest (fallback validation) too.
  [ -e ${withSettings.activationPackage}/activate ]
  [ -e ${withUiCheckout.activationPackage}/activate ]
  u=${withUi.config.home-files}
  for m in ${lib.escapeShellArgs uiModDirs}; do
    [ -d "$u/.config/herdrs/shared/mods/$m" ] && [ ! -L "$u/.config/herdrs/shared/mods/$m" ] || { echo "mod $m is not a real folder"; exit 1; }
    # A view (main.js) or a link handler (link.js).
    { [ -e "$u/.config/herdrs/shared/mods/$m/main.js" ] || [ -e "$u/.config/herdrs/shared/mods/$m/link.js" ]; } && [ -e "$u/.config/herdrs/shared/mods/$m/mod.json" ] \
      || { echo "mod $m: no main.js or link.js, or no mod.json"; exit 1; }
  done
  [ -e "$u/.config/herdrs/shared/layouts/main-hosts.json" ]
  for m in ${lib.escapeShellArgs linkMods}; do
    grep -Eq 'export (async )?function handleLink|export const handleLink' "$u/.config/herdrs/shared/mods/$m/link.js" \
      || { echo "mod $m: link.js exports no handleLink"; exit 1; }
  done
  grep -q '"mod:tmux-prefix"' "$u/.config/herdrs/sl/keys.json"
  [ "$(cat "$u/.config/herdrs/sl/window-title.txt")" = "Herdr (Swan Lake)" ]
  [ "$(cat "$u/.config/herdrs/bk/window-title.txt")" = "Herdr (BK)" ]
  # The mod that sets the title reads that file.
  grep -q 'const TITLE_FILE = "window-title.txt";' "$u/.config/herdrs/shared/mods/host-spaces/main.js"
  touch $out
''
