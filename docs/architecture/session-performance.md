# Native session performance

## 2026-11-16: Android atlas uploads and bounded frame bursts

Android now uses swizzled RGBA atlas storage when supported, avoiding the costly
BGRA transfer path observed on the Xiaomi 13 while preserving packed BGRA input.
Real-device beta.9 measurements reduced UI queue delay, but UI acceptance remained
below decode FPS. A bounded spare decoded frame improved measured UI acceptance
from a median of 85.5 to 94 FPS, with an additional approximately 7.4ms of queue
latency. It skips overdue backlog without losing the final static image, but
does not yet sustain 120 FPS. See the
[measurement and validation limits](../testing/evidence/2026-11-16-android-ui-upload.md).


## 2026-11-16: retain the layout captured before virtual monitor arrival

A protected local test caught Windows restoring its cached VDD layout during
PnP arrival: the existing physical primary became secondary before our CCD
configuration began. The test aborted and confirmed withdrawal after 17 seconds.
Configuration had captured the original layout for rollback but built its
successful layout from the already changed desktop.

VDD count changes now seed CCD configuration from that existing pre-operation
snapshot, retaining only targets still available after PnP. New owned monitors
are placed by the existing adjacent-screen algorithm. Mode-only changes take
a current snapshot and retain their existing placement behavior. There is no
extra detach/reattach, primary promotion, registry reset or retained lifecycle
state. The pure topology regression covers cached new-primary paths and removed
targets; the existing disposable-runner test verifies surviving display modes
and positions across real 60/120/240-Hz changes and withdrawal.

Regression surface: `configuration.rs` passes its existing snapshot;
`topology.rs` builds the owned-display layout from it; `presentation.rs` captures
the current layout for a mode-only change. The installer test script runs the
existing topology test executable before its isolated driver check. No Android,
transport, driver binary, authentication or binding format changes.

## 2026-11-16: repaint the mobile session when its content changes

A second ordinary-screen sample had the Xiaomi display at 120 Hz with no UID
frame-rate override. SurfaceFlinger recorded about 88 application buffer
presentations/s while the remote source was 60 FPS. The mobile session's
next-frame pump unconditionally invalidated the full session view on every
display callback, including callbacks that consumed no image. This is additional
rendering work; buffer presentations are not unique remote frames or scanout.

The pump still runs on the display clock, but consuming a new video frame now
invalidates the session view. First-image/error transitions retain invalidation,
and the existing asynchronous mailbox/event wake still invalidates cursor and
session-state changes. Input, keyboard, menu, rotation and animation handlers
retain their explicit notifications. No new queue, timer, shared API or retained
state is introduced.

Changed runtime file: `apps/mobile/src/session_view.rs`, Android/iOS native
session redraw demand only. Android package code advances to 40005 to permit an
in-place update. End-to-end throughput and these interactive paths require
physical-device verification of the resulting candidate.

## 2026-11-16: do not delay ready UDP batches behind timer ticks

The beta.4 Xiaomi session was reported at 80–90 received/decoded FPS and about
70 UI submissions/s. Its matching 120-FPS Host samples produced roughly 80–100
fresh frames/s: capture cost 4–5 ms, encoding 3–4 ms and producer handoff about
3 ms. These measurements do not establish a fixed 60-Hz renderer limit.

The Host UDP loop waited on `sleep_until(Instant::now())` even when a batch was
ready to send. Tokio rounds that deadline up to its next millisecond tick; the
existing 16-datagram fairness budget therefore acquired an unintended timer
delay between ready batches. The loop now waits only for future deadlines.
Actual pacer waits, including waits below one millisecond, retain their deadline
instead of repeatedly treating them as immediately sendable. The existing task
yield remains; no spin loop, extra media queue, bitrate increase or congestion
bypass is introduced.

Changed runtime file: `crates/session-transport/src/lib.rs`, Host UDP scheduling
only. A regression polls an already-due send slot and a future send slot: the
old timer path returns pending for a due slot, while the corrected path is ready
and preserves future pacing. Device FPS after installation must be recorded
separately; this scheduling correction alone does not prove 120-FPS acceptance.
Android decoding, UI submission accounting, display configuration, primary-screen
selection and GPU-retirement guards are unchanged.

## 2026-11-15: preserve Android hardware-decoder presentation timestamps

MediaCodec's input path discarded each encoded frame's millisecond PTS and
submitted zero for every buffer. It now passes that same timestamp to the NDK
in microseconds, with checked conversion before acquiring an input buffer. Both
Android AVC/HEVC decoder entry points carry their existing frame PTS; other
platform codec APIs and the wire format are unchanged. No new scheduling queue,
frame clock or timestamp state is added. Existing buffer release, pending-output
accounting and per-output publication remain.

