use super::{
    moonlight_session, parse_direct_address, Handler, Mailbox, SessionEvent, SessionHandle,
    TargetFps,
};
use crate::{
    client::io_loop::{ManagedConnection, Remote},
    management::{
        transport::{self, ManagedTarget},
        SessionPermit,
    },
    ui_session_interface::Session,
};
use device_management::protocol::HostAddress;
use hbb_common::{anyhow::anyhow, rendezvous_proto::ConnType, stream::Stream, tokio, ResultType};
use std::{
    num::{NonZeroU16, NonZeroU32},
    sync::{atomic::Ordering, Arc, RwLock},
    time::Duration,
};
use sunshine_host::stream_control::{PreparedStream, VideoMode};

const MAX_H264_DIMENSION: u32 = 4096;

enum Backend {
    OneKvm(ManagedConnection),
    Sunshine {
        launch: PreparedStream,
        keepalive: Stream,
        permit: SessionPermit,
        profile: StreamProfile,
    },
}

/// A startup quality preset for Sunshine sessions.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum StreamProfile {
    #[default]
    Standard,
    StandardDisplay {
        width: u32,
        height: u32,
    },
    LowBandwidth,
}

impl StreamProfile {
    fn target_fps(self) -> TargetFps {
        match self {
            Self::Standard | Self::StandardDisplay { .. } => TargetFps::FPS_60,
            Self::LowBandwidth => TargetFps::FPS_30,
        }
    }

    fn video_mode(self) -> VideoMode {
        let (width, height) = match self {
            Self::StandardDisplay { width, height } if width >= 2 && height >= 2 => {
                let limit = u64::from(MAX_H264_DIMENSION.max(width).max(height));
                let fit = |side| {
                    let pixels = u64::from(side) * u64::from(MAX_H264_DIMENSION) / limit;
                    (pixels as u16 & !1).max(2)
                };
                (fit(width), fit(height))
            }
            _ => (1280, 720),
        };
        VideoMode {
            width: NonZeroU16::new(width).expect("invariant: stream width is positive"),
            height: NonZeroU16::new(height).expect("invariant: stream height is positive"),
            fps: NonZeroU16::new(self.target_fps().value() as u16)
                .expect("invariant: preset FPS is positive"),
        }
    }

    pub(super) fn bitrate_kbps(self) -> NonZeroU32 {
        NonZeroU32::new(match self {
            Self::Standard | Self::StandardDisplay { .. } => 6_000,
            Self::LowBandwidth => 2_500,
        })
        .expect("invariant: preset bitrate is positive")
    }
}

pub async fn connect(device_id: &str) -> ResultType<SessionHandle> {
    connect_viewer(device_id, None, None, StreamProfile::Standard).await
}

pub async fn connect_direct(device_id: &str, endpoint: &str) -> ResultType<SessionHandle> {
    connect_viewer(device_id, Some(endpoint), None, StreamProfile::Standard).await
}

pub async fn remote_outputs(device_id: &str, endpoint: Option<&str>) -> ResultType<Vec<String>> {
    let device_id = uuid::Uuid::parse_str(device_id)?;
    let address = endpoint.map(parse_direct_address).transpose()?;
    transport::sunshine_outputs(device_id, address).await
}

pub async fn connect_output(
    device_id: &str,
    endpoint: Option<&str>,
    output: &str,
) -> ResultType<SessionHandle> {
    connect_viewer(device_id, endpoint, Some(output), StreamProfile::Standard).await
}

/// Open an authorized session using the selected startup quality for Sunshine.
pub async fn connect_viewer(
    device_id: &str,
    endpoint: Option<&str>,
    output: Option<&str>,
    profile: StreamProfile,
) -> ResultType<SessionHandle> {
    let address = endpoint.map(parse_direct_address).transpose()?;
    connect_mode(device_id, address, false, false, output, profile).await
}

#[cfg(all(
    any(target_os = "ios", target_os = "android"),
    feature = "gpui-mobile-session"
))]
pub async fn connect_touch(device_id: &str) -> ResultType<SessionHandle> {
    connect_mode(device_id, None, true, false, None, StreamProfile::Standard).await
}

