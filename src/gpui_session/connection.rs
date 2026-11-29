use super::{parse_direct_address, Handler, SessionEvent, SessionHandle};
use crate::{client::io_loop::Remote, ui_session_interface::Session};
use device_management::protocol::HostAddress;
use hbb_common::{rendezvous_proto::ConnType, tokio, ResultType};
use std::sync::{atomic::Ordering, Arc, RwLock};
use xscc_native_management::manager::Request;

pub async fn connect(device_id: &str) -> ResultType<SessionHandle> {
    connect_mode(device_id, None, false, false).await
}

pub async fn connect_direct(device_id: &str, endpoint: &str) -> ResultType<SessionHandle> {
    connect_mode(
        device_id,
        Some(parse_direct_address(endpoint)?),
        false,
        false,
    )
    .await
}

#[cfg(all(
    any(target_os = "ios", target_os = "android"),
    feature = "gpui-mobile-session"
))]
pub async fn connect_touch(device_id: &str) -> ResultType<SessionHandle> {
    connect_mode(device_id, None, true, false).await
}

#[cfg(all(
    any(target_os = "ios", target_os = "android"),
    feature = "gpui-mobile-session"
))]
pub async fn connect_interactive(device_id: &str) -> ResultType<SessionHandle> {
    connect_mode(device_id, None, true, true).await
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
    )
    .await
}

async fn connect_mode(
    device_id: &str,
    direct_address: Option<HostAddress>,
    touch_enabled: bool,
    keyboard_enabled: bool,
) -> ResultType<SessionHandle> {
    let device_id = uuid::Uuid::parse_str(device_id)?;
    // The transport checks current authorization again before dialing.
    crate::management::rpc(Request::Target {
        device_id,
        direct: direct_address.is_some(),
    })
    .await?;
    Ok(start_session(
        format!("managed:{device_id}"),
        direct_address,
        touch_enabled,
        keyboard_enabled,
    ))
}

#[cfg(feature = "test-lan-direct")]
pub async fn connect_test_lan(endpoint: &str) -> ResultType<SessionHandle> {
    connect_test_lan_mode(endpoint, false)
}

#[cfg(all(
    feature = "test-lan-direct",
    any(target_os = "ios", target_os = "android"),
    feature = "gpui-mobile-session"
))]
pub async fn connect_test_lan_mobile(
    endpoint: &str,
    interactive: bool,
) -> ResultType<SessionHandle> {
    connect_test_lan_mode(endpoint, interactive)
}

#[cfg(feature = "test-lan-direct")]
pub(super) fn connect_test_lan_mode(
    endpoint: &str,
    interactive: bool,
) -> ResultType<SessionHandle> {
    let endpoint = crate::test_lan::target(endpoint)?;
    Ok(start_session(
        format!("{}{}", crate::test_lan::PREFIX, endpoint),
        None,
        interactive,
        interactive,
    ))
}

fn start_session(
    peer: String,
    direct_address: Option<HostAddress>,
    _touch_enabled: bool,
    _keyboard_enabled: bool,
) -> SessionHandle {
    let handler = Handler::default();
    handler.0.virtual_requests.lock().unwrap().runtime = Some(tokio::runtime::Handle::current());
    handler.event(SessionEvent::Connecting);
    let session = Session {
        ui_handler: handler.clone(),
        direct_address,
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
            Err(error) => handler.event(SessionEvent::Error(format!(
                "Audio playback unavailable: {error}"
            ))),
        }
    }

    let round = session.connection_round_state.lock().unwrap().new_round();
    let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
    *session.sender.write().unwrap() = Some(sender.clone());
    let running = session.clone();
    tokio::spawn(async move {
        #[cfg(all(
            any(target_os = "ios", target_os = "android"),
            feature = "gpui-mobile-session"
        ))]
        let audio = running.lc.read().unwrap().mobile_audio.clone();
        let mut remote = Remote::new(running, receiver, sender);
        remote.io_loop(round).await;
        #[cfg(all(
            any(target_os = "ios", target_os = "android"),
            feature = "gpui-mobile-session"
        ))]
        if let Some(audio) = audio {
            audio.stop();
        }
        handler.0.closed.store(true, Ordering::Release);
        handler.0.connected.store(false, Ordering::Release);
        handler.0.clear_frames();
        handler.event(SessionEvent::Disconnected);
        handler.0.updates.notify_one();
    });
    SessionHandle { session }
}
