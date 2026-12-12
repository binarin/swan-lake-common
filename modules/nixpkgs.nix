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
    self.overlays.pi-with-extensions
  ];

  # What the NixOS machines, guests and tests of every consumer take from pkgs
  # beyond nixpkgs: Emacs builds, the shitty-shit launcher and the desktop
  # packages wrapped by it, the work tools and wprintidle-c. A package
  # replacement belongs inline at its use site. Some of these replace one:
  # slack and google-chrome (wrapped by the launcher), niri (from unstable,
  # patched) and my-emacs's emacs-git*, which only the configurations that
  # use them see; imageio-pillow's imageio, which the python packages that
  # use it must build against.
  nixosOverlays = [
    inputs.emacs-overlay.overlays.emacs
    self.overlays.ksso
    self.overlays.klaude
    self.overlays.shitty-shit-launcher
    self.overlays.slack
    self.overlays.my-emacs
    self.overlays.my-google-chrome
    self.overlays.wprintidle-c
    self.overlays.foot-no-strip-file-url
    self.overlays.imageio-pillow
    self.overlays.niri
  ];

  # system-manager hosts (the bentos and bubuntu baselines): system-manager
  # itself, nixGL for GL programs on a non-NixOS host, and the host's own
  # swaylock, which replaces nixpkgs' everywhere because only the
  # distribution's build authenticates through the host's PAM stack.
  systemManagerOverlays = nixosOverlays ++ [
    inputs.nixgl.overlay
    inputs.system-manager.overlays.default
    (final: _prev: {
      swaylock = final.writeShellScriptBin "swaylock" ''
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
        extraOverlays = [ llmAgentsOverlay ];
      };

      nixpkgs-unstable-cuda = importNixpkgs {
        inherit system;
        input = inputs.nixpkgs-unstable;
        extraOverlays = [ llmAgentsOverlay ];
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