The Xiaomi logs repeatedly report a 60-FPS player hint and stop/start estimates
despite a 120-Hz window request. Zero input timestamps are a concrete data-loss
bug; whether they trigger that OEM display policy requires device verification.
The temporary 30-second Android minimum-refresh comparison did not remove the
60-Hz vote, and its original unset value was verified restored.

Changed runtime files: `libs/scrap/src/common/mediacodec.rs` accepts and validates
PTS for the Android NDK; `libs/scrap/src/common/codec.rs` forwards PTS in its two
MediaCodec-only branches. The existing NDK-boundary regression verifies actual
submitted timestamps (0, 8000, 17000 us), rejects negative/overflow values before
queueing and retains the existing output/backpressure cases. Android's package
code advances to 40004 for an in-place update retaining app data.

## 2026-11-15: restore delta overlap after beta.3 regression

The beta.3 device samples exposed a cost the transport-only fixture did not
measure: waiting for every frame's complete transmission added approximately
7.5 ms per frame on this Windows host. The 120 FPS session averaged 68 fresh
frames/s (capture 3.9 ms, encode 2.9 ms, send barrier 7.5 ms). Ordinary-screen
capture also lost throughput. A loopback payload count cannot validate the
capture/encode/network pipeline's overlap.

Only keyframes now hold the producer until their initial transmission completes.
Delta frames release it when dequeued, allowing the existing bounded lookahead
to overlap the next capture/encode with UDP sending. This keeps deltas from
waiting behind the large initial keyframe while avoiding a per-frame wire
completion barrier. Delta expiry, queue bounds, reference-gap checks, initial
keyframe recovery and bandwidth feedback remain. Terminal callbacks release
only keyframes that were not already released at dequeue.

The Xiaomi 13 simultaneously reported a system-wide
`PRIORITY_MIUI_REFRESH_RATE` maximum of 60 Hz, while Handy Desk's window requested mode
2 and 120 Hz. During the virtual-screen session received/decoded rates were
approximately 65–76 FPS and submitted rates 51–58 FPS. The phone refresh policy
must be checked independently of the host regression; no renderer change is
justified by those target-versus-actual values alone.

Changed runtime file: `crates/session-transport/src/lib.rs`, host-only producer
release points for initial delta and keyframe transmissions. No display, driver,
client decoder or renderer path changes are part of this correction.

## 2026-11-15: bound UDP production to initial transmission completion

On the Xiaomi 13, the 1080p/120 Hz/8 Mbps session configured Qualcomm HEVC at
120 FPS, but Android recorded only 784 decoder outputs over 51.307 seconds.
During the same session the host produced and enqueued 115–119 frames/s for
several seconds. Enqueue counts do not prove delivery. A physical-screen
comparison received and decoded approximately 60 frames/s with the phone display
running at 120 Hz; this does not validate the high-rate virtual-screen case.

The v4 UDP publication path excluded its producer from the existing frame-fetched
barrier. At 120 FPS, a large initial keyframe filled the two-frame queue; admitted
deltas could also expire behind that keyframe. Dropping reference frames forced
another keyframe and repeated the cycle. A real loopback socket regression at
8 Mbps with a 300 KB initial keyframe and 4 KB deltas produced 361 frames but
delivered only 9 over three seconds before the correction.

The host now participates in the existing producer barrier. Its UDP sender
releases that barrier after a frame's initial transmission completes or is
discarded, rather than at enqueue or dequeue. Retransmissions do not release a
subsequent frame's barrier. The congestion estimator also recognizes this
waiting producer without requiring an already queued successor, preserving
encoder bandwidth feedback on a constrained path. Frames discarded before UDP readiness, full queue
admission and format replacement also release the producer. The old queue bound,
wire bitrate ceiling, delta deadlines, authenticated delivery and keyframe gap
checks remain. This prevents production of dependent frames while the initial
keyframe is still being serialized; it does not grow the queue or weaken loss
recovery. The same regression delivered 313 of 314 produced frames with zero
refresh requests over three seconds after the correction. Those are transport
fixture measurements, not an Android high-refresh acceptance result.

Changed runtime paths: `crates/session-transport/src/lib.rs` adds the host
producer's release notification at initial-send completion/discard;
`src/server/connection.rs` registers that notification and restores participation
in the existing capture/encode barrier. TCP-only sending and client decode/render
behavior are unchanged. No primary-display change or driver installation is part
of this correction.

## 2026-11-04: Windows virtual-display content cadence

