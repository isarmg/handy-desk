# GPUI macOS native adaptation

Target: macOS 26, Apple Silicon (`aarch64-apple-darwin`). The desktop bundle includes controller and foreground host modes. This path uses the vendored GPUI macOS/Metal
backend and native Rust session core. This is the macOS product UI entry.

## Build on an Apple Silicon Mac

Use the repository-pinned Rust toolchain, full Xcode with the Metal compiler,
and the repository-pinned vcpkg manifest with `arm64-osx` dependencies. Set
`VCPKG_ROOT` to that prepared checkout. The native dependencies include libvpx,
libyuv, Opus, AOM and FFmpeg. Do not reuse Windows/Linux build artifacts.

```sh
export MACOSX_DEPLOYMENT_TARGET=26.0
export VCPKG_DEFAULT_TRIPLET=arm64-osx
export CARGO_TARGET_DIR="$PWD/target/gpui-desktop"
cargo build --locked --release \
  --manifest-path apps/desktop/Cargo.toml \
  --target aarch64-apple-darwin
python3 .github/scripts/build-gpui-sunshine.py --platform macos-arm64 \
  --build "$PWD/target/sunshine-build" --output "$PWD/target/sunshine-package" \
  --cmake-arg=-DCMAKE_OSX_ARCHITECTURES=arm64 \
  --cmake-arg="-DICU_ROOT=$(brew --prefix icu4c@78)" \
  --cmake-arg="-DOPENSSL_ROOT_DIR=$(brew --prefix openssl@3)" \
  --cmake-arg="-DOpus_ROOT_DIR=$(brew --prefix opus)"
SUNSHINE_STAGE="$PWD/target/sunshine-package" python3 packaging/gpui-macos/package.py \
  --binary "$CARGO_TARGET_DIR/aarch64-apple-darwin/release/handy-desk" \
  --version 4.0.0-beta.1 \
  --output "$PWD/dist/HandyDesk.app"
```

The macOS native core dependency enables `screencapturekit` for system audio.
Hardware codecs remain capability-probed; Apple Silicon
is not itself proof that a specific codec/profile works in a live session.

The packager checks the actual Mach-O executable, arm64-only architecture,
macOS deployment target 26.0 and linked native library paths before creating
an app. Non-system dylibs fail packaging rather than producing a bundle that
only runs on the build machine. Build static codec dependencies. The combined
bundle uses identifier `org.sarmg.handydesk.desktop` and executable `handy-desk`, with
the capture engine nested at `Contents/Helpers/Sunshine.app`. The beta revision
plus one is the bundle build counter, while the three-component release version
is the short version. The output must not already exist.

Packaging does not execute the binary, sign/notarize the app, install it, alter
Gatekeeper, grant permissions, or register launch services. An unsigned candidate
is not a distribution-ready release.

## Permissions and lifecycle

After signing in, select 「设置」 on the first device row, 「本机」, and enable hosting there.
Keep the app open in the logged-in desktop session. There is no GPUI macOS launchd installer or
login-window host support. Do not reuse the legacy RustDesk service/update
installer: use the GPUI desktop bundle.

The Host requires Screen & System Audio Recording for capture and Accessibility
for injected input. Existing native permission checks are
`platform::macos::is_can_screen_recording(false)` and
`platform::macos::is_process_trusted(false)`; `false` does not prompt or grant.
Input Monitoring can affect keyboard-layout handling, and microphone access is
needed only for an explicitly selected microphone source. The GPUI settings UI
does not yet provide a complete macOS permission onboarding flow. Review grants
in System Settings and restart when macOS requires it. Controller should not be
blocked on Host capture/input privileges merely to control another computer.

Do not infer permission from a successful build or bundle creation. macOS privacy
identity depends on the final application/signature; grants for an older
application do not establish permission for this bundle.

## Virtual external displays on macOS 27

An Apple Silicon Host can add virtual external displays on macOS 27 or later
when the CoreGraphics virtual display API is available. The displays extend the
Mac desktop and appear in System Settings under Displays and in the controller's
display picker.

On the Host, expand **设置** in the **本机** row and use **+** or **−** under
**虚拟显示器** to change the display count. An authorized desktop or mobile controller with control
permission can use the same count controls in its session display settings to
manage the Host's Handy Desk virtual displays.

The default is manual removal. Displays remain available after the last
controller disconnects. Reduce the count to remove displays or set it to zero
to remove all Handy Desk virtual displays. Exiting the Host releases the native
display objects.

With the graphical Host running in the same desktop session, use the executable
from that installation to query, create, or remove displays. Pass
`"persistent": false` for a configuration scoped to the running Host.

```sh
host="/Applications/HandyDesk.app/Contents/MacOS/handy-desk"
"$host" --virtual-display-status
"$host" --virtual-display-configure '{"count":1,"modes":[],"persistent":false}'
"$host" --virtual-display-configure '{"count":0,"modes":[],"persistent":false}'
```

## Rendering, input and audio boundaries

- GPUI uses its native Metal window renderer on macOS. Remote video still passes
  through the CPU-backed frame mailbox and GPUI image upload; this is not a
  VideoToolbox-to-Metal zero-copy decoder surface implementation.
- Host-side `server::connection::Retina::on_mouse_event` already converts frame
  coordinates to macOS logical coordinates around the display origin. GPUI must
  not divide coordinates by the display scale again. The existing native
  `retina` test covers a scale-two display with a nonzero origin.
- Modifier/key normalization, held-key release, Retina scaling, mixed-DPI monitor
  switches and high-resolution trackpad scrolling need native acceptance. Existing
  pure Rust input tests cannot establish AppKit event behavior or system shortcuts.
- ScreenCaptureKit supplies the existing native system-audio capture backend;
  playback uses the existing client audio path. Capture permission, restart and
  audio-device changes must be tested on macOS, not inferred from linkage.

## Validation and release gate

Portable packaging checks:

```sh
python3 .github/scripts/test-gpui-macos-package.py
```

On the native runner, build and test the combined feature set with the exact lockfile,
then package the release binary. Exercise `--help` and the
headless codec probe (`--check-hwcodec-config --stdout`) before interactive tests.
Do not run a host/service or change privacy grants as a build smoke test.

Before calling the macOS candidate usable, record physical-Mac evidence for:

1. Both modes launch from the same bundle on macOS 26 without missing dylibs.
2. Controller connects/authenticates, receives video/audio, reconnects, and closes
   without leaving remote keys/buttons held.
3. Host capture and input work after user-granted permissions; denial is visible
   and does not masquerade as a working remote desktop.
4. Command/Control/Option, shifted release ordering, Retina/mixed-DPI displays,
   monitor changes, resize and trackpad scrolling behave correctly.
5. System audio, mute, device changes and permission revocation/recovery work.
6. Sustained frame pacing, CPU/GPU usage and memory are measured on actual hardware.
7. On macOS 27, add a virtual display, drag a window onto it, and select it from
   an authorized controller. Disconnect and reconnect, confirm the display is
   still available, then remove it explicitly. Verify capture moves to a
   remaining display and exiting the Host releases any virtual displays still
   present.

Linux-hosted metadata/plist tests are not a macOS compile, native runner result,
physical-device acceptance, signing or distribution approval.
