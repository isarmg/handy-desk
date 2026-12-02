# GPUI Linux native preview

## Scope

The Linux x86_64 package runs in a logged-in Wayland desktop session. Sunshine
provides capture, encoding, audio and input on the host. The controller uses
Moonlight for Handy Desk desktop sessions. Keep the desktop app open while hosting.

The default desktop build includes controller and host mode. After signing in, open
被控设置 in the same window and enable hosting. Run `./launch.sh --host` to open the
settings page directly. [Authorized direct connections](../testing/lan-direct.md)

## Build and package

Use Rust from `rust-toolchain.toml`, a native x86_64 Linux build environment,
Clang/libclang, pkg-config, the repository-pinned vcpkg codecs (FFmpeg, Opus, VPX,
AOM and libyuv), and the native development libraries used by GTK3, GLib,
GStreamer, PulseAudio, D-Bus, Wayland, Fontconfig, OpenSSL and xkbcommon.
Set `VCPKG_ROOT` to the pinned installation with the `x64-linux` triplet. The live
build follows the existing vcpkg codec path; `linux-pkg-config` is a separate core
build option and is not implicitly enabled by the live application.

From the repository root:

```sh
.github/scripts/check-gpui-linux.sh preflight
.github/scripts/check-gpui-linux.sh check
.github/scripts/check-gpui-linux.sh test
cargo build --locked --release --manifest-path apps/desktop/Cargo.toml
python3 .github/scripts/build-gpui-sunshine.py --platform linux-x86_64 \
  --build "$PWD/target/sunshine-build" --output "$PWD/target/sunshine-package"
SUNSHINE_STAGE="$PWD/target/sunshine-package" \
  packaging/gpui-linux/package.sh 4.0.0-beta.1 /path/to/release/handy-desk /path/to/artifacts
```

The same executable serves both roles. The archive contains the capture engine,
its shaders and input-device permission rules under `sunshine/`. It also includes
the user-session launcher, license and a SHA-256 checksum sidecar. The desktop
workflow lists the native build dependencies for the capture engine.
[Linux build workflow](../../.github/workflows/gpui-unix-beta.yml)

## Runtime requirements and remaining acceptance

- Start `launch.sh` as the logged-in desktop user. Keep the `sunshine/` directory
  beside `handy-desk` so the host can find the bundled engine and its shaders.
- Sunshine selects a capture backend available to the Wayland session. For
  portal-based capture, use PipeWire, session D-Bus and a matching
  xdg-desktop-portal ScreenCast backend. Approve screen sharing when prompted.
- Sunshine uses virtual input devices for remote keyboard and pointer input. The
  package includes `sunshine/60-sunshine.rules` for the host's udev configuration.
- Capture and playback use PulseAudio-compatible audio. On PipeWire desktops,
  use `pipewire-pulse` and verify that the appropriate audio device is available.
- Each role uses a private device identity for its signed-in account. The host
  runs for the duration of the foreground application.
- Hardware codec availability is probed at runtime. Verify the actual capture,
  encoder and controller decoder on the machines you plan to use.

On physical Linux desktops, connect and reconnect, approve and cancel portal
permission when the portal is used, and verify scaled pointer coordinates, non-US
keyboard input, held-key release on focus loss, audio capture and playback. Close
the host and confirm the controller disconnects. Test each compositor you deploy.
In the extracted package, check native dependencies with `ldd ./handy-desk`
and `ldd ./sunshine/sunshine`.

## Validation boundary

Native CI compiles and tests the desktop feature set and checks the combined
package. Wayland capture, input and audio require the physical-device tests above.
