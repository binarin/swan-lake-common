{
  self,
  inputs,
  lib,
  ...
}:
let

  nixpkgsConfig = {
    allowUnfree = true;
    oraclejdk.accept_license = true;
    # Version-pinned: these have to be refreshed together with the nixpkgs pin.
    permittedInsecurePackages = [
      "qtwebengine-5.15.19"
      "python3.12-ecdsa-0.19.1"
      "python3.13-ecdsa-0.19.2"
      "python3.14-ecdsa-0.19.2"
      "olm-3.2.16"
    ];
  };
  defaultOverlays = [
    inputs.emacs-overlay.overlays.package
    inputs.zwanenzang.overlays.default
    self.overlays.pi-subagents
    self.overlays.pi-claude-bridge
    self.overlays.pi-interview
    self.overlays.pi-web-access
    self.overlays.pi-with-extensions
  ];

  # What the NixOS machines, guests and tests of every consumer take from pkgs
  # beyond nixpkgs: Emacs builds, the shitty-shit launcher and the desktop
  # packages wrapped by it, the work tools and wprintidle-c. These overlays
  # only add packages, so evaluating any system against the set costs nothing
  # extra; a package replacement belongs inline at its use site.
  nixosOverlays = [
    inputs.emacs-overlay.overlays.emacs
    self.overlays.ksso
    self.overlays.klaude
    self.overlays.shitty-shit-launcher
    self.overlays.shitty-shit-slack
    self.overlays.my-emacs
    self.overlays.shitty-shit-google-chrome
    self.overlays.wprintidle-c
    self.overlays.foot-no-strip-file-url
    self.overlays.telegram-desktop-tray-remap
    self.overlays.telegram-desktop-niri
    self.overlays.niri-patched
  ];

  # system-manager hosts (the bentos and bubuntu baselines): system-manager
  # itself, nixGL for GL programs on a non-NixOS host, and swaylock-host, the
  # host's own swaylock: only the distribution's build authenticates through
  # the host's PAM stack.
  systemManagerOverlays = nixosOverlays ++ [
    inputs.nixgl.overlay
    inputs.system-manager.overlays.default
    (final: _prev: {
      swaylock-host = final.writeShellScriptBin "swaylock" ''
        exec /usr/bin/swaylock "$@"
      '';
    })
  ];

  # llm-agents is developed against nixpkgs-unstable (see the input's follows
  # above). Its shared-nixpkgs overlay evaluates the packages against the
  # consumer's set, so only apply it to the unstable sets: nixos-26.05 lacks
  # inputs the packages need (`installAgentSkills`, zig 0.17), which makes part
  # of the set fail to evaluate. The stable set re-exports the result instead
  # (see `llm-agents` below).
  llmAgentsOverlay = inputs.llm-agents.overlays.shared-nixpkgs;

  # Patch Codex to drop cloud sandbox/approval allowlists so explicit CLI choices win (SL-756).
  codexAllowYoloOverlay = _final: prev: {
    codex = prev.codex.overrideAttrs (old: {
      patches = (old.patches or [ ]) ++ [ ./codex/allow-yolo.patch ];
    });
    llm-agents = prev.llm-agents // {
      codex = prev.llm-agents.codex.overrideAttrs (old: {
        patches = (old.patches or [ ]) ++ [ ./codex/allow-yolo.patch ];
      });
    };
  };

  importNixpkgs =
    {
      input,
      system,
      extraOverlays ? [ ],
      postOverlays ? [ ],
      extraConfig ? { },
    }:
    import input {
      inherit system;
      config = nixpkgsConfig // extraConfig;
      overlays = extraOverlays ++ defaultOverlays ++ postOverlays;
    };

  # Systems the consumer flakes generate outputs for. Keep this in sync with
  # them: consumers such as nixos-config publish packages for both.
  systems = [
    "x86_64-linux"
    "aarch64-linux"
  ];

  # The shared package sets, each evaluated once per system and flake
  # evaluation: `nixos` for every NixOS configuration and test and for the
  # perSystem pkgs, `system-manager` for system-manager configurations.
  # Configurations take them read-only (nixpkgs' readOnlyPkgs), so no module
  # forks its own.
  configuredPkgs =
    system:
    let
      nixpkgs-unstable = importNixpkgs {
        inherit system;
        input = inputs.nixpkgs-unstable;
        extraOverlays = [
          llmAgentsOverlay
          codexAllowYoloOverlay
        ];
      };

      nixpkgs-unstable-cuda = importNixpkgs {
        inherit system;
        input = inputs.nixpkgs-unstable;
        extraOverlays = [
          llmAgentsOverlay
          codexAllowYoloOverlay
        ];
        extraConfig.cudaSupport = true;
      };

      stableAliases = _final: _prev: {
        bleeding = nixpkgs-unstable;
        bleeding-cuda = nixpkgs-unstable-cuda;
        # Re-export the llm-agents set built against nixpkgs-unstable, so
        # consumers get a working `pkgs.llm-agents` without re-evaluating
        # the overlay against this stable set.
        llm-agents = nixpkgs-unstable.llm-agents;
      };
    in
    {
      inherit nixpkgs-unstable nixpkgs-unstable-cuda;

      nixos = importNixpkgs {
        inherit system;
        input = inputs.nixpkgs;
        extraOverlays = [ stableAliases ];
        postOverlays = nixosOverlays;
      };

      system-manager = importNixpkgs {
        inherit system;
        input = inputs.nixpkgs;
        extraOverlays = [ stableAliases ];
        postOverlays = systemManagerOverlays;
      };
    };
in
{
  options = {
  };
  config = {
    flake.flakeModules.configured-pkgs =
      let
        commonSelf = self;
      in
      { ... }:
      {
        key = "swan-lake-common.modules.flake.configured-pkgs";
        perSystem = { system, ... }: {
          _module.args.pkgs = commonSelf.configured-pkgs."${system}".nixos;
        };
      };

    perSystem = { system, ... }: {
      _module.args.pkgs = self.configured-pkgs."${system}".nixos;
    };

    flake.configured-pkgs = lib.genAttrs systems configuredPkgs;
  };
}
