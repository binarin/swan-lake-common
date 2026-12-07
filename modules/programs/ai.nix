{ self, ... }:
{
  flake.nixosModules.ai-tools =
    { ... }:
    {
      key = "swan-lake-common.modules.nixos.ai-tools";
    };

  # The coding agents (claude-code, codex, pi) with their state persisted.
  flake.homeModules.ai-tools =
    { ... }:
    {
      key = "swan-lake-common.modules.home.ai-tools";

      imports = [
        self.homeModules.impermanence
        self.homeModules.claude-completion
        self.homeModules.claude-code
        self.homeModules.codex
        self.homeModules.pi-coding-agent
      ];

      impermanence.persist-files = [
        ".claude.json"
      ];

      impermanence.persist-directories = [
        ".claude"
        ".pi"
      ];
    };
}
