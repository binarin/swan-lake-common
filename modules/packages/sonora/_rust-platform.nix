# Sonora needs rustc >= 1.100 (core::mem::DropGuard, in its own code and in
# its gpui), newer than nixpkgs carries. rust-overlay is fetched here for
# this package alone rather than as a flake input. Switch back to nixpkgs'
# rustPlatform once nixpkgs has rustc >= 1.100.
{
  lib,
  pkgs,
  makeRustPlatform,
}:
let
  rustOverlay = builtins.fetchTarball {
    url = "https://github.com/oxalica/rust-overlay/archive/d7247da512f137bc56f529511a0fea50ec0b37b3.tar.gz";
    sha256 = "1kd9nbkkv4jlb979jnm4vq3cxvhz9zbm5d4b95d5xfn62ghmi9c9";
  };

  # What rust-overlay's flake exposes as lib.mkRustBin: rust-bin on the given
  # pkgs, without overlaying it.
  rustBin = lib.fix (
    rust-bin:
    import "${rustOverlay}/lib/rust-bin.nix" {
      inherit lib pkgs;
      inherit (rust-bin) nightly;
      manifests = import "${rustOverlay}/lib/manifests.nix" {
        inherit lib;
        distRoot = import "${rustOverlay}/lib/dist-root.nix";
      };
    }
  );

  toolchain = rustBin.stable."1.100.0".minimal;
in
makeRustPlatform {
  cargo = toolchain;
  rustc = toolchain;
}
