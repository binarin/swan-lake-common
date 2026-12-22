{ ... }:
{
  flake.modules.generic.chrome-policies =
    { lib, ... }:
    {
      key = "swan-lake-common.modules.generic.chrome-policies";
      config.programs.chromium.extraOpts = {
        # Never checks for or offers to become the default browser.
        DefaultBrowserSettingEnabled = false;
        ExternalProtocolDialogShowAlwaysOpenCheckbox = true;
        # Memory Saver: discard inactive tabs. Chrome judges memory pressure
        # host-wide, so under a cgroup cap it would otherwise never discard and
        # just gets throttled.
        HighEfficiencyModeEnabled = true;
        URLAllowlist = [
          "org-protocol://*"
        ];
      };
    };
}