On this Windows host, VSync paced native drawing near 60 FPS with a 60 Hz physical
primary, although the owned virtual output's VBlank measured 120 Hz. Temporarily
making that virtual output primary produced 119.5 submitted frames/s and 117.7
DesktopDup updates/s. These are local native drawing/capture measurements, not a
browser UFO test or Android end-to-end acceptance.

As requested on 2026-11-15, session display selection and mode changes no longer
automatically promote a virtual display to primary. Adding or selecting a virtual
display must preserve the user's primary display. The measurements above describe
the former workaround, not a guarantee of high-rate content on a secondary output.
Capture-idle, GPU retirement, mode-change and temporary-display cleanup guards
remain in place. High-refresh transport performance is investigated separately.

## 2026-11-02: measured Android/Windows follow-up

A USB-connected Xiaomi 13 running beta.18 used the Qualcomm HEVC hardware decoder.
With a separate continuously changing Windows fixture painting 61–64 FPS, the
installed Host requested 60 FPS but produced 30–31 fresh frames/s. Its synchronous
capture averaged 16–18 ms and combined encode/enqueue averaged 13–14 ms. A retained
2.5-second Android native trace counted 75 decoded outputs (30 FPS) and 152 GPU
present submissions (60.8/s). GPU submissions are not physical scanout measurements.

The Windows RAM DXGI path now uses two owned staging textures to overlap GPU
readback with encoding. It preserves the acquired desktop texture lifetime,
bounded storage, static first/final-frame delivery, and existing GDI/system-memory/
VRAM paths. No encoded queue growth, authorization relaxation, or QoS bypass is
introduced. Numeric per-second metrics separate capture acquire/copy/map and
encoding/enqueue, with actual backend fields.

Android ordinary clean-frame callbacks no longer force a duplicate presentation.
Native forced redraw, new surfaces and failed-presentation retries remain. The
remote session holds the screen awake and restores the previous window flag on
exit. Decoder timing did not establish a codec stall, so this change leaves
MediaCodec negotiation and decode timeouts intact.

Changed existing paths are Windows RAM capture in `libs/scrap/src/dxgi/mod.rs`,
streaming backend diagnostics and per-second Host stage measurements in
`src/server/video_service.rs` and `src/server/video_service/metrics.rs`,
Android presentation in `vendor/gpui/crates/gpui_android/src/window.rs` (recorded in
`vendor/gpui/upstream.json`), and session awake/restore in Android
`RemoteSessionPresentation.java`. Windows CI runs the exact three readback
regressions and the versioned virtual-display protocol regression; the Android
management package increments to beta.19/code19. Device before/after results are
recorded separately after installing that exact source, not inferred from builds.


## Report and baseline

The reported case is low frame rate during changing content, including a Xiaomi 13
using VP9. The previously installed package is beta.11, source
`3e280168702fe292278ae7ac922a30f991d8074a`.

A Windows self-connection requested 60 FPS and displayed approximately 30 received
and submitted FPS at 1920x1080, with about 3 ms network RTT. Its desktop content was
not a verified 60 FPS source. This observation does **not** establish a 30 FPS
hardware ceiling. A movie containing 30 unique frames per second is not a valid
test of a 60 FPS capture limit.

The existing Host logs confirm earlier single-viewer VPX/VP9 sessions with one
codec worker. The later desktop connection negotiated H.265, advertised both
H.264/H.265, and received the 60 FPS streaming request. The local hardware probe
reported `h264_amf` and `hevc_amf` encoders. The collected evidence does not show
another concurrent viewer reducing that session's rate, or justify globally
changing QoS or codec thread limits. A process CPU snapshot taken while the
desktop was mostly idle is not a video performance benchmark.

## Corrections

* Android native session packages enable MediaCodec. Startup reads Android's
  REGULAR_CODECS inventory through JNI, accepts hardware AVC/HEVC decoders with
  NV12 output supported by the existing decoder, and initializes the existing
  negotiated capability flags. Unsupported layouts are not advertised. The old
  Java FFI inventory entry remains unchanged. JNI errors retain their cause and
  leave software codecs available; existing decoder failure renegotiation remains.
* Android rendering is paced by the system Choreographer rather than adding a
  fixed 16.7 ms delay after synchronous drawing. The next callback is scheduled
  before drawing so FIFO presentation cannot add another refresh period. Only
  dirty, drawable windows request frames. Pause, detach and destruction cancel
  pending signals. Late native callbacks carry an opaque token and a weak signal,
  never a pointer to the window. Idle windows have no continuous callback loop.
  The existing synchronous RedrawNeeded acknowledgement remains in place.
* A mobile connection explicitly requests 60 FPS using the existing permission
  checked API, as the desktop client already does. Users can still change the
  target. The requested target is not reported as measured throughput.
