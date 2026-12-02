Handy Desk GPUI Linux foreground preview

Extract the entire archive, then run ./launch.sh from a logged-in Linux x86_64
Wayland desktop. Do not run as root. This archive does not install a system
service, modify input-device permissions, or configure unattended access.

The main window shows remote devices and local host settings. Sign in once,
then enable hosting in the local settings. Keep the application open while hosting.
The embedded Sunshine process uses your logged-in desktop session. Approve screen sharing if your
desktop portal asks. The included sunshine/60-sunshine.rules documents the
input-device access required for remote keyboard and pointer input. The
sunshine/60-sunshine.conf example loads the uhid module for virtual gamepads.

Runtime prerequisites include a compatible Wayland compositor, the session D-Bus,
xdg-desktop-portal with your compositor's RemoteDesktop/ScreenCast backend,
PipeWire plus its GStreamer plugin, a PulseAudio-compatible audio server (including
pipewire-pulse), GTK3/GLib, libpulse, libxkbcommon, Fontconfig, and the dynamically
linked libraries required by this build. Use ldd ./handy-desk to identify
missing shared libraries. For host-only dependencies, use ldd
./sunshine/sunshine. Keep the entire sunshine directory beside the executable.

The user-session host uses the desktop compositor. Run hosting from a logged-in
desktop session.
No physical-device, compositor, audio or hardware-codec acceptance is implied by
a successful build. Hardware codec availability is selected by runtime probing.

Test display switching, keyboard layout, pointer alignment, focus-loss key release,
audio playback/capture, permission cancellation and reconnect on actual devices.
