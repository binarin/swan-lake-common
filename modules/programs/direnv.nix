{ self, ... }:
{
  flake.homeModules.binarin-direnv =
    { lib, pkgs, ... }:
    let
      archiveCall = ''
        _nix flake archive \
                  --json --no-write-lock-file \
                  -- "$flake_uri"'';
      direnvrc = "$out/share/nix-direnv/direnvrc";
    in
    {
      key = "swan-lake-common.modules.home.binarin-direnv";
      config = {
        programs.direnv = {
          enable = true;
          enableZshIntegration = true;
          enableBashIntegration = true;
          nix-direnv = {
            enable = true;
            # In a checkout with smudge filters (unlocked git-crypt), nix can
            # fail the first `flake archive` of a new rev with a narHash
            # mismatch. That attempt fills the fetcher cache, so a single
            # quiet retry succeeds and the input GC roots still get added.
            # Patched before resholve runs (preFixup), so resholve checks it.
            package = pkgs.nix-direnv.overrideAttrs (old: {
              preFixup = ''
                substituteInPlace ${direnvrc} --replace-fail \
                  ${lib.escapeShellArg "$(${archiveCall})"} \
                  ${lib.escapeShellArg "$(${archiveCall} 2>/dev/null ||\n          ${archiveCall})"}
              ''
              + old.preFixup;
            });
          };
          config.global = {
            # Make direnv messages less verbose
            hide_env_diff = true;
          };
        };
      };
    };

  flake.homeModules.direnv =
    { ... }:
    {
      key = "swan-lake-common.modules.home.direnv";
      imports = [
        self.homeModules.binarin-direnv
      ];
      config = {
        impermanence.local-directories = [ ".local/share/direnv" ];
      };
    };
}
