# GPUI source provenance

This directory contains the GPUI implementation maintained by XSCC.

Initial source: [zed-industries/zed](https://github.com/zed-industries/zed), commit
[`28d0a3547f16b9609b301b48ab363bfca649c864`](https://github.com/zed-industries/zed/tree/28d0a3547f16b9609b301b48ab363bfca649c864).
The machine-readable inventory is [upstream.json](upstream.json).

## Scope and licensing

The source import reduced the upstream workspace from 28 to 20 members.
The current workspace contains 14 members. It keeps native platform backends, required build dependencies,
core tests, benchmarks, shaders, resources, and their font licenses. iOS remains
available for future client work; the Web backend has been removed.

Original Apache-2.0 attribution and the root Apache/GPL license texts are
preserved. Font licenses remain beside their fonts. License symlinks were
materialized as ordinary files.

The Zed editor application, unrelated crates, Git metadata, upstream workflows,
and agent instructions are not included. The root Cargo manifest contains only
the required dependency declarations, inherited package fields and lints.
Retained external dependencies keep their original versions and Git revisions. The upstream workspace's patches and build profiles are not imported:
Cargo already ignored those root patches/profiles when XSCC consumed GPUI as a
Git dependency. XSCC's consuming workspace lockfile governs application builds.
The standalone lockfile is seeded from the pinned upstream lock, pruned to this
closure, with the five formerly patched dependencies resolved normally through
their unchanged manifest constraints.

## Initial XSCC changes

The existing reviewed Windows immutable shared-surface experiment is incorporated
into the source (the former `0001-windows-immutable-surface.patch`), including its
example and WARP regression tests. The initial import matched that patch exactly.
The changed paths, including subsequent maintenance, are listed in `upstream.json`.

`WindowsSurface` remains experimental: it requires a separately owned immutable
opaque SDR BGRA D3D11 texture with keyed-mutex synchronization. The renderer
imports it on each draw; it is not a production decoder-slot lease mechanism.
The application must explicitly construct this surface to use the new path.
Vendoring does not switch XSCC's existing CPU presentation path or enable
shared-texture presentation for production sessions.

XSCC maintains this source tree independently. The original commit records the
import and attribution.

## Rust 1.99 maintenance

The GPUI crate now declares Rust 1.99 as its minimum toolchain. Its `phi()` helper
uses `std::f32::consts::GOLDEN_RATIO` instead of an approximate literal, satisfying
Rust 1.99 Clippy without a lint suppression. Both values have identical `f32`
bits (`0x3fcf1bbd`), so the returned layout fraction is unchanged. Dependency
versions and the pinned upstream revision are unchanged.

## Windows surface acquisition

Shared-surface drawing now uses zero-timeout mutex acquisition. A busy surface
fails the draw without presenting an incomplete frame; another application draw
is required to retry. The WARP fixture includes consumer contention coverage.
This changes only the experimental surface path, not application video sessions.

## Native workspace simplification

The application uses `gpui_platform` as its single GPUI facade, importing it as
`gpui`. Linux defaults and facade features enable Wayland without X11.
The direct Linux backend still contains its optional X11 implementation.

`SharedString` is an internal `gpui` module, retaining the `gpui::SharedString`
public API and string serialization. The former standalone crate is removed.

The Web backend, two network-image demos, unused optional GitHub downloader,
and six associated tooling packages are removed. The three style tests formerly
run through the performance harness now use ordinary `#[test]` attributes with
the same assertions. Core tests, benchmark support, and Windows WARP tests remain.

## Video image ownership and ordered uploads

`RenderImage::from_bgra` retains an owned, packed pixel buffer until the final
image reference is released. `Window::replace_image` explicitly invalidates the
previous image, like `drop_image`, and reuses a same-sized atlas tile only when
the backend provides an ordered upload. DirectX uses its existing
`UpdateSubresource` upload; WGPU snapshots upload bytes and submits them on its
existing render queue. Metal retains the fresh-image path. Size changes,
device loss, unsupported backends and failed uploads retain the fresh-image
fallback. No decoder texture is imported or reused through this API.

Core image/atlas tests cover retained ownership, replacement failure, changed
size and device reset. WGPU tests cover upload storage reuse and pixel swizzling.
Physical GPU throughput and actual screen presentation require device testing.

## Application-painted pointers

`CursorStyle::Hidden` clears the native pointer on Windows, registers a transparent
NSCursor on macOS, and uses `wl_pointer.set_cursor(None)` on Wayland. Wayland skips
cursor-shape-v1 for this style, including pointer entry and restore-after-typing.
Regular controls restore their existing cursor styles. The optional, non-product
X11 backend explicitly uses its arrow fallback. Mobile backends retain their
existing system pointer behavior.

## Reversible mobile session presentation

`Window::set_remote_session_presentation(bool)` is an opt-in request with a
default platform no-op. Existing desktop fullscreen and inactive mobile paths
are unchanged. Android posts to the existing Java main-thread bridge; the
application's isolated `RemoteSessionPresentation` helper snapshots requested
orientation and AndroidX compat system-bar visibility/behavior. It requests
sensor landscape and transient swipe-reveal system bars without hiding the IME
or changing text-input configuration. Exit, Activity stop/destroy and window
drop restore the original request and bars.

The application JNI entry is
`org.sarmg.nativeclient.smoke.SmokeActivity.setRemoteSessionPresentation(boolean)`;
`packaging/gpui-android/app/privacy-rules.pro` keeps that exact member name.
The companion Java helper lives beside the existing application bridge, while
`AndroidImeBridge`'s text-input implementation is unchanged.

UIKit applies per-controller landscape/status-bar/home-indicator preferences,
requests public window-scene geometry, and restores the inherited controller
policy and previous scene orientation on exit/background/window close. iPad
multiwindow geometry requests may be declined; errors are logged and existing
actual bounds, safe-area and keyboard notifications continue to drive layout.
Active UIKit session presentation also requests the current screen's maximum
frame rate through the existing `CADisplayLink.preferredFrameRateRange`, restoring
`CAFrameRateRangeDefault` on exit/background. The product iPhone plist enables
`CADisableMinimumFrameDurationOnPhone`; the OS can still limit actual cadence for
power or thermal conditions. Android retains its existing reversible window
refresh-rate request. No additional display clock or decoder is introduced.

No private orientation KVC, forced iPad fullscreen, dependency, or decoder change
is introduced. Native compilation and physical-device acceptance are separate;
no device rotation/immersive-mode success is claimed from source inspection.

## Test-only painted image observation

`Window::painted_images()` is available only under `cfg(test)` or the
`test-support` feature. It clones the last rendered frame's polychrome sprites
so application scene regressions can inspect actual image bounds, clipping and
texture UV mapping. This is a test observation interface; it does not change
the production renderer, layout engine or `Img` behavior. It does not establish
test completion, physical GPU output or mobile-device acceptance.

Remote-session entry uses a non-rotating native orientation update so the application can reveal its stable video viewport with a short curtain animation. Android restores its original fullscreen/rotation policy after the session; its supported non-multiwindow fullscreen request stays active during the session so clearing the flag cannot reopen the status bar. API29 keeps its IME resize fallback. UIKit uses the public per-update non-animation API, without changing global animation settings.


`Window::rotate_remote_session()` is an opt-in local mobile orientation toggle
with a default platform no-op. Android changes the active Activity's requested
portrait/landscape orientation through the same Java UI-thread bridge; UIKit
updates only the active session's controller policy and public scene geometry.
Exit restores the original orientation policy. The application control remains
an overlay and does not request a remote display mode or change desktop windows.

## Module and dependency consolidation

`gpui_support` owns shared collections, process launch and diagnostics. GPUI
owns style refinement types and public exports, with their derive macro in
`gpui_macros`. The HTTP client package is now `ui_http_client` and the native
scheduler is `gpui_task_scheduler`. The GPUI facade still provides
`gpui::http_client`.

The unused GitHub release client, vector map, browser threads and browser
tracing integration are removed. The sum tree uses the optional `tracing`
feature for instrumentation and the shared test logger for test diagnostics.

Window focus management, typed handles and window tests are in separate
modules. The GPUI facade continues to export the window and focus types.

The WGPU renderer uses the shared CSS font matcher on Linux. Font loading and
rasterization remain with the platform text system. Apple retains its Core Text
integration through the font loader, which uses the same style matcher.
