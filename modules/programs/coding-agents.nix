{ self, ... }:
{
  flake.homeModules.codex =
    { pkgs, ... }:
    {
      key = "swan-lake-common.modules.home.codex";
      imports = [ self.homeModules.agent-skills ];

      programs.codex = {
        enable = true;
        package = pkgs.llm-agents.codex;
      };
    };

  flake.homeModules.claude-code =
    { pkgs, ... }:
    {
      key = "swan-lake-common.modules.home.claude-code";

      imports = [ self.homeModules.agent-skills ];

      programs.claude-code = {
        enable = true;
        package = pkgs.llm-agents.claude-code;
      };
    };

  flake.homeModules.pi-coding-agent =
    { pkgs, ... }:
    {
      key = "swan-lake-common.modules.home.pi-coding-agent";
      imports = [ self.homeModules.agent-skills ];
      home.packages = [ pkgs.pi-with-extensions ];
    };
}
