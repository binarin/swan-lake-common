{
  perSystem =
    { pkgs, ... }:
    {
      packages.git-crypt-patched = pkgs.git-crypt.overrideAttrs (_prev: {
        pname = "git-crypt-patched";
        # https://github.com/AGWA/git-crypt/pull/222 — not yet merged (since 2021)
        patches = [
          (pkgs.fetchpatch {
            url = "https://github.com/AGWA/git-crypt/commit/2da5e0016e53aba381046063c24c07f1bee3d824.diff";
            sha256 = "sha256-fyHS2oeElUh+KEtvfnpf2/IiJPNSu03af+ilYFm3wOU";
          })
        ];
      });
    };
}
