{
  self,
  inputs,
  lib,
  config,
  ...
}:
let
  # The overlay needs `bleeding` from common's configured-pkgs. A consumer that
  # already applied an overlay providing my-emacs keeps its own package set.
  withMyEmacs = pkgs: if pkgs ? my-emacs then pkgs else pkgs.extend self.overlays.my-emacs;

  # Force GTK's GL renderer: with partial repaints it reuses its own
  # buffers, while the shm path copies the whole previous frame whenever
  # the compositor still holds the last one.
  pgtkDamageEnvironment = {
    GDK_GL = "always";
  };

  # The types the open-file-link desktop entry claims and is the default
  # application for. Each must be one open-file-link sends to Emacs (text/*
  # but text/html, its application/* list, inode/directory), or xdg-open and
  # the script would hand the file back and forth; the open-file-link
  # package's check tests that.
  openFileLinkMimeTypes = [
    "inode/directory"
    "text/plain"
    "text/markdown"
    "text/x-markdown"
    "text/org"
    "text/x-org"
    "text/x-log"
    "text/csv"
    "text/tab-separated-values"
    "text/x-patch"
    "text/x-diff"
    "text/css"
    "text/x-scss"
    "text/javascript"
    "text/x-python"
    "text/x-python3"
    "text/x-csrc"
    "text/x-chdr"
    "text/x-c++src"
    "text/x-c++hdr"
    "text/x-java"
    "text/x-go"
    "text/rust"
    "text/x-rust"
    "text/x-haskell"
    "text/x-lua"
    "text/x-nix"
    "text/x-shellscript"
    "text/x-makefile"
    "text/x-cmake"
    "text/x-dockerfile"
    "text/x-tex"
    "text/x-bibtex"
    "text/x-emacs-lisp"
    "text/x-common-lisp"
    "text/x-scheme"
    "text/x-erlang"
    "text/x-elixir"
    "text/x-ocaml"
    "text/x-kotlin"
    "text/x-scala"
    "text/julia"
    "text/x-rst"
    "text/x-todo-txt"
    "text/x-dbus-service"
    "text/xml"
    "text/yaml"
    "text/x-yaml"
    "application/json"
    "application/ld+json"
    "application/xml"
    "application/yaml"
    "application/x-yaml"
    "application/toml"
    "application/javascript"
    "application/x-shellscript"
    "application/x-fishscript"
    "application/x-perl"
    "application/x-ruby"
    "application/x-php"
    "application/sql"
    "application/x-desktop"
    "application/x-wine-extension-ini"
    "application/pgp-keys"
    "application/x-zerosize"
  ];
