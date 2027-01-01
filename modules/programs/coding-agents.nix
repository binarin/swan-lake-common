{ self, ... }:
{
  flake.homeModules.codex =
    { pkgs, ... }:
    {
      key = "swan-lake-common.modules.home.codex";
      imports = [ self.homeModules.agent-skills ];

      programs.codex = {
        enable = true;
        package = self.packages.${pkgs.stdenv.hostPlatform.system}.codex;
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
    {
      config,
      lib,
      pkgs,
      ...
    }:
    let
      # No output indent and no code-block indent, so text selected in pi's
      # fullscreen view copies without extra leading spaces (SL-245). OSC 8
      # hyperlinks on: pi does not detect foot's support for them.
      piSettings = {
        outputPad = 0;
        markdown.codeBlockIndent = "";
        terminal.hyperlinks = true;

        # Subagents don't get the wrapper's --extension flags (detached ones
        # start with --no-extensions), so web access reaches them through
        # pi-subagents' own default for agents that declare no extensions.
        subagents.defaultSubagentOnlyExtensions = [ "${pkgs.pi-web-access}/web-access/index.js" ];
      };

      jsonFormat = pkgs.formats.json { };
      cfg = config.swanLake.pi.agentJsonOverrides;

      # pi-web-access resolves a "!" key source by running it; the keys stay
      # in pi's auth.json (/login). -e fails on a missing key instead of
      # sending "null".
      authJsonKey =
        provider:
        "!${lib.getExe pkgs.jq} -er .${provider}.key ${lib.escapeShellArg "${config.home.homeDirectory}/.pi/agent/auth.json"}";

      # pi and its extensions rewrite their JSON files (/model, changelog
      # tracking), so a read-only Home Manager symlink would break
      # them: merge the overrides into the regular file and delete the listed
      # top-level keys instead. Untouched when that changes nothing; on a jq
      # error (invalid JSON, not an object) it warns and leaves the file.
      mergePiAgentJson = pkgs.writeShellApplication {
        name = "merge-pi-agent-json";
        runtimeInputs = [
          pkgs.coreutils
          pkgs.jq
        ];
        text = ''
          file=$1
          overrides=$2
          delete=$3
          # The recursive merge left old store paths in these two profiles.
          # Remove only those entries before applying current overrides.
          migrate=.
          if [[ $file == */settings.json ]]; then
            migrate='def managedWebAccess:
              type == "string" and test("^${builtins.storeDir}/[0-9a-z]{32}-pi-web-access-0[.]48[.]0/web-access/index[.]js$");
              (.subagents?.agentOverrides?["researcher", "evidence-auditor"]?.subagentOnlyExtensions?
                | arrays | select(any(managedWebAccess))) |=
                (map(select(managedWebAccess | not)) | select(length > 0))'
          fi
          # shellcheck disable=SC2016
          merged="def merged: ($migrate)"' * $overrides | reduce $delete[] as $key (.; del(.[$key]));'

          if [ -e "$file" ] &&
            jq -e --argjson overrides "$overrides" --argjson delete "$delete" \
              "$merged . == merged" "$file" >/dev/null 2>&1; then
            exit 0
          fi

          mkdir -p "$(dirname "$file")"
          tmp=$(mktemp "$file.XXXXXX")
          trap 'rm -f "$tmp"' EXIT
          input=/dev/null
          if [ -e "$file" ]; then
            input=$file
          fi
          if ! jq --slurp --argjson overrides "$overrides" --argjson delete "$delete" "$merged"'
            if length == 0 then {} | merged
            elif length == 1 and (.[0] | type) == "object" then .[0] | merged
            else error("expected a single JSON object")
            end' "$input" >"$tmp"; then
            echo "merge-pi-agent-json: left $file unchanged, it is not a JSON object" >&2
            exit 0
          fi
          if [ -f "$file" ] && [ ! -L "$file" ]; then
            chmod --reference="$file" "$tmp"
          fi
          chmod u+rw "$tmp"
          mv -f "$tmp" "$file"
        '';
      };
    in
    {
      key = "swan-lake-common.modules.home.pi-coding-agent";
      imports = [ self.homeModules.agent-skills ];

      options.swanLake.pi.agentJsonOverrides = lib.mkOption {
        type = lib.types.attrsOf (
          lib.types.submodule {
            options = {
              overrides = lib.mkOption {
                type = jsonFormat.type;
                default = { };
                description = "Values merged recursively into the file's top-level object.";
              };
              delete = lib.mkOption {
                type = lib.types.listOf lib.types.str;
                default = [ ];
                description = "Top-level keys deleted after the merge.";
              };
            };
          }
        );
        default = { };
        description = ''
          JSON files in {file}`~/.pi/agent`, by name, kept writable and
          updated at activation with these overrides and deletions.
        '';
      };

      config = {
        # The runbook command, which the runbooks skill tells pi to use.
        home.packages = [
          pkgs.pi-with-extensions
          self.packages.${pkgs.stdenv.hostPlatform.system}.runbook
        ];

        # Context file pi loads in every session, whatever its directory.
        home.file.".pi/agent/AGENTS.md".source = ./_pi-agents.md;
        home.file.".pi/agent/agents/worker.md".source = ./_pi-worker.md;

        swanLake.pi.agentJsonOverrides."settings.json".overrides = piSettings;

        # pi-web-access's search providers. A saved provider would override
        # searchRouting, so it is deleted. A missing DeepSeek key fails the
        # search instead of falling back (it is not in fallbackOn).
        swanLake.pi.agentJsonOverrides."web-search.json" = {
          overrides = {
            webSearch.allowedProviders = [
              "openai"
              "deepseek"
              "zai"
            ];
            searchRouting = {
              providers = [
                "deepseek"
                "openai"
                "zai"
              ];
              fallbackOn = [
                "transient"
                "quota"
                "network"
                "empty"
              ];
            };
            deepseekApiKey = authJsonKey "deepseek";
            zaiApiKey = authJsonKey "zai";
          };
          delete = [
            "provider"
            "searchProvider"
          ];
        };

        home.activation.pi-agent-settings = lib.hm.dag.entryAfter [ "writeBoundary" ] (
          lib.concatStrings (
            lib.mapAttrsToList (name: file: ''
              run ${lib.getExe mergePiAgentJson} ${
                lib.escapeShellArgs [
                  "${config.home.homeDirectory}/.pi/agent/${name}"
                  (builtins.toJSON file.overrides)
                  (builtins.toJSON file.delete)
                ]
              }
            '') cfg
          )
        );
      };
    };
}
