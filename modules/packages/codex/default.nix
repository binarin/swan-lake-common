{ ... }:
{
  perSystem =
    { pkgs, ... }:
    {
      packages.codex = pkgs.llm-agents.codex.overrideAttrs (old: {
        patches = (old.patches or [ ]) ++ [ ./allow-yolo.patch ];
      });
    };
}