#[cfg(all(
    any(target_os = "ios", target_os = "android"),
    feature = "gpui-mobile-session"
))]
pub async fn connect_interactive(device_id: &str) -> ResultType<SessionHandle> {
    connect_mode(device_id, None, true, true, None, StreamProfile::Standard).await
}

#[cfg(all(
    any(target_os = "ios", target_os = "android"),
    feature = "gpui-mobile-session"
))]
pub async fn connect_direct_mobile(
    device_id: &str,
    endpoint: &str,
    interactive: bool,
) -> ResultType<SessionHandle> {
    connect_mode(
        device_id,
        Some(parse_direct_address(endpoint)?),
        interactive,
        interactive,
        None,
        StreamProfile::Standard,
    )
    .await
}

async fn connect_mode(
    device_id: &str,
    direct_address: Option<HostAddress>,
    touch_enabled: bool,
    keyboard_enabled: bool,
    output: Option<&str>,
    profile: StreamProfile,
) -> ResultType<SessionHandle> {
    let device_id = uuid::Uuid::parse_str(device_id)?;
    let open = |target| async move {
        let backend = match target {
            ManagedTarget::OneKvm {
                stream,
                key,
                permit,
            } => Backend::OneKvm((stream, key, permit)),
            ManagedTarget::Sunshine {
                launch,
                keepalive,
                permit,
            } => Backend::Sunshine {
                launch,
                keepalive,
                permit,
                profile,
            },
        };
        let sunshine = matches!(backend, Backend::Sunshine { .. });
        let (handle, task) = start_session(
            format!("managed:{device_id}"),
            backend,
            touch_enabled,
            keyboard_enabled,
        );
        if sunshine {
            wait_for_video(&handle, task).await?;
        }
        Ok(handle)
    };
    transport::open_sunshine_target(
        device_id,
        direct_address,
        profile.video_mode(),
        output,
        open,
    )
    .await
}

async fn wait_for_video(
    handle: &SessionHandle,
    task: tokio::task::JoinHandle<()>,
) -> ResultType<()> {
    let mailbox = &handle.session.ui_handler.0;
    let updates = handle.updates();
    let startup = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            if mailbox.closed.load(Ordering::Acquire) {
                return false;
            }
            if !mailbox.frame.is_empty() {
                return true;
            }
            if !updates.wait().await {
                return false;
            }
        }
    })
    .await;
    if matches!(startup, Ok(true)) {
        return Ok(());
    }
    if startup.is_err() {
        handle.disconnect();
    }
    // Release the only Moonlight connection before the next address starts.
    task.await?;
    if let Some(message) = handle
        .drain_events()
        .into_iter()
        .find_map(|event| match event {
            SessionEvent::Error(message) => Some(message),
            _ => None,
        })
    {
        return Err(anyhow!("{message}"));
    }
    Err(anyhow!("Sunshine did not deliver a video frame"))
}

