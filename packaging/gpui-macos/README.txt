Handy Desk GPUI macOS native candidate

Target: macOS 26 on Apple Silicon. HandyDesk.app includes the controller and host.
This candidate is not signed or notarized for distribution. Packaging does not
install the app, register a service, or grant macOS privacy permissions.

Open 被控设置 to start host mode from the controller. Sign in with your account
in each role you use. Host mode runs in the logged-in desktop session. Keep it running during
remote sessions. Unattended login-window hosting and launchd installation are
not included. Controller does not need screen-recording/accessibility grants
merely to view and control a remote computer.

Before hosting, review Handy Desk Streaming Host in System Settings > Privacy & Security:
- Screen & System Audio Recording allows screen/system-audio capture.
- Accessibility allows authorized remote keyboard/mouse control.
Input Monitoring may also be needed for keyboard-layout handling. Microphone
permission is needed only when selecting a microphone as the audio source.
Only grant permissions you intend to use. Restart the Host after changing
permissions if macOS requests it. No permission is granted automatically.

This bundle uses the native GPUI Metal renderer. The bundled capture engine is
part of HandyDesk.app and runs when the host role starts.
See docs/platforms/macos.md in the matching source checkout for build and acceptance.