* Normal desktop GUI startup initializes the existing once-only log facility.
  Existing wall-clock quality snapshots emit one numeric `session_pipeline` JSON
  record per sample interval. No new timer, per-frame log or session identifier is
  added. The record distinguishes received, decoded and submitted frames, decode
  percentiles, UI queue latency and mailbox replacements.

MediaCodec availability is only a capability probe. Actual selected format,
successful frame decoding and measured frame rate must also be checked on the
device. Submission to the GUI is not proof of scanout or completed presentation.
These changes do not change bitrate limits, remote input coordinates, binding
storage, access policy, transport authentication or virtual display configuration.

## Runtime verification

Use the same 1920x1080 display, quality and bitrate cap before and after. Use a
verified 60 FPS animation, not a static desktop or a 30 FPS movie. Test desktop
alone, phone alone, both together and the remaining viewer after one disconnects.
Record the actual codec/backend, requested and effective FPS, received/decoded/
submitted FPS, decode p50/p95, UI queue p95 and drops. Where available, compare
completed presentation separately with PresentMon/ETW or Android frame timelines.

The existing diagnostic animation can provide changing content using
`--diagnostic --width 960 --height 540 --fps 60 --seconds 15 --report <fresh.json>`.
Keep that producer window foreground: its animation callback is throttled when
inactive. Check its source and submitted rates. Its report measures the producer,
not a remote session; measure the managed connection separately.

Android compile/smoke checks and host scene tests do not establish physical phone
performance. Physical device results and before/after numbers belong in the
delivery verification record; do not infer 60 FPS merely from a successful build.

## Regression surface

| Existing file | Changed runtime path and why it is necessary |
| --- | --- |
| `apps/mobile/Cargo.toml` | Android session feature graph enables its existing native decoder; iOS retains its previous feature set. |
| `apps/mobile/Cargo.lock` | Add only the existing `ndk 0.7.0` dependency edge to scrap; no package version or checksum changes. |
| `apps/mobile/src/android.rs` | Initialize real decoder inventory while the Android VM is available, before connection negotiation. |
| `apps/mobile/src/session_view.rs` | Connected event sends the default 60 FPS request through the existing authorized API. |
| `libs/scrap/src/android/ffi.rs` | Typed inventory setter for the native startup path; existing Java entry is retained. |
| `libs/scrap/src/android/mod.rs` | Feature gated export of the Android inventory module. |
| `src/gpui_session.rs` | Thin Android export and numeric logging from the existing quality snapshot; no new sampling clock. |
| `src/gpui_host.rs` | Normal native GUI logger initialization, using the existing once-only initializer. |
| `vendor/gpui/crates/gpui_android/src/application.rs` | Replace the extra post-draw delay with dirty-window vsync and preserve lifecycle cleanup. |
| `vendor/gpui/crates/gpui_android/src/gpui_android.rs` | Register the Android-only frame clock module. |
| `.github/workflows/gpui-android-smoke.yml` | Require MediaCodec in the actual Android production graph while still rejecting Flutter, FFmpeg and host capture capabilities. |
| `.github/workflows/gpui-windows-beta.yml` | Label rebuilt observable desktop packages beta.12. |
| `.github/workflows/gpui-unix-beta.yml` | Label the matching native desktop packages beta.12. |
| `packaging/gpui-android/app/build.gradle` | Version code/name for a same-signature beta.12 upgrade. |

New implementation modules are `libs/scrap/src/android/decoder_inventory.rs` and
`vendor/gpui/crates/gpui_android/src/frame_clock.rs`. No new third party dependency declaration or test framework is introduced.
The Android path enables its previously declared NDK dependency.

Platform references: [MediaCodecInfo](https://developer.android.com/reference/android/media/MediaCodecInfo),
[MediaCodecList](https://developer.android.com/reference/android/media/MediaCodecList),
[NDK Choreographer](https://developer.android.com/ndk/reference/group/choreographer).

### Android beta.11：上传随绘制一次提交

小米 13、现有 1080p/120Hz 虚拟屏、物理屏继续为主屏。大图映射上传合并进绘制 encoder，减少独立提交和同步；最新替换快照仍合并，缓冲完成后才回收。两轮 45 秒测试的 UI 接受帧中位数由 beta.10 的 94 提升至 118 / 115.5，接收/解码分别为 118.5 / 116；完整 UI 回调中位数 3.72 / 3.95ms。系统 Surface 短窗口实际呈现约 117.3Hz。仍有一次接收、解码和 UI 同步降至约 76–78FPS，不声称全程稳定 120FPS，未通过放宽计数或降低画质取得结果。详见同日 UI 上传实测记录。
