{ inputs, self, ... }:
{
  imports = [ inputs.home-manager.flakeModules.home-manager ];

  # Separate herdr-app instances, e.g.
  #
  #   programs.herdr-app.instances.sl = "Swan Lake";
  #
  # installs `herdr-sl`, a "Herdr (Swan Lake)" desktop entry, and keeps that
  # instance's home in ~/.config/herdrs/sl.
  # It also talks to its own herdr-core (HC_SESSION=sl: socket
  # $XDG_RUNTIME_DIR/herdr-core/sl.sock, state ~/.local/state/herdr-core/sl),
  # since spaces, tabs, terminals and machines live in the core, not the app
  # home; HERDR_APP_HOME alone only separates settings/keys/layouts.
  #
  # Look and code are shared: each home's mods/, themes/ and layouts/ is a
  # symlink into one shared directory (~/.config/herdrs/shared by default),
  # and `settings` optionally links every home's settings.json to a single
  # file in a mutable checkout (home.localCheckoutLinks). The rest of a home
  # (view.json, window.json, shared.json, data/, installed.json, the control
  # socket, ...) is per-window state and stays separate; one home is one
  # running window. layouts/.state (splitter sizes, picked panels) lives in
  # layouts/ and so is shared too.
  #
  # `ui.enable` adds the swan-lake UI from ./_ui (mods, a `main-hosts` layout
  # and keys.json; see the option), from the store or, with `ui.checkout`, linked
  # from a mutable swan-lake-common checkout so edits apply live. Its host-spaces
  # mod titles the window "Herdr (<Title>)" from each home's window-title.txt.
  #
  # Double-click word selection splits only at whitespace and `wordSeparators`,
  # so refs such as nixos-config#419, foo.nix:42 or $VAR select whole; the
  # default package is patched (./word-separators.patch) to read them from the
  # wrapper's HERDR_APP_WORD_SEPARATORS.
  #
  # The default package also carries ./link-hints.patch, applied after it:
  # branch sl-394-link-hints of herdr-app on the pinned version's tag, exported
  # with `git format-patch`. It adds only mod API (ADR-0011 in the tracker):
  # links() and setTerminalHints() from herdrdev/herdr-app#1151, and our
  # terminal.open_link command; its last two commits draw setTerminalHints'
  # labels as bordered badges over a faded terminal, with the letters drawn
  # smaller to fit inside them. The ui's link-hints mod builds
  # keyboard link hints on it.
  #
  # Instance homes, core state and the shared directory are persisted under
  # impermanence.
  flake.homeModules.herdr-app =
    {
      config,
      lib,
      options,
      pkgs,
      ...
    }:
    let
      cfg = config.programs.herdr-app;
      inherit (lib) mkOption types;

      validName = n: builtins.match "[A-Za-z0-9][A-Za-z0-9._-]*" n != null;
      relHome = name: ".config/herdrs/${name}";
      relCoreState = name: ".local/state/herdr-core/${name}";
      sharedDirs = [
        "mods"
        "themes"
        "layouts"
      ];
      absShared = "${config.home.homeDirectory}/${cfg.sharedDirectory}";
      nested = a: b: a == b || lib.hasPrefix "${a}/" b || lib.hasPrefix "${b}/" a;
      # Run by every wrapper, so the links never dangle. Not an activation
      # step: a newly persisted directory is bind-mounted after Home Manager
      # activation, hiding anything activation created there. A failure is
      # left for the app to report.
      mkShared = "mkdir -p ${lib.escapeShellArgs (map (d: "${absShared}/${d}") sharedDirs)} || true";

      # programs.herdr-app.ui: the files under ./_ui, as home-relative target ->
      # { src (relative to _ui), type }. Mods and the layout go to the shared
      # directory (every instance links to it), keys.json into each instance.
      uiDir = ./_ui;
      uiCheckoutDir = "modules/herdr-app/_ui";
      uiMods = [
        "tmux-prefix"
        "last-tab"
        "host-spaces"
        "host-agents"
        "host-tabs"
        "host-picker"
        "keys-help"
        "swl-links"
        "open-file-link"
        "link-hints"
        "link-hints-copy"
      ];
      # Mods with terminal link rules (mod.json link_handlers, code in link.js).
      # herdr-app imports link.js through a module resolver that refuses files
      # resolving outside the mod folder, so these are one link to the whole
      # folder. The others (main.js is read directly) stay real folders of
      # per-file links, where the app writes its type declarations.
      uiLinkMods = lib.filter (m: lib.importJSON (uiDir + "/mods/${m}/mod.json") ? link_handlers) uiMods;
      uiLinks =
        lib.listToAttrs (
          map (
            m:
            lib.nameValuePair "${cfg.sharedDirectory}/mods/${m}" {
              src = "mods/${m}";
              type = if lib.elem m uiLinkMods then "directory-link" else "directory";
            }
          ) uiMods
        )
        // {
          "${cfg.sharedDirectory}/layouts/${uiLayout}.json" = {
            src = "layouts/${uiLayout}.json";
            type = "file";
          };
        }
        // lib.optionalAttrs cfg.ui.keys (
          lib.genAttrs' (lib.attrNames cfg.instances) (
            name:
            lib.nameValuePair "${relHome name}/keys.json" {
              src = "keys.json";
              type = "file";
            }
          )
        );
      uiLayout = "main-hosts";
      hostTagsJson = builtins.toJSON {
        hosts = lib.mapAttrs (
          _: t: if builtins.isString t then { alias = t; } else lib.filterAttrs (_: v: v != null) t
        ) cfg.ui.hostTags;
      };

      wordSeparatorsArgs = lib.optionals (cfg.wordSeparators != null) [
        "--set"
        "HERDR_APP_WORD_SEPARATORS"
        cfg.wordSeparators
      ];

      mkInstance =
        name: title:
        let
          bin = "herdr-${name}";
          desktop = pkgs.makeDesktopItem {
            name = bin;
            desktopName = "Herdr (${title})";
            comment = "Terminals and coding agents that keep running";
            exec = bin;
            icon = "herdr-app";
            terminal = false;
            categories = [ "Development" ];
            # Matches the Wayland app-id set through HERDR_APP_ID below, so
            # each instance's windows group under its own entry.
            startupWMClass = bin;
          };
        in
        pkgs.runCommand bin
          {
            nativeBuildInputs = [ pkgs.makeWrapper ];
            meta.mainProgram = bin;
          }
          ''
            makeWrapper ${lib.getExe cfg.package} "$out/bin/${bin}" \
              --set HERDR_APP_HOME ${lib.escapeShellArg "${config.home.homeDirectory}/${relHome name}"} \
              --set HERDR_APP_ID ${lib.escapeShellArg bin} \
              --set HC_SESSION ${lib.escapeShellArg name} \
              ${lib.escapeShellArgs wordSeparatorsArgs} \
              --run ${lib.escapeShellArg mkShared}
            install -Dm444 ${desktop}/share/applications/${bin}.desktop \
              "$out/share/applications/${bin}.desktop"
            # The entry's icon, for when the plain app is not installed too.
            # Identical content, so no buildEnv collision when it is.
            install -Dm444 ${cfg.package}/share/icons/hicolor/scalable/apps/herdr-app.svg \
              "$out/share/icons/hicolor/scalable/apps/herdr-app.svg"
          '';
    in
    {
      key = "swan-lake-common.modules.home.herdr-app";

      # Backs `settings`; same module path as a direct import, so deduplicated.
      imports = [ self.homeModules.local-checkout-links ];

      options.programs.herdr-app = {
        package = mkOption {
          type = types.package;
          default = pkgs.llm-agents.herdr-app.overrideAttrs (old: {
            patches = (old.patches or [ ]) ++ [
              ./word-separators.patch
              ./link-hints.patch
            ];
          });
          defaultText = lib.literalExpression "pkgs.llm-agents.herdr-app with ./word-separators.patch and ./link-hints.patch";
          description = ''
            herdr-app package the instances wrap. `wordSeparators` only works
            with a package carrying ./word-separators.patch, the ui's
            link-hints mod only with one carrying ./link-hints.patch.
          '';
        };
        wordSeparators = mkOption {
          type = types.nullOr types.str;
          default = "'\"`()[]{}<>,;|│";
          example = "'\"()[]{}<>";
          description = ''
            Characters that end a word for double-click selection (and the
            `terminal.select` word mode), passed to each instance as
            `HERDR_APP_WORD_SEPARATORS`; space, tab and NUL always separate.
            The default keeps refs and paths such as `nixos-config#419`,
            `owner/repo#12`, `foo.nix:42`, `user@host` and `$VAR` whole, and
            leaves quotes, brackets, `,` `;` `|` and the `│` box border out of
            a selected word. `null`: Ghostty's defaults, which also split at
            `:` and `$`.
          '';
        };
        instances = mkOption {
          type = types.attrsOf types.nonEmptyStr;
          default = { };
          example = {
            sl = "Swan Lake";
          };
          description = ''
            Instance name to desktop title. Each `<name> = "<Title>"` gets a
            `herdr-<name>` binary with `HERDR_APP_HOME=~/.config/herdrs/<name>`,
            its own herdr-core session (`HC_SESSION=<name>`), and a desktop
            entry titled `Herdr (<Title>)`. With `ui.enable`, its window is
            titled so too (set by the host-spaces mod from the instance's
            window-title.txt).
          '';
        };
        sharedDirectory = mkOption {
          type = types.str;
          default = ".config/herdrs/shared";
          description = ''
            Home-relative directory holding the `mods/`, `themes/` and
            `layouts/` every instance home links to. Created by each instance wrapper;
            the app fills in its shipped mods and layouts on start.
          '';
        };
        ui = {
          enable = lib.mkEnableOption ''
            the swan-lake Herdr UI, shared by every instance: a `main-hosts`
            layout (Herdr's main, with host-spaces, host-agents and host-tabs:
            a colored [alias] of each space's and agent's machine, an overview of
            every space's tabs, unread agents, numbers while the prefix is open),
            a Ctrl+O prefix with nested keymaps and repeat maps (tmux-prefix,
            last-tab), a fuzzy go-to (host-picker), one list of every key
            (keys-help), and Ctrl-clicks on directory links (`file://` with
            `#cd` or `#tab`, as swl prints for its workspaces) that change the
            clicked shell into the directory or open a tab there (swl-links),
            and Ctrl-clicks on other file links and paths, handed to the
            `open-file-link` command when common's Emacs module installs it:
            text files and directories open in Emacs (open-file-link), from a
            terminal on another machine over TRAMP, when the link points at
            that machine; and foot-style link hints (link-hints): Ctrl+Shift+O
            labels every link on the focused terminal's screen and typing a
            label opens it as a Ctrl-click would, Ctrl+Shift+Y copies its
            target instead.
            Switch to it once per instance:
            `herdr-<name> do layout.switch --name main-hosts`
          '';
          checkout = mkOption {
            type = types.nullOr types.str;
            default = null;
            example = "swan-lake-common";
            description = ''
              Name in `home.localCheckoutLinks.checkouts` of a swan-lake-common
              checkout to link the UI files from (edits show at once; a file
              added to a mod needs an activation). `null`: from the store.
            '';
          };
          keys = mkOption {
            type = types.bool;
            default = true;
            description = ''
              Also link the UI's keys.json into every instance: only Ctrl+O, the
              clipboard keys and the link hint keys (Ctrl+Shift+O open,
              Ctrl+Shift+Y copy) stay outside the prefix, so terminals get
              everything else. Replaces Herdr's default keys.
            '';
          };
          hostTags = mkOption {
            type = types.attrsOf (
              types.either types.nonEmptyStr (
                types.submodule {
                  options = {
                    alias = mkOption {
                      type = types.nonEmptyStr;
                      description = "Shown as [alias].";
                    };
                    color = mkOption {
                      type = types.nullOr types.str;
                      default = null;
                      description = "A theme color name (ansi1..ansi15, accent, ...) or #rrggbb; null: picked from the name.";
                    };
                  };
                }
              )
            );
            default = { };
            example = {
              local = {
                alias = "local";
                color = "ansi2";
              };
              my-long-dev-vm-name = "dev";
            };
            description = ''
              Host tags, written to each instance's host-tags.json. Keys: Herdr's
              machine name (`hc machine ls`), that machine's host, or `local`
              for this computer. A string is only the alias. A machine not listed
              shows its own name.
            '';
          };
        };

        settings = mkOption {
          default = null;
          description = ''
            Link every instance's `settings.json` (fonts, zoom, sounds,
            appearance) to one file in a mutable checkout, through
            `home.localCheckoutLinks.files`. `null` leaves each instance's
            settings its own.
          '';
          example = lib.literalExpression ''
            {
              checkout = "nixos-config";
              source = "files/herdr-app/settings.json";
              fallback = ./settings.json;
            }
          '';
          type = types.nullOr (
            types.submodule {
              options = {
                checkout = mkOption {
                  type = types.str;
                  description = "Name in `home.localCheckoutLinks.checkouts`.";
                };
                source = mkOption {
                  type = types.str;
                  description = "Path of settings.json within the checkout.";
                };
                fallback = mkOption {
                  type = types.path;
                  description = "Immutable settings.json used when the checkout is absent.";
                };
              };
            }
          );
        };
      };

      config = lib.mkIf (cfg.instances != { }) (
        lib.mkMerge [
          {
            assertions =
              lib.mapAttrsToList (name: _: {
                assertion = validName name;
                message = "programs.herdr-app.instances.${name}: name must match [A-Za-z0-9][A-Za-z0-9._-]*";
              }) cfg.instances
              ++ [
                {
                  assertion = lib.all (name: !nested cfg.sharedDirectory (relHome name)) (
                    lib.attrNames cfg.instances
                  );
                  message = "programs.herdr-app.sharedDirectory must not be, contain or sit inside an instance home.";
                }
              ];

            home.packages = lib.mapAttrsToList mkInstance cfg.instances;

            home.file = lib.listToAttrs (
              lib.concatMap (
                name:
                map (dir: {
                  name = "${relHome name}/${dir}";
                  value.source = config.lib.file.mkOutOfStoreSymlink "${absShared}/${dir}";
                }) sharedDirs
              ) (lib.attrNames cfg.instances)
            );

            home.localCheckoutLinks.files = lib.mkIf (cfg.settings != null) (
              lib.genAttrs' (lib.attrNames cfg.instances) (
                name:
                lib.nameValuePair "${relHome name}/settings.json" {
                  inherit (cfg.settings) checkout source fallback;
                }
              )
            );
          }

          (lib.mkIf cfg.ui.enable {
            home.file = lib.mkMerge [
              (lib.genAttrs' (lib.attrNames cfg.instances) (
                name: lib.nameValuePair "${relHome name}/host-tags.json" { text = hostTagsJson; }
              ))
              (lib.mapAttrs' (
                name: title: lib.nameValuePair "${relHome name}/window-title.txt" { text = "Herdr (${title})"; }
              ) cfg.instances)
              (lib.mkIf (cfg.ui.checkout == null) (
                lib.mapAttrs (_: l: {
                  source = uiDir + "/${l.src}";
                  recursive = l.type == "directory";
                }) uiLinks
              ))
            ];
            # Link mods used to be real folders of per-file links, which would
            # block their folder link. Such a folder holding only symlinks is
            # removed. One holding anything else is left for Home Manager to
            # report (or local-checkout-links to trash) as a conflict: the app
            # writes its type declarations only into mods with a main.js.
            # A dry run removes nothing, so in store mode the first upgrade's
            # dry run reports the old folder as a file that would be clobbered.
            # The step runs before writeBoundary because the checks it precedes
            # would otherwise fail on the old folder.
            home.activation.herdrAppLinkModFolders =
              lib.hm.dag.entryBefore [ "checkLinkTargets" "checkLocalCheckoutLinks" ]
                ''
                  for dir in ${lib.escapeShellArgs (map (m: "${absShared}/mods/${m}") uiLinkMods)}; do
                    if [[ -d $dir && ! -L $dir ]]; then
                      notLinks=$(find "$dir" -mindepth 1 ! -type l -print -quit)
                      if [[ -z $notLinks ]]; then
                        verboseEcho "Removing $dir, a folder of per-file links"
                        run find "$dir" -mindepth 1 -maxdepth 1 -type l -delete
                        run rmdir "$dir"
                      fi
                    fi
                  done
                '';
            home.localCheckoutLinks.files = lib.mkIf (cfg.ui.checkout != null) (
              lib.mapAttrs (_: l: {
                inherit (l) type;
                checkout = cfg.ui.checkout;
                source = "${uiCheckoutDir}/${l.src}";
                fallback = uiDir + "/${l.src}";
              }) uiLinks
            );
          })

          (lib.optionalAttrs (options ? impermanence) {
            impermanence.persist-directories =
              lib.concatMap (name: [
                (relHome name)
                (relCoreState name)
              ]) (lib.attrNames cfg.instances)
              ++ [ cfg.sharedDirectory ];
          })
        ]
      );
    };

  perSystem =
    { pkgs, ... }:
    {
      ciMatrixSystems = [ "test-herdr-app-instances" ];
      tests.herdr-app-instances = import ./_tests.nix {
        inherit pkgs inputs;
        module = self.homeModules.herdr-app;
      };
    };
}
