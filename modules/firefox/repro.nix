{
  perSystem =
    { pkgs, lib, ... }:
    {
      # nix is deliberately not a runtime input: the caller's nix (a
      # workspace's wrapper, say) evaluates the machine. grim is there for
      # screenshots from inside the session.
      packages.firefox-repro = pkgs.stdenvNoCC.mkDerivation {
        pname = "firefox-repro";
        version = "0.1.0";
        src = ../../tools/firefox-repro;
        nativeBuildInputs = [
          pkgs.python3
          pkgs.makeWrapper
        ];
        buildInputs = [ pkgs.python3 ];
        dontBuild = true;
        doCheck = true;
        checkPhase = ''
          runHook preCheck
          python3 -m unittest -v test_firefox_repro
          runHook postCheck
        '';
        installPhase = ''
          runHook preInstall
          install -Dm755 firefox_repro.py -t $out/lib/firefox-repro
          makeWrapper $out/lib/firefox-repro/firefox_repro.py $out/bin/firefox-repro \
            --prefix PATH : ${
              lib.makeBinPath [
                pkgs.sway
                pkgs.wayvnc
                pkgs.grim
              ]
            }
          runHook postInstall
        '';
        meta = {
          description = "Open a machine's Firefox profile, built from its NixOS configuration, in a headless sway over VNC";
          mainProgram = "firefox-repro";
        };
      };
    };
}
