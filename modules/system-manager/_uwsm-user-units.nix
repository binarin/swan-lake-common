# The user units under the uwsm package's lib/systemd/user. Listed here
# rather than read from the package, which would build uwsm during
# evaluation (import from derivation). tests.uwsm-user-units fails when
# the package's directory and this list differ.
[
  "app-graphical.slice"
  "background-graphical.slice"
  "fumon.service"
  "session-graphical.slice"
  "wayland-session-bindpid@.service"
  "wayland-session-envelope@.target"
  "wayland-session-pre@.target"
  "wayland-session-shutdown.target"
  "wayland-session-waitenv.service"
  "wayland-session-xdg-autostart@.target"
  "wayland-session@.target"
  "wayland-wm-app-daemon.service"
  "wayland-wm-env@.service"
  "wayland-wm@.service"
]
