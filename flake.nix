{
  description = "Shared parts of my infra / personal configs";

  inputs = {
    flake-parts.url = "github:binarin/flake-parts/swan-lake-current";
    flake-parts.inputs.nixpkgs-lib.follows = "nixpkgs";

    nixpkgs.url = "github:binarin/nixpkgs/swan-lake-current/nixos-26.11";
    nixpkgs-unstable.url = "github:binarin/nixpkgs/swan-lake-current/nixpkgs-unstable";

    import-tree.url = "github:binarin/import-tree/swan-lake-current";

    llm-agents.url = "github:binarin/llm-agents.nix/swan-lake-current";
    llm-agents.inputs.nixpkgs.follows = "nixpkgs-unstable";
    llm-agents.inputs.flake-parts.follows = "flake-parts";

    disko.url = "github:binarin/disko/swan-lake-current";
    disko.inputs.nixpkgs.follows = "nixpkgs";

    home-manager.url = "github:binarin/home-manager/swan-lake-current/release-26.11";
    home-manager.inputs.nixpkgs.follows = "nixpkgs";

    sops-nix.url = "github:binarin/sops-nix/swan-lake-current";
    sops-nix.inputs.nixpkgs.follows = "nixpkgs";

    # Unused: the package is in modules/binarin/emacs/_niri-awareness. Kept
    # until swl check lets an MR remove a root input, since nix drops an
    # undeclared input from flake.lock on its own.
    emacs-niri-awareness.url = "github:binarin/emacs-niri-awareness";
    emacs-niri-awareness.flake = false;

    emacs-overlay.url = "github:binarin/emacs-overlay/swan-lake-current";
    emacs-overlay.inputs.nixpkgs.follows = "nixpkgs";
    emacs-overlay.inputs.nixpkgs-stable.follows = "nixpkgs";

    emacs-tramp-rpc.url = "github:binarin/emacs-tramp-rpc/swan-lake-current";
    emacs-tramp-rpc.flake = false;

    # Not a flake: only the checkout is needed, and modules/omnidiff.nix builds
    # it against this flake's nixpkgs. Declaring it this way keeps omnidiff's
    # own nixpkgs and flake-utils inputs out of flake.lock, rather than locking
    # a second nixpkgs merely to read the derivation.
    omnidiff.url = "github:binarin/omnidiff/swan-lake-current";
    omnidiff.flake = false;

    zwanenzang.url = "github:binarin/zwanenzang";
    zwanenzang.inputs.flake-parts.follows = "flake-parts";
    zwanenzang.inputs.nixpkgs.follows = "nixpkgs";
    zwanenzang.inputs.nixpkgs-unstable.follows = "nixpkgs-unstable";
    zwanenzang.inputs.import-tree.follows = "import-tree";

    impermanence.url = "github:binarin/impermanence/swan-lake-current";
    impermanence.inputs.nixpkgs.follows = "nixpkgs";
    impermanence.inputs.home-manager.follows = "home-manager";

    preservation.url = "github:binarin/preservation/swan-lake-current";

    lanzaboote.url = "github:binarin/lanzaboote/swan-lake-current";
    lanzaboote.inputs.nixpkgs.follows = "nixpkgs";

    nixos-hardware.url = "github:binarin/nixos-hardware/swan-lake-current";

    nix-index-database.url = "github:binarin/nix-index-database/swan-lake-current";
    nix-index-database.inputs.nixpkgs.follows = "nixpkgs";

    stylix.url = "github:binarin/stylix/swan-lake-current/release-26.11";
    stylix.inputs.nixpkgs.follows = "nixpkgs";
    stylix.inputs.flake-parts.follows = "flake-parts";

    niks3.url = "github:binarin/niks3/swan-lake-current";
    niks3.inputs.nixpkgs.follows = "nixpkgs";

    wprintidle-c.url = "github:binarin/wprintidle-c/swan-lake-current";
    wprintidle-c.flake = false;

    # system-manager for the non-NixOS hosts (flakeModules.system-manager).
    # No release-26.11 yet; release-26.05 collides with nixpkgs 26.11's
    # nix.nix (both declare nix.enable).
    system-manager.url = "github:binarin/system-manager/swan-lake-current";
    system-manager.inputs.nixpkgs.follows = "nixpkgs";

    # nixGL for the non-NixOS hosts' GPU programs.
    nixgl.url = "github:binarin/nixgl/swan-lake-current";
    nixgl.inputs.nixpkgs.follows = "nixpkgs";
  };

  outputs =
    inputs@{ flake-parts, ... }:
    flake-parts.lib.mkFlake { inherit inputs; } (
      { self, ... }: {
        imports = [
          (inputs.import-tree ./modules)
        ];
        systems = [ "x86_64-linux" ];
      }
    );
}
