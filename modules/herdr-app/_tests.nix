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

  defaultPatches = plain.options.programs.herdr-app.package.default.patches;
  keysJson = builtins.fromJSON (builtins.readFile ./_ui/keys.json);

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
  viewMods = lib.subtractLists linkMods uiModDirs;

  # The step removing a link mod's old folder of per-file links, run against
  # a scratch home below.
  linkModFolders = withUi.config.home.activation.herdrAppLinkModFolders;

  expect = cond: msg: lib.assertMsg cond "herdr-app test: ${msg}";
in
assert expect (
  lib.sublist (lib.length defaultPatches - 2) 2 defaultPatches == [
    ./word-separators.patch
    ./link-hints.patch
  ]
) "the default package carries the word separators patch, then the link hints patch";
assert expect (
  lib.all
    (
      section:
      keysJson.${section}."ctrl-shift-o" == "mod.open:link-hints"
      && keysJson.${section}."ctrl-shift-y" == "mod.open:link-hints-copy"
    )
    [
      "global"
      "terminal"
    ]
  && lib.elem "link-hints" uiModDirs
  && lib.elem "link-hints-copy" uiModDirs
) "keys.json opens link hints with Ctrl+Shift+O (open) and Ctrl+Shift+Y (copy), in terminals too";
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
assert expect
  (
    lib.all (m: uiFiles.".config/herdrs/shared/mods/${m}".recursive or false) viewMods
    && lib.all (
      m:
      uiFiles ? ".config/herdrs/shared/mods/${m}" && !uiFiles.".config/herdrs/shared/mods/${m}".recursive
    ) linkMods
    && uiFiles ? ".config/herdrs/shared/layouts/main-hosts.json"
    && uiFiles ? ".config/herdrs/sl/keys.json"
  )
  "ui ships every mod under _ui/mods (link mods as one folder link, the rest as real folders), the layout and keys.json";
