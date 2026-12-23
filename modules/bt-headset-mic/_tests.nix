{ pkgs, script }:
let
  inherit (pkgs) lib;

  # A Bluetooth headset (device 70) and a sound card (device 50), both in a
  # profile with a mic. The headset's best playback profile without a mic is
  # a2dp-sink (2): the duplex one (3) has a mic and "off" is not A2DP.
  dump = pkgs.writeText "pw-dump.json" (
    builtins.toJSON [
      {
        id = 50;
        type = "PipeWire:Interface:Device";
        info = {
          props."device.api" = "alsa";
          params = {
            EnumProfile = [
              {
                index = 1;
                name = "a2dp-fake";
                priority = 1;
                available = "yes";
              }
            ];
            EnumRoute = [
              {
                direction = "Input";
                profiles = [ 0 ];
              }
            ];
            Profile = [ { index = 0; } ];
          };
        };
      }
      {
        id = 70;
        type = "PipeWire:Interface:Device";
        info = {
          props."device.api" = "bluez5";
          params = {
            EnumProfile = [
              {
                index = 0;
                name = "off";
                priority = 0;
                available = "yes";
              }
              {
                index = 1;
                name = "a2dp-sink-sbc";
                priority = 18;
                available = "yes";
              }
              {
                index = 2;
                name = "a2dp-sink";
                priority = 20;
                available = "yes";
              }
              {
                index = 3;
                name = "a2dp-sink-faststream_duplex";
                priority = 30;
                available = "yes";
              }
              {
                index = 4;
                name = "headset-head-unit";
                priority = 10;
                available = "yes";
              }
            ];
            EnumRoute = [
              {
                direction = "Input";
                profiles = [
                  3
                  4
                ];
              }
              {
                direction = "Output";
                profiles = [
                  1
                  2
                  3
                  4
                ];
              }
            ];
            Profile = [ { index = "PROFILE"; } ];
          };
        };
      }
    ]
  );

  # wpctl keeps the setting in $STATE/value and the headset's profile in
  # $STATE/profile, which pw-dump reports. $STATE/down makes WirePlumber
  # unreachable, $STATE/refuse makes it refuse the setting (wpctl still
  # exits 0), $STATE/stuck makes it ignore profile changes. Calls are logged
  # to $LOG/<name>.
  stubs = pkgs.runCommand "bt-headset-mic-stubs" { } ''
    mkdir -p $out/bin
    stub() {
      printf '#!${pkgs.runtimeShell}\n%s\n' "$2" > "$out/bin/$1"
      chmod +x "$out/bin/$1"
    }
    stub wpctl '
      printf "%s\n" "$*" >> "$LOG/wpctl"
      if [ -e "$STATE/down" ]; then echo "Could not connect to PipeWire"; exit 1; fi
      case "$1 $2" in
        "settings bluetooth.autoswitch-to-headset-profile")
          echo "Value: $(cat "$STATE/value")";;
        "settings --save")
          if [ -e "$STATE/refuse" ]; then echo "Failed to update and save setting"; exit 0; fi
          echo "$4" > "$STATE/value"; echo "Updated and saved setting";;
        set-profile*)
          [ "$2" = 70 ] || exit 3
          [ -e "$STATE/stuck" ] || echo "$3" > "$STATE/profile";;
        *) exit 3;;
      esac'
    stub pw-dump 'sed "s/\"PROFILE\"/$(cat "$STATE/profile")/" ${dump}'
    stub notify-send 'printf "%s\n" "$*" >> "$LOG/notify-send"'
    stub pkill 'printf "%s\n" "$*" >> "$LOG/pkill"'
  '';
in
# Run as the package's check, in a subshell so that its PATH of stubs stays
# there. It runs the script's source with bash: the package's own PATH would
# put the real commands before the stubs.
''
  (
    export LOG=$TMPDIR/log STATE=$TMPDIR/state XDG_STATE_HOME=$TMPDIR/xdg-state
    export PATH=${stubs}/bin:${
      lib.makeBinPath [
        pkgs.coreutils
        pkgs.gnugrep
        pkgs.gnused
        pkgs.jq
      ]
    }
    mode_file=$XDG_STATE_HOME/bt-headset-mic/mode
    # Fresh state: WirePlumber's setting VALUE, the headset in profile
    # PROFILE, the stored MODE (none if empty).
    setup() {
      rm -rf "$LOG" "$STATE" "$XDG_STATE_HOME"
      mkdir -p "$LOG" "$STATE"
      echo "$1" > "$STATE/value"
      echo "$2" > "$STATE/profile"
      if [ -n "''${3:-}" ]; then
        mkdir -p "''${mode_file%/*}"
        echo "$3" > "$mode_file"
      fi
    }
    run() { ${pkgs.bash}/bin/bash ${script} "$@"; }
    fail() {
      echo "FAIL: $*"
      for f in "$LOG"/* "$STATE"/*; do echo "$f:"; cat "$f"; done
      exit 1
    }
    expect() {
      [ "$(cat "$STATE/value")" = "$1" ] || fail "value: want $1"
      [ "$(cat "$STATE/profile")" = "$2" ] || fail "profile: want $2"
      [ "$(cat "$mode_file" 2>/dev/null)" = "$3" ] || fail "stored mode: want $3"
    }
    waybar_class() {
      [ "$(run waybar | jq -r .class)" = "$1" ] || fail "waybar class: want $1"
    }

    setup true 4
    run forbid || fail "forbid in the call profile"
    expect false 2 forbidden
    [ "$(grep -c "^set-profile" "$LOG/wpctl")" = 1 ] || fail "one profile switch"
    waybar_class forbidden

    setup true 2
    run forbid || fail "forbid in a playback profile"
    expect false 2 forbidden
    ! grep -q "^set-profile" "$LOG/wpctl" || fail "no profile switch from playback"

    setup false 2 forbidden
    run toggle || fail "toggle from forbidden"
    expect true 2 allowed
    waybar_class allowed

    setup true 4 allowed
    BT_HEADSET_MIC_WAYBAR_SIGNAL=8 run toggle || fail "toggle from allowed"
    expect false 2 forbidden
    [ "$(cat "$LOG/pkill")" = "-RTMIN+8 -x waybar" ] || fail "waybar signalled"

    setup true 2
    run apply || fail "apply without a stored mode"
    expect true 2 allowed

    setup true 4 forbidden
    run apply || fail "apply forbidden"
    expect false 2 forbidden

    setup true 2 forbidden
    waybar_class error

    setup true 2
    touch "$STATE/down"
    waybar_class error
    [ ! -e "$LOG/notify-send" ] || fail "waybar does not notify"
    ! run toggle 2>/dev/null || fail "toggle with WirePlumber down"
    grep -q critical "$LOG/notify-send" || fail "toggle notifies"

    setup true 4 allowed
    touch "$STATE/refuse"
    ! run forbid 2>/dev/null || fail "forbid refused"
    expect true 4 allowed
    grep -q critical "$LOG/notify-send" || fail "refusal notifies"

    setup true 4 allowed
    touch "$STATE/stuck"
    ! run forbid 2>/dev/null || fail "forbid with the headset stuck"
    grep -q "call profile" "$LOG/notify-send" || fail "stuck headset notifies"
    [ "$(cat "$mode_file")" = allowed ] || fail "stuck: mode kept"
  )
''