fn start_session(
    peer: String,
    backend: Backend,
    _touch_enabled: bool,
    _keyboard_enabled: bool,
) -> (SessionHandle, tokio::task::JoinHandle<()>) {
    let handler = Handler(Arc::new(Mailbox {
        moonlight: match &backend {
            Backend::Sunshine { profile, .. } => Some(profile.target_fps()),
            Backend::OneKvm(_) => None,
        },
        ..Default::default()
    }));
    handler.0.virtual_requests.lock().unwrap().runtime = Some(tokio::runtime::Handle::current());
    handler.event(SessionEvent::Connecting);
    let session = Session {
        ui_handler: handler.clone(),
        server_keyboard_enabled: Arc::new(RwLock::new(true)),
        server_clipboard_enabled: Arc::new(RwLock::new(false)),
        ..Default::default()
    };
    session
        .lc
        .write()
        .unwrap()
        .initialize(peer, ConnType::DEFAULT_CONN, None, None, None);

    #[cfg(all(
        any(target_os = "ios", target_os = "android"),
        feature = "gpui-mobile-session"
    ))]
    {
        let mut config = session.lc.write().unwrap();
        config.mobile_touch_enabled = _touch_enabled;
        config.mobile_keyboard_enabled = _keyboard_enabled;
        config.mobile_audio_allowed = true;
        let mailbox = Arc::downgrade(&handler.0);
        match crate::client::mobile_audio::MobileAudio::new(move || {
            if let Some(mailbox) = mailbox.upgrade() {
                mailbox.updates.notify_one();
            }
        }) {
            Ok(audio) => {
                audio.set_enabled(true);
                config.mobile_audio = Some(audio);
            }
            Err(error) => hbb_common::log::warn!("Audio playback unavailable: {error}"),
        }
    }

    let round = session.connection_round_state.lock().unwrap().new_round();
    let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
    *session.sender.write().unwrap() = Some(sender.clone());
    let running = session.clone();
    let task = tokio::spawn(async move {
        #[cfg(all(
            any(target_os = "ios", target_os = "android"),
            feature = "gpui-mobile-session"
        ))]
        let audio = running.lc.read().unwrap().mobile_audio.clone();
        match backend {
            Backend::OneKvm(connection) => {
                let mut remote = Remote::new(running, receiver, sender);
                remote.use_managed_connection(connection);
                remote.io_loop(round).await;
            }
            Backend::Sunshine {
                launch,
                keepalive,
                permit,
                profile,
            } => {
                if let Err(error) =
                    moonlight_session::run(running, receiver, launch, keepalive, permit, profile)
                        .await
                {
                    if !handler.0.closed.load(Ordering::Acquire) {
                        handler.event(SessionEvent::Error(format!("{error:#}")));
                    }
                }
            }
        }
        #[cfg(all(
            any(target_os = "ios", target_os = "android"),
            feature = "gpui-mobile-session"
        ))]
        if let Some(audio) = audio {
            audio.stop();
        }
        finish_session(&handler.0);
    });
    (SessionHandle { session }, task)
}

fn finish_session(mailbox: &Mailbox) {
    mailbox.connected.store(false, Ordering::Release);
    // The UI drains events after its final wake and never waits again.
    mailbox.events.force_push(SessionEvent::Disconnected);
    mailbox.closed.store(true, Ordering::Release);
    mailbox.clear_frames();
    mailbox.updates.notify_one();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sunshine_presets_set_the_launch_format_and_requested_bitrate() {
        assert_eq!(StreamProfile::default(), StreamProfile::Standard);
        for (profile, expected_fps, expected_bitrate) in [
            (StreamProfile::Standard, 60, 6_000),
            (StreamProfile::LowBandwidth, 30, 2_500),
        ] {
            let mode = profile.video_mode();
            assert_eq!(
                (mode.width.get(), mode.height.get(), mode.fps.get()),
                (1280, 720, expected_fps)
            );
            assert_eq!(profile.bitrate_kbps().get(), expected_bitrate);
        }
    }

    #[test]
    fn sunshine_standard_uses_the_display_extent_within_the_h264_limit() {
        for (width, height, expected) in [
            (2560, 1440, (2560, 1440)),
            (1081, 1921, (1080, 1920)),
            (5120, 2880, (4096, 2304)),
        ] {
            let mode = StreamProfile::StandardDisplay { width, height }.video_mode();
            assert_eq!((mode.width.get(), mode.height.get()), expected);
            assert_eq!(mode.fps.get(), 60);
        }
    }

    #[tokio::test]
    async fn worker_close_wakes_the_ui_with_the_disconnect_event() {
        let handle = SessionHandle {
            session: Session::default(),
        };
        let updates = handle.updates();
        let handler = handle.session.ui_handler.clone();
        let task = tokio::spawn(async move { finish_session(&handler.0) });
        assert!(
            !tokio::time::timeout(Duration::from_secs(1), updates.wait())
                .await
                .unwrap()
        );
        assert!(matches!(
            handle.drain_events().as_slice(),
            [SessionEvent::Disconnected]
        ));
        task.await.unwrap();
    }

    #[tokio::test]
    async fn connected_without_video_still_reports_a_failed_address() {
        let handler = Handler::default();
        let handle = SessionHandle {
            session: Session {
                ui_handler: handler.clone(),
                ..Default::default()
            },
        };
        let task = tokio::spawn(async move {
            handler.0.connected.store(true, Ordering::Release);
            handler.event(SessionEvent::Connected);
            tokio::task::yield_now().await;
            handler.event(SessionEvent::Error("No video traffic received".into()));
            finish_session(&handler.0);
        });
        let error = wait_for_video(&handle, task).await.unwrap_err();
        assert_eq!(error.to_string(), "No video traffic received");
    }
}
