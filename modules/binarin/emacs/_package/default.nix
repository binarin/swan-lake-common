{
  lib,
  symlinkJoin,
  buildEnv,
  yamllint,
  yamlfmt,
  nixfmt,
  fd,
  hugo,
  go_1_26,
  ripgrep,
  coreutils,
  writeShellApplication,
  emacsPackagesFor,

  emacsBasePackage,
  emacsPackagesFn ? (_: [ ]),
  extraPackages ? [ ],
  # emacs package set used to source a fresher ghostel than pinned nixpkgs.
  bleedingEmacsPackages ? null,
  impureConfigDir ? "personal-workspace/swan-lake-umbrella/swan-lake-common/modules/binarin/emacs/user-init-dir",
  # Environment variables the emacs wrapper sets unless already set.
  wrapperEnvironment ? { },
  flakyConfigDir,
  ...
}:
let
  # The package set that `emacsWithPackages` passes as `e` below, so
  # `emacsPackages.sly` is the Sly this Emacs is built with.
  emacsPackages = emacsPackagesFor emacsBasePackage;

  emacsWithPackages = emacsPackages.emacsWithPackages (
    e:
    with e;
    [
      # experiments
      apheleia
      indent-bars
      persist-text-scale
      smartparens
      dumb-jump
      gptel
      gptel-agent
      ox-hugo
      (bleedingEmacsPackages.ghostel or ghostel)
      bufler
      jinx
      ace-window

      # Remote curl in TRAMP buffers (SL-122), quoted :select (SL-123).
      (ob-http.overrideAttrs (old: {
        patches = (old.patches or [ ]) ++ [ ./ob-http-tramp-and-select.patch ];
      }))
      wgrep
      anki-editor
      avy
      bazel
      consult
      corfu
      devicetree-ts-mode
      direnv
      gcmh
      eat
      embark
      embark-consult
      haskell-mode
      hledger-mode
      kdl-mode
      magit
      marginalia
      markdown-mode # markdown-ts-mode is already included, but this is for eglot/eldoc
      nix-mode
      orderless
      org-caldav
      org-roam
      paredit
      sly
      sly-asdf
      sly-macrostep
      vertico
      ws-butler
      yasnippet
      zenburn-theme
      treesit-grammars.with-all-grammars
    ]
    ++ emacsPackagesFn e
  );

  emacsBinaryWrapper = writeShellApplication {
    name = "emacs-env-aware-wrapper";
    text = ''
      ${lib.concatStrings (
        lib.mapAttrsToList (name: value: ''
          export ${name}="''${${name}-${value}}"
        '') wrapperEnvironment
      )}
      init_directory="${flakyConfigDir { inherit emacsWithPackages; }}"
      if [[ -n ''${HOME+x} && -d "$HOME/${impureConfigDir}" ]]; then
         init_directory="$HOME/${impureConfigDir}"
      fi
      # trailing ':' makes emacs join INFOPATH and Info-default-directory-alist
      if [[ -n ''${INFOPATH+x} && ! $INFOPATH =~ :$ ]]; then
        export INFOPATH="$INFOPATH:"
      fi
      extra_args=()

      # 9 years and couting:
      # https://emacs.stackexchange.com/questions/34022/error-initialization-user-has-no-home-directory
      if [[ -f /etc/centos-release ]]; then
        extra_args=(--user "")
      fi
      exec "${lib.getExe emacsWithPackages}" \
        --init-directory="$init_directory" \
        "''${extra_args[@]}" \
        "$@"
    '';
  };

  b-emacsclient = writeShellApplication {
    name = "b-emacsclient";
    runtimeInputs = [
      emacsWithPackages
    ];
    text = ''
      exec emacsclient --no-wait --alternate-editor="${lib.getExe' coreutils "true"}" "$@"
    '';
  };

in

buildEnv {
  name = "emacs-from-swan-lake-common";
  paths = [
    yamllint
    yamlfmt
    nixfmt
    fd
    ripgrep
    emacsWithPackages
    b-emacsclient
  ]
  ++ extraPackages;

  postBuild = ''
    ln -sf "${lib.getExe emacsBinaryWrapper}" "$out/bin/emacs"
  '';

  # The Sly package dir (sly.el and slynk/): ~/.local/share/sly points here,
  # so a standalone slynk (cygnus-wm's nested-river) matches this Emacs's Sly.
  passthru.slyPackageDir =
    let
      inherit (emacsPackages) sly;
    in
    "${sly}/share/emacs/site-lisp/elpa/${sly.ename}-${sly.version}";

  meta.mainProgram = "emacs";
}