in
{
  flake.overlays.my-emacs =
    final: _prev:
    let
      emacsMaker =
        base:
        final.callPackage ./_package {
          emacsBasePackage = base;
          bleedingEmacsPackages = final.bleeding.emacsPackages;
          emacsPackagesFn =
            epkgs:
            let
              runbook = epkgs.callPackage ../../../tools/runbook/package.nix { };
            in
            [
              (epkgs.melpaBuild {
                pname = "niri-rpc";
                version = "0.0.0";
                src = ./_niri-awareness;
              })
              (epkgs.melpaBuild {
                pname = "tramp-rpc";
                version = "0.10.0";
                src = inputs.emacs-tramp-rpc;
                packageRequires = with epkgs; [
                  msgpack
                ];
              })
              # Built in this package set from zwanenzang's own packaging, so
              # it matches whichever Emacs the consumer builds, and does not
              # depend on zwanenzang's overlay being applied to `pkgs`.
              (epkgs.callPackage "${inputs.zwanenzang}/nix/_packages/zwanenzang-el.nix" {
                zwanenzang = inputs.zwanenzang.packages.${final.stdenv.hostPlatform.system}.zwanenzang;
              })
              runbook
              # The same ghostel the configuration's package list takes.
              (epkgs.callPackage ../../../tools/runbook/ghostel-package.nix {
                inherit runbook;
                ghostel = final.bleeding.emacsPackages.ghostel or epkgs.ghostel;
              })
            ];
          flakyConfigDir =
            { emacsWithPackages, ... }:
            final.stdenv.mkDerivation {
              name = "user-init-dir";
              src = ./user-init-dir;
              buildPhase = ''
                mkdir "$out"
                ${final.lib.getExe final.rsync} -a "$src/" "$out/"
                chmod -R u+rwX "$out"
                ${final.lib.getExe emacsWithPackages} --init-directory "$out" --batch --eval \
                   '(progn
                      ;; No writable eln cache in the sandbox; byte-compile only.
                      (advice-add (quote native-compile-async) :override (function ignore))
                      (prepare-user-lisp nil "'"$out"'/user-lisp/.user-lisp-autoloads.el" t))'
              '';
              # The configuration's ERT suites, on a scratch copy laid out as
              # in the checkout: init-tests.el reads tools/runbook/examples.
              doCheck = true;
              checkPhase = ''
                runHook preCheck
                checkout=$TMPDIR/checkout
                initDir=$checkout/modules/binarin/emacs/user-init-dir
                mkdir -p "$initDir" "$checkout/tools/runbook/examples"
                cp -r --preserve=timestamps "$out/." "$initDir"
                chmod -R u+w "$initDir"
                cp ${../../../tools/runbook/examples/demo.org} "$checkout/tools/runbook/examples/demo.org"
                export HOME=$TMPDIR/home
                export XDG_STATE_HOME=$HOME/.local/state XDG_CACHE_HOME=$HOME/.cache XDG_RUNTIME_DIR=$HOME/.run
                mkdir -p "$HOME"
                runEmacs() {
                  ${final.lib.getExe emacsWithPackages} --init-directory "$initDir" --batch \
                    --directory "$initDir/user-lisp" \
                    --eval '(advice-add (quote native-compile-async) :override (function ignore))' \
                    -l "$initDir/early-init.el" \
                    "$@"
                }
                runEmacs -l "$initDir/tests/config-tests.el" -f ert-run-tests-batch-and-exit
                # Tests that need the whole configuration loaded, as an
                # interactive Emacs has it.
                runEmacs --eval '(prepare-user-lisp t)' -l "$initDir/init.el" \
                  -l "$initDir/tests/init-tests.el" -f ert-run-tests-batch-and-exit
                runHook postCheck
              '';
            };
        };
    in
    {
      # Match common's own config: released Emacs from the shared unstable pin.
      my-emacs = emacsMaker final.bleeding.emacs-nox;
      my-emacs-nox = emacsMaker final.bleeding.emacs-nox;
      my-emacs-pgtk = emacsMaker final.bleeding.emacs-pgtk;
      # X11 (Lucid), for Xwayland.
      my-emacs-x11 = emacsMaker final.bleeding.emacs;
      my-emacs-pgtk-damage = (emacsMaker final.emacs-pgtk-damage).override {
        wrapperEnvironment = pgtkDamageEnvironment;
      };

      # pgtk that asks GTK to repaint only what redisplay drew, instead
      # of the whole frame after every redisplay and timer; that is too
      # slow for large frames on fractionally scaled outputs, where GTK 3
      # renders at twice the size. The patches are LLM-written, for this
      # build only, and must not be sent to Emacs.
      emacs-pgtk-damage = final.bleeding.emacs-pgtk.overrideAttrs (old: {
        # So the store path, and with it `ps`, tells this build apart.
        pname = "emacs-pgtk-damage";
        patches = (old.patches or [ ]) ++ [
          ./_pgtk-perf/0001-pgtk-Don-t-repaint-frames-when-nothing-was-drawn.patch
          ./_pgtk-perf/0002-pgtk-Only-repaint-the-parts-of-frames-that-were-draw.patch
        ];
      });
      tramp-rpc-server =
        (final.callPackage "${inputs.emacs-tramp-rpc}/default.nix" { }).overrideAttrs
          (old: {
            # The tests create files with non-UTF-8 names, which a build dir
            # on ZFS with utf8only=on refuses (EILSEQ). The sandbox's
            # /dev/shm is tmpfs, which takes any name.
            preCheck = (old.preCheck or "") + ''
              export TMPDIR=/dev/shm
            '';
          });
    };

  perSystem =
    {
      pkgs,
      lib,
      ...
    }:
    let
      emacsPkgs = withMyEmacs pkgs;
    in
    {
      packages = {
        inherit (emacsPkgs)
          my-emacs
          my-emacs-nox
          my-emacs-pgtk
          my-emacs-x11
          my-emacs-pgtk-damage
          tramp-rpc-server
          ;
      };

      # emacs-niri-awareness's unit tests; its integration tests need a
      # running niri (docs/EMACS.org).
      tests.emacs-niri-awareness =
        pkgs.runCommand "emacs-niri-awareness-tests"
          {
            nativeBuildInputs = [ pkgs.bleeding.emacs-nox ];
          }
          ''
            HOME=$TMPDIR bash ${./_niri-awareness}/run-unit-tests.sh
            touch $out
          '';

      devShells.emacs-test = emacsPkgs.mkShell {
        name = "emacs-test-devshell";
        packages = with emacsPkgs; [
          coreutils
          bash
          bubblewrap
          rsync
          gnugrep
          my-emacs-nox
        ];
        shellHook = ''
          export IN_TEST_SHELL=1
          export EMACS_PGTK="${lib.getExe emacsPkgs.my-emacs-pgtk}"
        '';
      };
    };

  flake.nixosModules.emacs =
    {
      pkgs,
      ...
    }:
    {
      key = "swan-lake-common.modules.nixos.emacs";

      environment.systemPackages = with (withMyEmacs pkgs); [
        my-emacs
        tramp-rpc-server
      ];
    };

  flake.homeModules.emacs =
    {
      config,
      pkgs,
      lib,
      options,
      osConfig,
      ...
    }:
    let
      emacsPkgs = withMyEmacs pkgs;
      cfg = config.swanLake.emacs;

      # Opens links to local text files and directories, and to files on
      # herdr-app's other machines over TRAMP, in the running Emacs, the rest
      # with xdg-open: foot's URL launcher, herdr-app's open-file-link mod and
      # the default application for the types in openFileLinkMimeTypes.
      openFileLink = pkgs.writeShellApplication {
        name = "open-file-link";
        runtimeInputs = [
          config.programs.emacs.package
          pkgs.libnotify
          pkgs.xdg-utils
        ];
        text = builtins.readFile ./_open-file-link/open-file-link;
        derivationArgs.postCheck = import ./_open-file-link/tests.nix {
          inherit pkgs openFileLinkMimeTypes;
        };
      };
      openFileLinkDesktopItem = pkgs.makeDesktopItem {
        name = "open-file-link";
        desktopName = "Emacs (file links)";
        comment = "Open text files and directories in the running Emacs";
        exec = "${lib.getExe openFileLink} %u";
        icon = "emacs";
        terminal = false;
        noDisplay = true;
        mimeTypes = openFileLinkMimeTypes;
      };
    in
    {
      key = "swan-lake-common.modules.home.emacs";

      imports = [ self.homeModules.local-checkout-links ];

      options.swanLake.emacs.variables = lib.mkOption {
        type = lib.types.attrsOf lib.types.str;
        default = { };
        example = {
          "b/work-org-file" = ''"org/work.org"'';
        };
        description = ''
          Emacs Lisp variables to set before the configuration loads: variable
          name = Lisp expression. Written to ~/.config/emacs/variables.el, which
          init.el loads before the user-lisp libraries that read them.
        '';
      };

      options.swanLake.emacs.extraLisp = lib.mkOption {
        type = lib.types.attrsOf lib.types.path;
        default = { };
        example = lib.literalExpression ''
          {
            "my-links" = ./my-links.el;
          }
        '';
        description = ''
          Emacs Lisp libraries outside the configuration: library name = .el
          file. Linked into ~/.config/emacs/lisp/NAME.el; init.el adds that
          directory to load-path before the user-lisp libraries load. Not
          byte-compiled, and without autoloads: load one with require, for
          example from extraInit.
        '';
      };

      options.swanLake.emacs.extraInit = lib.mkOption {
        type = lib.types.lines;
        default = "";
        example = "(with-eval-after-load 'org (require 'my-links))";
        description = ''
          Emacs Lisp to run at the end of init.el. Written to
          ~/.config/emacs/extra-init.el when not empty.
        '';
      };

      config = lib.mkMerge [
        {

          # yasnippet's snippets are linked from the swan-lake-common checkout, so
          # snippets created or edited in Emacs are saved into it: the
          # configuration names that checkout `swan-lake-common` in
          # home.localCheckoutLinks.checkouts (null: the store copy).
          home.localCheckoutLinks.checkouts.swan-lake-common = lib.mkOptionDefault null;
          home.localCheckoutLinks.files.".config/emacs/snippets" = {
            checkout = "swan-lake-common";
            source = "modules/binarin/emacs/_assets/yasnippets";
            fallback = ./_assets/yasnippets;
            type = "directory-link";
          };

          home.file.".config/emacs/variables.el" = lib.mkIf (cfg.variables != { }) {
            text = lib.concatStrings (
              [ ";;; -*- lexical-binding: t -*-\n" ]
              ++ lib.mapAttrsToList (name: value: "(setq ${name} ${value})\n") cfg.variables
            );
          };

          home.file.".config/emacs/extra-init.el" = lib.mkIf (cfg.extraInit != "") {
            text = ";;; -*- lexical-binding: t -*-\n" + cfg.extraInit + "\n";
          };

          # The Sly of the Emacs in use, for a standalone slynk (cygnus-wm's
          # scripts/nested-river) that this Emacs connects to.
          home.file.".local/share/sly".source = config.programs.emacs.package.slyPackageDir;

          programs.emacs = {
            enable = lib.mkForce false;
            package = lib.mkOverride 90 (
              emacsPkgs.my-emacs.override {
                emacsBasePackage = pkgs.bleeding.emacs-nox.override {
                  withNS = false;
                  withX = false;
                  withGTK3 = false;
                  withWebP = false;
                };
              }
            );
          };

          home.sessionVariables.EDITOR = "emacs-as-console-editor";

          home.packages = [
            config.programs.emacs.package
            # The CLI the Emacs client shells out to; the library comes with
            # the Emacs package above. Taken straight from the input so the
            # module works in configurations without zwanenzang's overlay.
            inputs.zwanenzang.packages.${pkgs.stdenv.hostPlatform.system}.zwanenzang
            (pkgs.writeShellScriptBin "emacs-as-console-editor" ''
              exec emacsclient -a 'emacs -nw' -nw "$@"
            '')
          ];
        }

        {
          home.file = lib.mapAttrs' (
            name: path: lib.nameValuePair ".config/emacs/lisp/${name}.el" { source = path; }
          ) cfg.extraLisp;
        }

        (lib.optionalAttrs (options ? impermanence) {
          impermanence.persist-directories = [
            ".local/state/emacs-clean"
            ".local/state/emacs-swan-lake"
          ];

          impermanence.local-directories = [
            ".cache/emacs-clean"
            ".cache/emacs-swan-lake"
          ];
        })

        (lib.mkIf (osConfig.services.graphical-desktop.enable or false) {
          xdg.dataFile."applications/org-protocol.desktop".source = ./_assets/org-protocol.desktop;

          xdg.configFile."autostart/emacs.desktop".source =
            "${config.programs.emacs.package}/share/applications/emacs.desktop";

          xdg.mimeApps.defaultApplications = lib.mkIf pkgs.stdenv.isLinux (
            {
              "x-scheme-handler/org-protocol" = "org-protocol.desktop";
            }
            // lib.genAttrs openFileLinkMimeTypes (_: "open-file-link.desktop")
          );

          home.packages = [ openFileLink ];
          xdg.dataFile."applications/open-file-link.desktop".source =
            "${openFileLinkDesktopItem}/share/applications/open-file-link.desktop";
          programs.foot.settings.url.launch = "${lib.getExe openFileLink} \${url}";

          xdg.dataFile."icons/emacs/org.svg".source = ./_assets/org.svg;

          programs.emacs.package = lib.mkForce (
            emacsPkgs.my-emacs.override {
              emacsBasePackage = emacsPkgs.emacs-pgtk-damage;
              wrapperEnvironment = pgtkDamageEnvironment;
              extraPackages =
                with pkgs;
                [
                  direnv
                  emacs-all-the-icons-fonts
                  ghostscript
                  wtype
                ]
                ++ lib.optional (pkgs ? sicstus-manual) pkgs.sicstus-manual;
            }
          );
        })
      ];
    };
}
