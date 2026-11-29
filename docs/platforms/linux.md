# GPUI Linux native preview

## Scope

Native Linux x86_64, Wayland desktop sessions only. Controller and foreground host
use the existing managed session transport, codec and portal backends. This is not
an unattended host installer; no system service, root access, device permissions
or compositor policy is changed. Keep the host application open.

The default desktop build includes controller and host mode. Open 被控设置 from
the controller to launch host mode, or run `./launch.sh --host` after packaging.
Sign in to each role you use. The application uses CPU-backed BGRA presentation.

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
XSCC_SUNSHINE_STAGE="$PWD/target/sunshine-package" \
  packaging/gpui-linux/package.sh 4.0.0-beta.1 /path/to/release/xscc-desktop /path/to/artifacts
```

The same executable serves both roles. The archive contains the capture engine,
its shaders and input-device permission rules under `sunshine/`. It also includes
the user-session launcher, license and a SHA-256 checksum sidecar. The desktop
workflow lists the native build dependencies for the capture engine.
[Linux build workflow](../../.github/workflows/gpui-unix-beta.yml)

## Runtime requirements and remaining acceptance

- Start `launch.sh` as the logged-in desktop user. Do not use sudo. The launcher
  rejects root and a missing Wayland session indicator; it does not prove the
  compositor or portal is reachable.
- Host capture requires PipeWire, its GStreamer integration, session D-Bus and
  a matching xdg-desktop-portal backend supporting ScreenCast/RemoteDesktop.
  Portal consent remains mandatory. Cancellation must not grant capture/input.
- Foreground input uses the portal RemoteDesktop session. The legacy `--server`
  path selects uinput helpers and is outside this package's supported scope.
- Linux host audio starts the existing `_pa` listener in a dedicated thread at
  GPUI host initialization, so native capture can feed the existing audio service.
  It serves the audio service using a PulseAudio monitor source. Playback also
  uses PulseAudio; PipeWire desktops need PulseAudio compatibility (`pipewire-pulse`).
  Missing devices and listener errors use the existing backend logging. Thread
  creation errors are returned to initialization. No audio device is opened until
  an audio client connects. Existing live listeners are not replaced.
- Each role uses a private device identity for the signed-in account. No system-level
  lifecycle or automatic login-screen startup is provided for this package.
- Hardware codec availability is runtime-probed, not inferred from model names.
  A successful build does not validate a driver, actual encoder/decoder or display.
- Existing GPUI limitations include no remote cursor callbacks in its session
  handler and clipboard integration remaining disabled; do not promise these.

On physical Linux desktops, accept both controller and foreground host: connect
and reconnect; approve and cancel portal permission; switch displays; verify
scaled pointer coordinates; test non-US keyboard layout, held modifiers and focus
loss; play/capture audio; close the host and verify disconnect. Test both supported
GNOME/KDE portal implementations available to the deployment rather than treating
one compositor as proof for another. Verify the package's `ldd` output has no
missing libraries before launch. Do not add blanket permissions to make a test pass.

## Validation boundary

Native CI compiles and tests the desktop feature set and checks the combined package. Local library tests and archive checks can run without a compositor;
they do not establish a working Wayland capture or input session. The Linux audio
listener hook is limited to `gpui-host`; other GPUI platforms retain their own
native startup and permission paths.
