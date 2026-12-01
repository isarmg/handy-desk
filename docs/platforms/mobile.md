# GPUI mobile native application

Android 15+ ARM64 (API 35+) and iOS / iPadOS 26 ARM64 use the same
[`gpui-mobile-management`](../../apps/mobile/README.md)
product UI workspace. The `mobile-management,mobile-session` build includes
authorized screen sessions, touch, software-keyboard commits and opt-in remote
audio. The management-only default is a diagnostic variant. The existing
`experiments/` path and preview package identifiers are retained; they do not
select another frontend.

## Platform backends and packages

`gpui_ios` provides UIKit lifecycle, Metal presentation, native text input,
touch, safe areas and keyboard occlusion. `gpui_android` provides the ARM64
GameActivity window/rendering and lifecycle path, with the protected Java IME
integration used by the management APK. Both are selected by the vendored
`gpui_platform` facade.

Android native build and final APK gates are described in
[`packaging/gpui-android`](../../packaging/gpui-android/README.md). Its `smoke`
flavor is a separate no-network platform test, not the controller product.
iOS native device packaging produces an unsigned preview IPA; installation
requires the user's valid Apple signing identity and provisioning profile.
Dedicated native CI checks compilation, linkage and packages. Physical-device
streaming, touch, IME, audio and lifecycle acceptance remain separate evidence.

## File and runtime boundaries

- `apps/mobile`: application-owned Tokio runtime,
  in-process manager adapter, GPUI management/session UI and native sandbox path.
- Shared desktop `theme.rs`, `text_field.rs` and `presentation.rs`: reuse the
  GPUI appearance, text editing and owned-frame image path.
- `crates/native-management`: protected storage, enrollment, policy/revocation,
  controller-role restrictions and unbind. All sessions use the same owner.
- `src/gpui_session.rs` and the native client: authorization, session proofs,
  existing transport/login and software decode under `gpui-mobile-session`.
- `packaging/gpui-ios` / `packaging/gpui-android` and their native workflows:
  application identities, SDK/ABI restrictions and package validation.

Mobile products are foreground controllers. They do not enable desktop host,
capture or desktop IPC. GPUI calls the Rust core directly; there is no Dart UI
or Flutter bridge in this product path. Retained legacy frontend sources are
not another supported mobile entry.

## Verification limits

Local checks intentionally avoid native builds in the space-constrained Linux
executor. Dedicated macOS/iOS CI must establish compile, test and link results for
the exact revision; the preview README records the physical-device acceptance
matrix. Simulator, packaging, host tests and device tests are different evidence.
Neither a green build nor an unsigned IPA is a claim that remote control works.


## First-frame follow-on (explicit `mobile-session` feature)

The iOS preview has an opt-in software-decoded session path with direct touch and an explicit view-only mode. It links the existing
Rust client with `gpui-mobile-session` and no default features, attaches the already
opened manager, and reuses authorization, TCP login, software decode and the BGRA
presentation helper. The management-only variant omits media when this feature is off. Clipboard remains disabled in protocol options and locally. Foreground
output-only audio is opt-in per session, using the existing Opus decoder and CPAL
output; it never requests microphone access.
The direct-touch mode enables pointer input only through an explicit session
capability, with current server permission and authorization checks; view-only
switching releases input and reconnects with input disabled. The root `connect`
entry remains view-only. Software-keyboard commits and a control-key bar use a separate explicit keyboard
capability. Preedit stays local; macOS/Windows allow native Unicode while Linux
allows only printable ASCII plus separate control keys. No clipboard fallback,
complete hardware-keyboard integration or inertial scrolling is added.
Right-click is an explicit one-shot next-tap action, cancelled by dragging, black
bars, multiple fingers or lifecycle/input-permission changes; device validation
remains open.
Unmodified non-repeating Enter/Tab events also support Android IME actions; the
identical hardware control events are accepted without claiming full hardware input. Native build success and real-device first-frame/revocation tests
remain separate acceptance gates. No physical-device streaming is claimed.

### Foreground remote audio

The sound button starts disabled for each connection and uses system volume.
It reuses Opus decoding, streaming resampling and the CPAL output backend;
iOS owns a Playback AVAudioSession and Android requests foreground media audio
focus using the existing GameActivity context. No input stream, recording
permission, background service or background-audio entitlement is added.

Mute, permission withdrawal, inactivity and disconnect close the output gate and
discard pending audio. Platform interruption or output failure stops playback and
shows a retry message; the user explicitly enables sound again. The mobile packet
queue is capped at 64 frames / 256 KiB, rejects frames above 64 KiB, and discards
packets resident locally for over 150 ms. A discard resets decoder/resampler
continuity and clears PCM; mobile PCM capacity is also 150 ms. These are local
resource/queue budgets, not measured end-to-end latency. Desktop playback keeps its own native path and buffer policy.

Physical-device acceptance must cover audible remote mono/stereo playback, system
volume, mute/disconnect without old audio replay, headset/Bluetooth route changes,
focus/phone interruption, background/foreground and reconnect. Compilation and
packaging do not establish those results.

### Direct connections

Sign in using the service address, lowercase email address and password. In the direct
connection form, enter an IP address or domain and an optional port. The app
connects directly when the address identifies one online device on the account's
authorized list. For another address, choose the intended device from the list
below the form. Both paths verify the selected device's identity and current
authorization before opening the session.
