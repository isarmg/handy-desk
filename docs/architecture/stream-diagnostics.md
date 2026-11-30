# Stream diagnostics

Check the session type before reading the numbers. This runbook covers
**Sunshine / Moonlight** when an Handy Desk controller connects to an Handy Desk desktop host.
The [native TCP/UDP transport](tcp-udp-session-transport.md) is a separate path
used by One-KVM native sessions and explicit LAN diagnostics.

## Current Sunshine / Moonlight baseline

Use paired builds from the same revision and connect authorized test devices
through the [normal app flow](../testing/lan-direct.md). The current client
requests H.264 SDR at 1280 × 720, 60 FPS, with a 6,000 kbps video target and
stereo Opus. Record the actual decoded size, controller display refresh and
codec. A target or a display refresh setting does not establish delivered FPS.

Start with Release builds. For more detail on Windows or Android, use a
`stream_debug` candidate from the same revision. This profile retains Release
optimization with debug assertions. The native binary marker check identifies a
diagnostic build; it does not establish which backend produced a log entry.

| Measurement | Source and interpretation |
| --- | --- |
| Codec, target and receive rate | Use detailed session statistics on desktop or the session statistics on mobile. The video target is the requested bitrate, not a host encoder reading. The receive rate counts video sent to decode and Opus passed to playback, not full link traffic. |
| Received FPS | Counts complete H.264 access units admitted to the decoder. Units discarded while waiting for a suitable keyframe are not counted. This is not a socket loss counter. |
| Decode FPS and p50/p95 | Count and time successful immediate decoder output calls. Android can publish later from a separate decoder poll; those outputs are not included in these decode counters. |
| UI submission and queue p95 | Count newly accepted images and measure frame-ready-to-UI-acceptance time. A local mailbox drop is a replaced or stale image, not a network loss. These metrics do not measure GPU completion or physical presentation. |
| Displayed motion and missed frames | Record platform presentation intervals and check unique visible frames against source frame numbers. Compositor events can repeat the same image; count duplicate or skipped source frames separately. |

Debug-assertion builds emit the common `session_pipeline` sample except on iOS.
On Android the tag can be read with `adb logcat -v epoch -s NativeClient:I` on an
authorized test device. The current Moonlight path does not populate RTT or use
the legacy Android direct decoder-to-Surface submission counter. Record
unavailable metrics as unavailable, not zero. Use host logs for start/stop and
encoder/backend evidence where available; the old `host_*_pipeline` and
`client_udp_video_*` tags are not Sunshine/Moonlight network measurements.

## Native A/B measurement plan

Before collecting live results, use the unchanged
[native streaming checks](../../.github/workflows/native-streaming.yml) as the
local build and unit-test checklist. They cover the pinned Moonlight and host
adapters. The native decoder test also feeds saved H.264 data into the actual
[decoder adapter](../../src/gpui_session/moonlight_video.rs). These checks do
not measure capture, network recovery or presentation on a physical device.

1. Record both build IDs, OS and device/GPU, actual encoder and decoder where
   available, capture and display refresh settings, and the trace time window.
   Use the same moving test pattern with visible source frame numbers. Exclude
   warm-up; for example, record 60 seconds after 10 seconds of warm-up and
   repeat each case three times. Keep display, power and thermal settings fixed.
2. Compare a clean wired LAN with one fixed weak-link profile on an isolated
   test network. If a phone cannot use wired Ethernet, keep the lab AP and radio
   conditions fixed and label that baseline. Example weak fixture: a 12 Mb/s
   media-direction cap, 40 ms added RTT and a 200 ms interruption at second 30
   of the sample, with no other induced loss. Record the actual settings and
   reuse the same schedule for both builds.
3. Record connect-to-first-visible-frame time, received/decoded/submitted FPS,
   decode and UI queue p95, local mailbox drops, visible long intervals and
   audio interruptions. Report p50/p95 presentation intervals and time to
   recover after the programmed impairment. Use a common clock or film both
   screens for cross-device latency. Do not claim end-to-end latency by
   adding percentiles from separate stages.

| Native lane | What to verify on physical devices |
| --- | --- |
| Windows 11 x64 desktop | Identify the Sunshine capture and encoder in use. Check native FFmpeg decode and GPUI presentation on the controller. Record a presentation trace and verify that disconnect/reconnect does not retain old images. |
| Linux x64 Wayland desktop | Run in the logged-in compositor session. Verify the decoded NV12 buffer is handed to the GPUI view and released on teardown. Record the compositor and driver with the presentation evidence. |
| macOS 26 Apple Silicon desktop | Use the normal packaged host and its existing OS permissions. Check FFmpeg decode and Metal presentation on the controller; compare queue time and display intervals separately. |
| Android ARM64 | Measure MediaCodec decode into NV12 buffers and GPUI acceptance separately from SurfaceFlinger presentation. Use the [Perfetto collector](../../tools/diagnostics/collect-android-streaming-trace.ps1) where available. Check rotation and background/foreground without stale frames. |
| iOS and iPadOS 26 | Verify VideoToolbox surfaces reach the GPUI view and are released on disconnect and app suspension. Use session statistics and on-device presentation evidence, not a `session_pipeline` log. |

The current application mailbox holds one desktop frame or two mobile frames.
Keep mailbox drops distinct from decoder backlog and the compositor queue.
Check that playback recovers without stale frames, buffers are returned after
teardown, and an audio and input replay still works on each changed lane.

Build, link and package checks are necessary but do not establish live playback
performance. Recheck any improvement in the normal Release package. Share
aggregate results; remove device identifiers, addresses and private settings
from any trace excerpt.

## Historical diagnostics

Old UDP order, retransmission and FEC logs describe the legacy native transport,
not the current Sunshine/Moonlight comparison. For the transport scope and
historical high-refresh evidence, see [TCP/UDP sessions](tcp-udp-session-transport.md)
and [native session performance](session-performance.md).
