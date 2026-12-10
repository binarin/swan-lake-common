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

  # The types the open-file-link desktop entry claims and is the default
  # application for. Each must be one open-file-link sends to Emacs (text/*
  # but text/html, its application/* list, inode/directory), or xdg-open and
  # the script would hand the file back and forth; checks.open-file-link
  # tests that.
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

  # The file that sets b/open-file-link-hosts from swanLake.emacs.fileLinkHosts.
  fileLinkHostsLisp =
    hosts:
    let
      lispString = s: "\"" + lib.escape [ "\\" "\"" ] s + "\"";
    in
    ";;; -*- lexical-binding: t -*-\n(setq b/open-file-link-hosts\n      '("
    + lib.concatStrings (
      lib.mapAttrsToList (host: prefix: "\n        (${lispString host} . ${lispString prefix})") hosts
    )
    + "))\n";
in
{
  flake.overlays.my-emacs =
    final: prev:
    let
      emacsMaker =
        base:
        final.callPackage ./_package {
          emacsBasePackage = base;
          bleedingEmacsPackages = final.bleeding.emacsPackages;
          emacsPackagesFn = epkgs: [
            (epkgs.melpaBuild {
              pname = "niri-rpc";
              version = "0.0.0";
              src = inputs.emacs-niri-awareness;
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
              zwanenzang =
                inputs.zwanenzang.packages.${final.stdenv.hostPlatform.system}.zwanenzang;
            })
            # The same ghostel the configuration's package list takes.
            (epkgs.callPackage ../../../tools/runbook/package.nix {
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
            };
        };
    in
    (lib.genAttrs [ "emacs-git" "emacs-git-nox" "emacs-git-pgtk" ] (
      name:
      prev.${name}.overrideAttrs (old: {
        # The common overlay owns patch selection. Fail if upstream equivalents regress.
        postPatch = old.postPatch + ''
          grep -Fq 'Lisp_Object css = make_formatted_string' src/image.c
          grep -Fq 'SBYTES (css), NULL);' src/image.c
          sed -n '/DEFUN ("intern",/,/^}/p' src/lread.c | grep -Fq 'tem = oblookup (obarray,'
          grep -Fq "(if (fboundp 'trusted-content-p) (trusted-content-p) t)" lisp/progmodes/flymake.el
          grep -Fq "(function-get backend 'flymake-always-safe)" lisp/progmodes/flymake.el
          grep -Fq '(rx bos (literal (tramp-build-prefix-format)))' lisp/net/tramp.el
          grep -Fq 'Not a valid user name:' lisp/net/tramp.el
          grep -Fq 'Not a valid host name:' lisp/net/tramp.el
          grep -Fq '(defsubst tramp-get-connection-local-criteria (vec)' lisp/net/tramp.el
          grep -Fq '(tramp-allow-double-percent . t)' lisp/net/tramp-archive.el
        '';
      })
    ))
    // {
      # Match common's own config: released Emacs from the shared unstable pin.
      my-emacs = emacsMaker final.bleeding.emacs-nox;
      my-emacs-nox = emacsMaker final.bleeding.emacs-nox;
      my-emacs-pgtk = emacsMaker final.bleeding.emacs-pgtk;
      tramp-rpc-server = final.callPackage "${inputs.emacs-tramp-rpc}/default.nix" { };
    };

  perSystem =
    {
      pkgs,
      lib,
      ...
    }:
    let
      emacsPkgs = pkgs.extend self.overlays.my-emacs;
    in
    {
      packages = {
        inherit (emacsPkgs)
          my-emacs
          my-emacs-nox
          my-emacs-pgtk
          tramp-rpc-server
          ;
      };

      checks.open-file-link = import ./_open-file-link/tests.nix {
        inherit pkgs openFileLinkMimeTypes fileLinkHostsLisp;
      };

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

      # Opens links to local text files and directories, and to files on the
      # hosts in fileLinkHosts, in the running Emacs, the rest with xdg-open:
      # foot's URL launcher, herdr-app's open-file-link mod and the default
      # application for the types in openFileLinkMimeTypes.
      openFileLink = pkgs.writeShellApplication {
        name = "open-file-link";
        runtimeInputs = [
          config.programs.emacs.package
          pkgs.libnotify
          pkgs.xdg-utils
        ];
        text = builtins.readFile ./_open-file-link/open-file-link;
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

      options.swanLake.emacs.fileLinkHosts = lib.mkOption {
        type = lib.types.attrsOf lib.types.str;
        default = { };
        example = {
          "build-box.example.com" = "/rpc:build-box:";
        };
        description = ''
          Hosts whose file links (open-file-link, from foot and herdr-app) open
          in Emacs over TRAMP: link host = TRAMP prefix, put before the link's
          path. A link host is a file:// URL's host (the `uname -n` of the
          machine that printed it) or, for a link without one, herdr-app's
          machine name for the clicked terminal; letter case does not matter.
          This computer needs no entry. A link to any other host opens nothing
          and shows a notification. Written to
          ~/.config/emacs/file-link-hosts.el, which b/open-file-link loads on
          every call.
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

          home.file.".config/emacs/file-link-hosts.el".text = fileLinkHostsLisp cfg.fileLinkHosts;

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
              emacsBasePackage = pkgs.bleeding.emacs-pgtk;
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
