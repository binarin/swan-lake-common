{
  flake.homeModules.standalone-home-manager-zsh =
    { lib, ... }:
    {
      key = "swan-lake-common.modules.home.standalone-home-manager-zsh";
      programs.zsh.envExtra = ''
        if [[ -f $HOME/.nix-profile/bin/zsh ]]; then
            export SHELL=$HOME/.nix-profile/bin/zsh
        fi

        # Ensure system-manager's /run/current-system/sw/bin is in PATH
        # (not guaranteed via /etc/environment on non-NixOS when PAM skips it)
        local sw_bin="/run/current-system/sw/bin"
        if [[ -d $sw_bin && ":$PATH:" != *":$sw_bin:"* ]]; then
            export PATH="$sw_bin:$PATH"
        fi

        if [[ !( $PATH == *$HOME/.local/bin* ) ]]; then
            export PATH="$HOME/.local/bin:$PATH"
        fi

        if [[ -f $HOME/.cargo/env ]] ; then
            . "$HOME/.cargo/env"
        fi

        if [ -e '/nix/var/nix/profiles/default/etc/profile.d/nix-daemon.sh' ]; then
            . '/nix/var/nix/profiles/default/etc/profile.d/nix-daemon.sh'
        fi

      '';
    };
}
