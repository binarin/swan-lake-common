{
  pkgs,
  inputs,
  module,
  oscCopyModule,
}:
let
  inherit (pkgs) lib;

  hm =
    extra:
    inputs.home-manager.lib.homeManagerConfiguration {
      inherit pkgs;
      modules = [
        module
        {
          home.username = "tester";
          home.homeDirectory = "/home/tester";
          home.stateVersion = "26.05";
          programs.man.enable = false;
        }
        extra
      ];
    };

  agents = {
    programs.claude-code = {
      enable = true;
      package = null;
    };
    programs.codex = {
      enable = true;
      package = null;
    };
  };

  skillDir =
    name:
    pkgs.writeTextDir "SKILL.md" ''
      ---
      name: ${name}
      description: Test skill ${name}.
      ---
      Body of ${name}.
    '';
  # A source path, as a downstream flake's ./skills/... would be.
  localDir =
    name:
    builtins.path {
      name = "skill-${name}";
      path = skillDir name;
    };
  localFile =
    name:
    builtins.path {
      name = "skill-${name}.md";
      path = "${skillDir name}/SKILL.md";
    };

  defaults = hm agents;
  piOnly = hm { };
  noClipboard = hm { programs.agent-skills.skills.clipboard.enable = false; };
  # Both install osc-copy: through the clipboard skill and the module that
  # consumers share with every home.
  withOscCopyModule = hm { imports = [ oscCopyModule ]; };
  extended = hm {
    imports = [ agents ];
    programs.agent-skills.skills = {
      claudy-comment-detector.enable = false;
      from-dir.source = localDir "from-dir";
      from-file.source = localFile "from-file";
      registered-off = {
        source = localDir "registered-off";
        enable = lib.mkDefault false;
      };
    };
    programs.claude-code.skills.direct = "---\nname: direct\ndescription: d\n---\n";
  };

  fails = extra: !(builtins.tryEval (hm extra).activationPackage.drvPath).success;
  expect = cond: msg: lib.assertMsg cond "agent-skills test: ${msg}";
in
assert expect (fails {
  programs.agent-skills.skills.wrong-name.source = localDir "other";
}) "frontmatter name differing from the attribute name is rejected";
assert expect (
  piOnly.config.home.file ? ".pi/agent/skills/grilling"
  && !(piOnly.config.home.file ? ".claude/skills/grilling/SKILL.md")
) "skills reach pi without claude-code or codex enabled";
pkgs.runCommand "agent-skills" { nativeBuildInputs = [ pkgs.python3 ]; } ''
  set -eu
  check() { # dir, expected skills
    d=$1; shift
    actual=$(ls "$d" | sort | tr '\n' ' ')
    [ "$actual" = "$* " ] || { echo "$d: '$actual' != '$* '"; exit 1; }
    for s in "$@"; do
      [ -f "$d/$s/SKILL.md" ] || { echo "$d/$s/SKILL.md missing"; exit 1; }
    done
  }

  f=${defaults.config.home-files}
  for d in .claude/skills .codex/skills .pi/agent/skills; do
    check "$f/$d" claudy-comment-detector clipboard grilling hc-close-tab hc-handoff runbooks wrapup-session
  done
  grep -qx 'name: claudy-comment-detector' "$f/.pi/agent/skills/claudy-comment-detector/SKILL.md"
  for d in .claude/skills .codex/skills .pi/agent/skills; do
    cmp ${./_skills/hc-handoff/SKILL.md} "$f/$d/hc-handoff/SKILL.md"
    cmp ${./_skills/hc-handoff/scripts/handoff.py} "$f/$d/hc-handoff/scripts/handoff.py"
    cmp ${./_skills/hc-close-tab/SKILL.md} "$f/$d/hc-close-tab/SKILL.md"
    cmp ${./_skills/hc-close-tab/scripts/close-tab.py} "$f/$d/hc-close-tab/scripts/close-tab.py"
    cmp ${./_skills/clipboard/SKILL.md} "$f/$d/clipboard/SKILL.md"
    cmp ${./_skills/wrapup-session/SKILL.md} "$f/$d/wrapup-session/SKILL.md"
    # A skill of several Markdown files arrives whole.
    for m in SKILL.md patterns.md reading-state.md; do
      cmp ${./_skills/runbooks}/$m "$f/$d/runbooks/$m"
    done
  done
  # The clipboard skill brings its command.
  [ -x ${defaults.config.home.path}/bin/osc-copy ] || { echo "osc-copy not installed with the clipboard skill"; exit 1; }
  [ ! -e ${noClipboard.config.home.path}/bin/osc-copy ] || { echo "osc-copy installed without the clipboard skill"; exit 1; }
  [ -x ${withOscCopyModule.config.home.path}/bin/osc-copy ] || { echo "osc-copy missing with homeModules.osc-copy"; exit 1; }
  python3 - <<'PY'
  from pathlib import Path
  for path in [Path('${./_skills/hc-handoff/scripts/handoff.py}'),
               Path('${./_skills/hc-close-tab/scripts/close-tab.py}')]:
      compile(path.read_text(), str(path), 'exec')
  PY

  f=${extended.config.home-files}
  check "$f/.claude/skills" clipboard direct from-dir from-file grilling hc-close-tab hc-handoff runbooks wrapup-session
  check "$f/.codex/skills" clipboard from-dir from-file grilling hc-close-tab hc-handoff runbooks wrapup-session
  check "$f/.pi/agent/skills" clipboard from-dir from-file grilling hc-close-tab hc-handoff runbooks wrapup-session
  # Codex skips a symlinked SKILL.md (openai/codex#10470); pi gets the same copy.
  for d in .codex/skills .pi/agent/skills; do
    [ ! -L "$(readlink -f "$f/$d/from-file")/SKILL.md" ] || { echo "$d/from-file/SKILL.md is a symlink"; exit 1; }
  done

  f=${piOnly.config.home-files}
  [ ! -e "$f/.claude" ] && [ ! -e "$f/.codex" ]
  check "$f/.pi/agent/skills" claudy-comment-detector clipboard grilling hc-close-tab hc-handoff runbooks wrapup-session
  touch $out
''