assert expect (
  linkModFolders.before == [
    "checkLinkTargets"
    "checkLocalCheckoutLinks"
  ]
  && lib.all (
    m: lib.hasInfix "/home/tester/.config/herdrs/shared/mods/${m}" linkModFolders.data
  ) linkMods
  && lib.all (m: !lib.hasInfix "/mods/${m}" linkModFolders.data) viewMods
  && withUiCheckout.config.home.activation ? herdrAppLinkModFolders
  && !(plain.config.home.activation ? herdrAppLinkModFolders)
) "with the ui, old per-file link folders of link mods are removed before links are checked";
assert expect (
  lib.elem "swl-links" linkMods
  && lib.sort lib.lessThan layoutLinkMods == linkMods
  && lib.all (m: builtins.pathExists (./_ui/mods + "/${m}/link.js")) linkMods
  && lib.all (m: (modJson m).link_handlers != [ ]) linkMods
) "the layout turns on every mod with link rules (swl-links among them), each with a link.js";
assert expect (
  lib.elem "open-file-link" linkMods && lib.last layoutLinkMods == "open-file-link"
) "open-file-link, which takes every file link, is the layout's last link handler";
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
      type = if lib.elem m linkMods then "directory-link" else "directory";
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
pkgs.runCommand "herdr-app-instances" { nativeBuildInputs = [ pkgs.nodejs ]; } ''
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
  for m in ${lib.escapeShellArgs viewMods}; do
    [ -d "$u/.config/herdrs/shared/mods/$m" ] && [ ! -L "$u/.config/herdrs/shared/mods/$m" ] || { echo "mod $m is not a real folder"; exit 1; }
  done
  for m in ${lib.escapeShellArgs linkMods}; do
    # herdr-app imports link.js only from within the canonical mod folder.
    [ -L "$u/.config/herdrs/shared/mods/$m" ] && [ -f "$(readlink -f "$u/.config/herdrs/shared/mods/$m")/link.js" ] \
      || { echo "mod $m is not a link to a folder with link.js"; exit 1; }
  done
  for m in ${lib.escapeShellArgs uiModDirs}; do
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

  # open-file-link's handleLink, against a stand-in for herdr's module.
  t=$TMPDIR/open-file-link
  mkdir -p "$t/node_modules/herdr"
  cp ${./_ui/mods/open-file-link/link.js} "$t/link.js"
  cp ${./_open-file-link-test.mjs} "$t/test.mjs"
  echo '{"type": "module"}' > "$t/package.json"
  echo '{"type": "module", "main": "index.js"}' > "$t/node_modules/herdr/package.json"
  cat > "$t/node_modules/herdr/index.js" <<'EOF'
  const herdr = (globalThis.herdrStub = {});
  export const checking = () => herdr.checking;
  export const exec = (...args) => herdr.exec(...args);
  export const hc = (...args) => herdr.hc(...args);
  export const notify = (n) => herdr.notes.push(n);
  EOF
  node "$t/test.mjs"

  # swl-links' handleLink and link rules, against a stand-in for herdr's module.
  t=$TMPDIR/swl-links
  mkdir -p "$t/node_modules/herdr"
  cp ${./_ui/mods/swl-links/link.js} "$t/link.js"
  cp ${./_ui/mods/swl-links/mod.json} "$t/mod.json"
  cp ${./_swl-links-test.mjs} "$t/test.mjs"
  echo '{"type": "module"}' > "$t/package.json"
  echo '{"type": "module", "main": "index.js"}' > "$t/node_modules/herdr/package.json"
  cat > "$t/node_modules/herdr/index.js" <<'EOF'
  const herdr = (globalThis.herdrStub = {});
  export const checking = () => herdr.checking;
  export const exec = (...args) => herdr.exec(...args);
  export const hc = (...args) => herdr.hc(...args);
  export const notify = (n) => herdr.notes.push(n);
  export const panes = () => herdr.panes;
  export const run = (...args) => herdr.run(...args);
  export const terminals = () => herdr.terminals;
  EOF
  node "$t/test.mjs"

  # host-spaces' moving of a tab to another space: where a drop lands, which
  # tabs can move, and its runner against a stand-in herdr-app (the test
  # writes stand-ins for the modules main.js imports).
  t=$TMPDIR/host-spaces
  mkdir -p "$t"
  cp ${./_ui/mods/host-spaces/main.js} "$t/main.js"
  cp ${./_host-spaces-test.mjs} "$t/test.mjs"
  cp ${./_host-spaces-fake-app.mjs} "$t/fake-app.mjs"
  node "$t/test.mjs"

  # The link mod folder step, in a scratch home: a folder of only links goes,
  # one with a user's file stays, a link or a missing folder is left alone,
  # and a dry run changes nothing.
  h=$TMPDIR/home
  mods=$h/.config/herdrs/shared/mods
  sed "s|/home/tester/|$h/|g" ${pkgs.writeText "link-mod-folders" linkModFolders.data} > step.sh
  run() { if [[ -v DRY_RUN ]]; then echo "$@"; else "$@"; fi; }
  verboseEcho() { :; }
  old() { rm -rf "$mods"; mkdir -p "$mods/$1"; ln -s /nix/store/x-link.js "$mods/$1/link.js"; ln -s /nix/store/x-mod.json "$mods/$1/mod.json"; }
  for m in ${lib.escapeShellArgs linkMods}; do
    old "$m"
    DRY_RUN=1 source ./step.sh > dry.log
    [ -L "$mods/$m/link.js" ] && grep -q "rmdir $mods/$m" dry.log || { echo "dry run removed $m"; exit 1; }
    source ./step.sh
    [ ! -e "$mods/$m" ] && [ ! -L "$mods/$m" ] || { echo "old folder of $m kept"; exit 1; }
    old "$m"
    echo mine > "$mods/$m/notes.txt"
    source ./step.sh
    [ "$(cat "$mods/$m/notes.txt")" = mine ] && [ -L "$mods/$m/link.js" ] || { echo "user file in $m not kept"; exit 1; }
    rm -rf "$mods"; mkdir -p "$mods/$m.real"; ln -s "$m.real" "$mods/$m"
    source ./step.sh
    [ -L "$mods/$m" ] && [ -d "$mods/$m.real" ] || { echo "folder link of $m touched"; exit 1; }
    rm -rf "$mods"
    source ./step.sh
  done
  touch $out
''
