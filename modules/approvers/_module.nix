# /etc/swan-lake/approvers.json: the registry's approvers and the
# consumer's extra ones, in the format of README.md.
{ approvers }:
{ config, lib, ... }:
let
  inherit (lib) mkOption types;
  cfg = config.swanLake.approvers;
in
{
  options.swanLake.approvers = {
    enable = lib.mkEnableOption "/etc/swan-lake/approvers.json, the approvers that signed statements are checked against";

    extraApprovers = mkOption {
      type = types.listOf types.attrs;
      default = [ ];
      description = ''
        Approvers added to the registry's, in its entry format
        (modules/approvers/_registry.nix), such as a VM test's test
        approver. Names and WebAuthn credential ids stay unique across both.
      '';
    };

    document = mkOption {
      type = types.raw;
      readOnly = true;
      default = approvers.mkDocument (approvers.registry.approvers ++ cfg.extraApprovers);
      defaultText = lib.literalMD "the registry's and `extraApprovers`' entries, checked";
      description = "The document that /etc/swan-lake/approvers.json holds, as a Nix value.";
    };
  };

  config = lib.mkIf cfg.enable {
    environment.etc."swan-lake/approvers.json".text = builtins.toJSON cfg.document + "\n";
  };
}
