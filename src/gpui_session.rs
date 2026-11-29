//! Native desktop session adapter. The UI never owns a second management identity.
use crate::{
    client::{io_loop::Remote, Data, QualityStatus},
    ui_session_interface::{InvokeUiSession, Session},
};
use base::message_proto::*;
use crossbeam_queue::ArrayQueue;
use hbb_common::{bail, rendezvous_proto::ConnType, tokio, ResultType};
#[cfg(all(target_os = "android", feature = "mediacodec"))]
pub use scrap::{android::initialize_android_decoders, mediacodec::VideoSurface};
mod controls;
mod virtual_display;
pub use virtual_display::{VirtualDisplayConfiguration, VirtualDisplayMode, VirtualDisplayResult, VirtualDisplayScreen, VirtualDisplayState};
pub use controls::{BitrateMode, MediaControls, ResolutionMode, VirtualDisplayRequest};
mod cursor;
pub use cursor::{log_cursor_render_failure, CursorShape, CursorSnapshot};
mod direct_address;
pub use direct_address::{direct_device, parse_direct_address};
mod metrics;
mod frames;
#[cfg(any(target_os = "android", target_os = "linux"))]
mod nv12;
mod pixels;

#[cfg(all(
    any(target_os = "ios", target_os = "android"),
    feature = "gpui-mobile-session"
))]
pub use crate::client::mobile_audio::AudioStatus;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex, RwLock,
};
use std::time::{Duration, Instant};
use device_management::protocol::HostAddress;
use xscc_native_management::manager::Request;

pub struct Frame {
    pub display: usize,
    pub width: u32,
    pub height: u32,
    /// Bytes per row: width * 4 for BGRA8, width for owned NV12 luma.
    pub stride: usize,
    /// Decoder-owned pixels (BGRA8 or NV12), returned to the bounded pool on drop.
    pub bgra: Vec<u8>,
    #[cfg(target_os = "ios")]
    ios_surface: Option<scrap::video_toolbox::Surface>,
    #[cfg(any(target_os = "android", target_os = "linux"))]
    nv12: bool,
    ready_at: Instant,
    metrics_epoch: u64,
    recycle: Arc<ArrayQueue<Vec<u8>>>,
    metrics: Arc<Mutex<metrics::Metrics>>,
}

impl Frame {
    #[cfg(target_os = "ios")]
    pub fn take_ios_surface(&mut self) -> Option<scrap::video_toolbox::Surface> {
        self.ios_surface.take()
    }

    /// Receipt to invoke once the UI accepts this frame, excluding GPU completion/scanout.
    pub fn submission(&self) -> impl FnOnce() + 'static {
        let metrics = self.metrics.clone();
        let ready_at = self.ready_at;
        let epoch = self.metrics_epoch;
        move || {
            let mut metrics = metrics.lock().unwrap();
            if metrics.epoch() == epoch {
                metrics.submitted(ready_at.elapsed());
            }
        }
    }
}
impl AsRef<[u8]> for Frame {
    fn as_ref(&self) -> &[u8] {
        &self.bgra
    }
}
impl xscc_session_model::FrameBuffer for Frame {
    fn extent(&self) -> (u32, u32) {
        (self.width, self.height)
    }
    fn stride(&self) -> usize {
        self.stride
    }
    fn submission(&self) -> impl FnOnce() + 'static {
        Frame::submission(self)
    }
    #[cfg(any(target_os = "android", target_os = "linux"))]
    fn is_nv12(&self) -> bool {
        self.nv12
    }
}
impl Drop for Frame {
    fn drop(&mut self) {
        // Bound both the number and size of allocations retained after resolution changes.
        if self.bgra.capacity() > 0 && self.bgra.capacity() <= 64 * 1024 * 1024 {
            let _ = self.recycle.push(std::mem::take(&mut self.bgra));
        }
    }
}
impl std::fmt::Debug for Frame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Frame")
            .field("display", &self.display)
            .field("width", &self.width)
            .field("height", &self.height)
            .field("stride", &self.stride)
            .field("bytes", &self.bgra.len())
            .finish()
    }
}

/// Input-only commands; authentication and other protocol messages are not representable.
#[derive(Clone, Debug)]
pub enum InputCommand {
    Key(KeyEvent),
    Mouse(MouseEvent),
}

#[derive(Debug, hbb_common::thiserror::Error)]
#[error("Remote input permission is disabled")]
pub struct InputPermissionDenied;

#[cfg(any(test, all(any(target_os = "ios", target_os = "android"), feature = "gpui-mobile-session")))]
fn mobile_pointer_permitted(enabled: bool, input: &InputCommand) -> bool {
    enabled && matches!(input, InputCommand::Mouse(_))
}

#[cfg(any(test, all(any(target_os = "ios", target_os = "android"), feature = "gpui-mobile-session")))]
fn mobile_keyboard_permitted(enabled: bool, platform: &str, input: &InputCommand) -> bool {
    if !enabled || !matches!(platform, "Mac OS" | "Windows" | "Linux") { return false; }
    let InputCommand::Key(event) = input else { return false; };
    if event.down || event.mode.enum_value() != Ok(KeyboardMode::Legacy) { return false; }
    if !event.modifiers.is_empty() {
        // These hosts release one-shot modifiers inside the same input operation.
        if !matches!(platform, "Windows" | "Linux") || !event.press || event.modifiers.len() > 4 {
            return false;
        }
        let mut seen = 0;
        for modifier in &event.modifiers {
            let bit = match modifier.enum_value() {
                Ok(ControlKey::Control) => 1,
                Ok(ControlKey::Shift) => 2,
                Ok(ControlKey::Alt) => 4,
                Ok(ControlKey::Meta) => 8,
                _ => return false,
            };
            if seen & bit != 0 { return false; }
            seen |= bit;
        }
    }
    match &event.union {
        Some(key_event::Union::Seq(text)) => event.modifiers.is_empty() && !event.press
            && !text.is_empty() && text.chars().all(|ch| {
                !ch.is_control() && (platform != "Linux" || ch.is_ascii() && (' '..='~').contains(&ch))
            }),
        Some(key_event::Union::Chr(chr)) => event.press && (32..=126).contains(chr),
        Some(key_event::Union::ControlKey(key)) => event.press && matches!(key.enum_value(), Ok(
            ControlKey::Backspace | ControlKey::Delete | ControlKey::Return | ControlKey::Tab |
            ControlKey::Escape | ControlKey::LeftArrow | ControlKey::RightArrow |
            ControlKey::UpArrow | ControlKey::DownArrow | ControlKey::Home | ControlKey::End |
            ControlKey::PageUp | ControlKey::PageDown | ControlKey::Insert | ControlKey::Space |
            ControlKey::CapsLock | ControlKey::Meta | ControlKey::Snapshot | ControlKey::Scroll |
            ControlKey::Pause | ControlKey::F1 | ControlKey::F2 | ControlKey::F3 | ControlKey::F4 |
            ControlKey::F5 | ControlKey::F6 | ControlKey::F7 | ControlKey::F8 | ControlKey::F9 |
            ControlKey::F10 | ControlKey::F11 | ControlKey::F12
        )),
        _ => false,
    }
}

/// Requested cadence; the host and transport retain their capability and QoS limits.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TargetFps(i32);
impl TargetFps {
    pub const FPS_30: Self = Self(30);
    pub const FPS_60: Self = Self(60);
    pub const FPS_90: Self = Self(90);
    pub const FPS_120: Self = Self(120);

    pub fn new(fps: u32) -> Option<Self> {
        (1..=base::session_protocol::MAX_SESSION_FPS)
            .contains(&fps)
            .then_some(Self(fps as i32))
    }

    pub fn value(self) -> i32 {
        self.0
    }
}

#[derive(Clone, Debug)]
pub struct Monitor {
    pub index: usize,
    pub name: String,
    pub width: i32,
    pub height: i32,
    pub available: bool,
}

#[derive(Clone, Debug, Default)]
pub struct SessionQuality {
    /// Received encoded frames per wall-clock second (before queue drops).
    pub received_fps: Option<i32>,
    /// Successful decoder outputs per wall-clock second, before UI throttling.
    pub decoded_fps: Option<i32>,
    /// New images accepted by the UI per wall-clock second, not physical scanout.
    pub submitted_fps: Option<i32>,
    #[cfg(all(target_os = "android", feature = "mediacodec"))]
    pub surface_submitted_fps: Option<i32>,
    pub decode_p50_ms: Option<f32>,
    pub decode_p95_ms: Option<f32>,
    pub ui_queue_p95_ms: Option<f32>,
    pub mailbox_dropped: Option<u64>,
    pub target_bitrate_kbps: Option<u32>,
    pub receive_rate: Option<String>,
    pub codec: Option<String>,
    pub round_trip_ms: Option<i32>,
}

impl SessionQuality {
    pub fn merge(&mut self, update: Self) {
        if update.received_fps.is_some() {
            self.received_fps = update.received_fps;
        }
        if update.submitted_fps.is_some() {
            self.submitted_fps = update.submitted_fps;
            #[cfg(all(target_os = "android", feature = "mediacodec"))]
            {
                self.surface_submitted_fps = update.surface_submitted_fps;
            }
        }
        if update.mailbox_dropped.is_some() {
            self.mailbox_dropped = update.mailbox_dropped;
        }
        if update.decoded_fps.is_some() {
            self.decoded_fps = update.decoded_fps;
            self.decode_p50_ms = update.decode_p50_ms;
            self.decode_p95_ms = update.decode_p95_ms;
        }
        if update.submitted_fps.is_some() {
            self.ui_queue_p95_ms = update.ui_queue_p95_ms;
        }
        if update.target_bitrate_kbps.is_some() {
            self.target_bitrate_kbps = update.target_bitrate_kbps;
        }
        if update.receive_rate.is_some() {
            self.receive_rate = update.receive_rate;
        }
        if update.codec.is_some() {
            self.codec = update.codec;
        }
        if update.round_trip_ms.is_some() {
            self.round_trip_ms = update.round_trip_ms;
        }
    }
}

#[derive(Default)]
struct Monitors {
    list: Vec<Monitor>,
    current: usize,
    pending: Option<usize>,
}

impl Monitors {
    fn accepts_frame(&self, display: usize) -> bool {
        self.pending.unwrap_or(self.current) == display
            && self
                .list
                .get(display)
                .is_some_and(|monitor| monitor.available)
    }
}

#[derive(Clone, Debug)]
pub enum SessionEvent {
    Connecting,
    Connected,
    Transport(String),
    Disconnected,
    Error(String),
    Permission {
        name: String,
        enabled: bool,
    },
    Monitors(Vec<Monitor>),
    MediaControls(MediaControls),
    VirtualDisplayResult(VirtualDisplayResult),
    ControlError(String),
    Quality {
        index: usize,
        update: SessionQuality,
    },
    Display {
        index: usize,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
    },
}

struct Mailbox {
    #[cfg(all(any(target_os = "ios", target_os = "android"), feature = "gpui-mobile-session"))]
    platform: RwLock<String>,
    frame: ArrayQueue<Frame>,
    recycle: Arc<ArrayQueue<Vec<u8>>>,
    metrics: Arc<Mutex<metrics::Metrics>>,
    events: ArrayQueue<SessionEvent>,
    quality: Mutex<Option<(usize, SessionQuality)>>,
    cursor: Mutex<cursor::Cursors>,
    controls: RwLock<controls::Controls>,
    virtual_requests: Mutex<virtual_display::Requests>,
    monitors: RwLock<Monitors>,
    #[cfg(all(target_os = "android", feature = "mediacodec"))]
    video_surface: Mutex<Option<(usize, Arc<VideoSurface>)>>,
    connected: AtomicBool,
    keyboard: AtomicBool,
    closed: AtomicBool,
    updates: tokio::sync::Notify,
}
impl Default for Mailbox {
    fn default() -> Self {
        Self {
            #[cfg(all(any(target_os = "ios", target_os = "android"), feature = "gpui-mobile-session"))]
            platform: RwLock::new(String::new()),
            // Hardware decoder output can arrive in pairs between two UI vsyncs.
            // Keep one spare frame; stale backlog is skipped at the UI boundary.
            frame: ArrayQueue::new(if cfg!(any(target_os = "android", target_os = "ios")) { 2 } else { 1 }),
            recycle: Arc::new(ArrayQueue::new(3)),
            metrics: Arc::new(Mutex::new(metrics::Metrics::default())),
            events: ArrayQueue::new(64),
            quality: Mutex::new(None),
            cursor: Mutex::new(cursor::Cursors::default()),
            controls: RwLock::new(controls::Controls::default()),
            virtual_requests: Mutex::new(virtual_display::Requests::default()),
            monitors: RwLock::new(Monitors::default()),
            #[cfg(all(target_os = "android", feature = "mediacodec"))]
            video_surface: Mutex::new(None),
            connected: AtomicBool::new(false),
            keyboard: AtomicBool::new(true),
            closed: AtomicBool::new(false),
            updates: tokio::sync::Notify::new(),
        }
    }
}
impl Mailbox {
    fn clear_frames(&self) {
        frames::clear(&self.frame);
    }

    fn take_fresh_frame(&self, now: Instant, budget: Duration) -> Option<Frame> {
        frames::take_fresh(
            &self.frame, now, budget, |frame| frame.ready_at,
            || self.metrics.lock().unwrap().dropped(),
        )
    }

    fn drain_events(&self) -> Vec<SessionEvent> {
        let mut events: Vec<_> = (0..64).map_while(|_| self.events.pop()).collect();
        if let Some((index, update)) = self.quality.lock().unwrap().take() {
            events.push(SessionEvent::Quality { index, update });
        }
        events
    }
}
#[derive(Clone, Default)]
struct Handler(Arc<Mailbox>);
impl Handler {
    fn event(&self, event: SessionEvent) {
        if let SessionEvent::Quality { index, update } = event {
            let mut latest = self.0.quality.lock().unwrap();
            match latest.as_mut() {
                Some((current, quality)) if *current == index => quality.merge(update),
                _ => *latest = Some((index, update)),
            }
        } else {
            if matches!(event, SessionEvent::Display { .. }) {
                self.0.quality.lock().unwrap().take();
            }
            self.0.events.force_push(event);
        }
        self.0.updates.notify_one();
    }

    fn publish_frame(&self, frame: Frame) {
        let monitors = self.0.monitors.read().unwrap();
        if !monitors.accepts_frame(frame.display) || self.0.closed.load(Ordering::Acquire) {
            return;
        }
        // An unread frame already scheduled a UI wake.
        let replaced = {
            let mut metrics = self.0.metrics.lock().unwrap();
            let replaced = self.0.frame.force_push(frame).is_some();
            #[cfg(debug_assertions)]
            metrics.published();
            if replaced {
                metrics.dropped();
            }
            replaced
        };
        if !replaced && monitors.pending.is_none() {
            self.0.updates.notify_one();
        }
    }
}

/// One logical UI consumer. Notifications coalesce; payloads stay in the session mailbox.
pub struct SessionUpdates(Arc<Mailbox>);
impl SessionUpdates {
    /// Drain pending events/frames after every wake, including the final false result.
    /// False means the session is closed and the consumer should stop waiting.
    pub async fn wait(&self) -> bool {
        let notified = self.0.updates.notified();
        if self.0.closed.load(Ordering::Acquire) {
            return false;
        }
        notified.await;
        !self.0.closed.load(Ordering::Acquire)
    }
}

pub struct SessionHandle {
    session: Session<Handler>,
}
impl SessionHandle {
    #[cfg(all(target_os = "android", feature = "mediacodec"))]
    pub fn set_android_video_surface(&self, surface: Option<(usize, Arc<VideoSurface>)>) {
        use crate::client::Interface as _;

        let mailbox = &self.session.ui_handler.0;
        let (previous, active_display) = {
            let monitors = mailbox.monitors.read().unwrap();
            let active = (!mailbox.closed.load(Ordering::Acquire)
                && mailbox.connected.load(Ordering::Acquire)
                && monitors.pending.is_none()
                && monitors.list.get(monitors.current).is_some_and(|monitor| monitor.available))
                .then_some(monitors.current);
            let surface = surface.filter(|(display, surface)| {
                active == Some(*display) && surface.is_valid()
            });
            let mut slot = mailbox.video_surface.lock().unwrap();
            match (&*slot, &surface) {
                (None, None) => return,
                (Some((a, old)), Some((b, new))) if a == b && Arc::ptr_eq(old, new) => return,
                _ => {}
            }
            let refresh = surface.as_ref().or(slot.as_ref()).map(|(display, _)| *display);
            (std::mem::replace(&mut *slot, surface), active.filter(|display| Some(*display) == refresh))
        };
        if let Some((display, surface)) = previous {
            surface.invalidate();
            self.session.send(Data::ResetDecoder(Some(display)));
        }
        if let Some(display) = active_display {
            self.session.refresh_video(display as i32);
        }
    }

    pub fn updates(&self) -> SessionUpdates {
        SessionUpdates(self.session.ui_handler.0.clone())
    }

    /// Whether the UI needs another display tick to drain decoded frames.
    #[cfg(any(
        test,
        all(any(target_os = "android", target_os = "ios"), feature = "gpui-mobile-session")
    ))]
    pub fn has_pending_frame(&self) -> bool {
        let mailbox = &self.session.ui_handler.0;
        !mailbox.closed.load(Ordering::Acquire)
            && mailbox.monitors.read().unwrap().pending.is_none()
            && !mailbox.frame.is_empty()
    }

    /// Take a frame for the display whose metadata the UI has already applied.
    pub fn take_frame(&self, display: usize) -> Option<Frame> {
        let mailbox = &self.session.ui_handler.0;
        if mailbox.closed.load(Ordering::Acquire) {
            mailbox.clear_frames();
            return None;
        }
        #[cfg(any(target_os = "android", target_os = "ios"))]
        let budget = Duration::from_secs_f64(
            2.0 / self.session.lc.read().unwrap().streaming_target_fps().max(1) as f64,
        );
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        let budget = Duration::MAX;
        let monitors = mailbox.monitors.read().unwrap();
        if monitors.pending.is_some() || monitors.current != display {
            return None;
        }
        mailbox
            .take_fresh_frame(Instant::now(), budget)
            .filter(|frame| frame.display == display)
    }
    pub fn cursor_snapshot(&self) -> CursorSnapshot {
        let mailbox = &self.session.ui_handler.0;
        if mailbox.closed.load(Ordering::Acquire)
            || !mailbox.connected.load(Ordering::Acquire)
            || mailbox.monitors.read().unwrap().pending.is_some()
        {
            return CursorSnapshot::default();
        }
        mailbox.cursor.lock().unwrap().snapshot()
    }
    pub fn update_local_cursor_position(&self, x: i32, y: i32) {
        let mailbox = &self.session.ui_handler.0;
        if mailbox.cursor.lock().unwrap().position((x, y)) {
            mailbox.updates.notify_one();
        }
    }
    pub fn subscribe_remote_cursor(&self) -> ResultType<()> {
        let mailbox = &self.session.ui_handler.0;
        if !mailbox.connected.load(Ordering::Acquire) || mailbox.closed.load(Ordering::Acquire) {
            bail!("Session is not connected");
        }
        let sender = self.session.sender.read().unwrap();
        let Some(sender) = sender.as_ref() else {
            bail!("Session is disconnected");
        };
        let mut option = OptionMessage::new();
        option.show_remote_cursor = option_message::BoolOption::Yes.into();
        let mut misc = Misc::new();
        misc.set_option(option);
        let mut message = Message::new();
        message.set_misc(misc);
        sender
            .send(Data::Message(message))
            .map_err(|_| hbb_common::anyhow::anyhow!("Session is disconnected"))
    }
    pub fn drain_events(&self) -> Vec<SessionEvent> {
        self.session.ui_handler.0.drain_events()
    }
    #[cfg(all(any(target_os = "ios", target_os = "android"), feature = "gpui-mobile-session"))]
    pub fn touch_input_allowed(&self) -> bool {
        let mailbox = &self.session.ui_handler.0;
        self.session.lc.read().unwrap().mobile_touch_enabled
            && mailbox.connected.load(Ordering::Acquire)
            && !mailbox.closed.load(Ordering::Acquire)
            && mailbox.keyboard.load(Ordering::Acquire)
            && mailbox.monitors.read().unwrap().pending.is_none()
    }

    #[cfg(all(any(target_os = "ios", target_os = "android"), feature = "gpui-mobile-session"))]
    pub fn keyboard_input_allowed(&self) -> bool {
        let mailbox = &self.session.ui_handler.0;
        self.session.lc.read().unwrap().mobile_keyboard_enabled
            && mailbox.connected.load(Ordering::Acquire)
            && !mailbox.closed.load(Ordering::Acquire)
            && mailbox.keyboard.load(Ordering::Acquire)
            && mailbox.monitors.read().unwrap().pending.is_none()
            && matches!(mailbox.platform.read().unwrap().as_str(), "Mac OS" | "Windows" | "Linux")
    }

    #[cfg(all(any(target_os = "ios", target_os = "android"), feature = "gpui-mobile-session"))]
    pub fn native_unicode_supported(&self) -> bool {
        matches!(self.session.ui_handler.0.platform.read().unwrap().as_str(), "Mac OS" | "Windows")
    }

    #[cfg(all(any(target_os = "ios", target_os = "android"), feature = "gpui-mobile-session"))]
    pub fn common_shortcuts_supported(&self) -> bool {
        self.keyboard_input_allowed()
            && matches!(self.session.ui_handler.0.platform.read().unwrap().as_str(), "Windows" | "Linux")
    }

    pub fn send_input(&self, input: InputCommand) -> ResultType<()> {
        #[cfg(all(any(target_os = "ios", target_os = "android"), feature = "gpui-mobile-session"))]
        {
            let config = self.session.lc.read().unwrap();
            if !mobile_pointer_permitted(config.mobile_touch_enabled, &input)
                && !mobile_keyboard_permitted(config.mobile_keyboard_enabled,
                    &self.session.ui_handler.0.platform.read().unwrap(), &input) {
                bail!("Mobile input capability or target text support does not permit this command");
            }
        }
        let mailbox = &self.session.ui_handler.0;
        if !mailbox.connected.load(Ordering::Acquire) || mailbox.closed.load(Ordering::Acquire) {
            bail!("Session is not connected");
        }
        {
            let monitors = mailbox.monitors.read().unwrap();
            if monitors.pending.is_some() {
                bail!("Display switch is pending");
            }
            let release = match &input {
                InputCommand::Key(event) => {
                    !event.down && !event.press && (event.has_chr() || event.has_control_key())
                }
                InputCommand::Mouse(event) => {
                    event.mask & base::session_protocol::input::MOUSE_TYPE_MASK
                        == base::session_protocol::input::MOUSE_TYPE_UP
                }
            };
            if !release && !monitors.list.iter().any(|monitor| {
                monitor.index == monitors.current && monitor.available
            }) {
                bail!("Current display is unavailable");
            }
        }
        if !mailbox.keyboard.load(Ordering::Acquire) {
            return Err(InputPermissionDenied.into());
        }
        let mut message = Message::new();
        match input {
            InputCommand::Key(event) => message.set_key_event(event),
            InputCommand::Mouse(event) => message.set_mouse_event(event),
        }
        let sender = self.session.sender.read().unwrap();
        let Some(sender) = sender.as_ref() else {
            bail!("Session is disconnected");
        };
        sender
            .send(Data::Message(message))
            .map_err(|_| hbb_common::anyhow::anyhow!("Session is disconnected"))
    }
    pub fn switch_monitor(&self, index: usize) -> ResultType<()> {
        let mailbox = &self.session.ui_handler.0;
        if !mailbox.connected.load(Ordering::Acquire) || mailbox.closed.load(Ordering::Acquire) {
            bail!("Session is not connected");
        }
        {
            let sender = self.session.sender.read().unwrap();
            if sender.as_ref().is_none_or(|sender| sender.is_closed()) {
                bail!("Session is disconnected");
            }
        }
        {
            let mut monitors = mailbox.monitors.write().unwrap();
            if !monitors
                .list
                .iter()
                .any(|monitor| monitor.index == index && monitor.available)
            {
                bail!("Display is unavailable");
            }
            if monitors.pending.is_some() {
                bail!("Display switch is pending");
            }
            if monitors.current == index {
                return Ok(());
            }
            monitors.pending = Some(index);
            mailbox.quality.lock().unwrap().take();
            mailbox.clear_frames();
        }
        self.session.switch_display(index as i32);
        #[cfg(all(target_os = "android", feature = "mediacodec"))]
        self.set_android_video_surface(None);
        Ok(())
    }
    pub fn set_target_fps(&self, target: TargetFps) -> ResultType<()> {
        let mailbox = &self.session.ui_handler.0;
        if !mailbox.connected.load(Ordering::Acquire) || mailbox.closed.load(Ordering::Acquire) {
            bail!("Session is not connected");
        }
        let sender = self.session.sender.read().unwrap();
        let Some(sender) = sender.as_ref() else {
            bail!("Session is disconnected");
        };
        let message = self.session.lc.write().unwrap().set_session_streaming_fps(target.value());
        sender
            .send(Data::Message(message))
            .map_err(|_| hbb_common::anyhow::anyhow!("Session is disconnected"))
    }
    #[cfg(all(
        any(target_os = "ios", target_os = "android"),
        feature = "gpui-mobile-session"
    ))]
    pub fn audio_status(&self) -> AudioStatus {
        self.session
            .lc
            .read()
            .unwrap()
            .mobile_audio
            .as_ref()
            .map(|audio| audio.status())
            .unwrap_or_else(|| AudioStatus {
                error: Some("Audio playback is unavailable.".into()),
                ..Default::default()
            })
    }

    #[cfg(all(
        any(target_os = "ios", target_os = "android"),
        feature = "gpui-mobile-session"
    ))]
    pub fn set_audio_enabled(&self, enabled: bool) -> ResultType<()> {
        let config = self.session.lc.read().unwrap();
        if enabled && !config.mobile_audio_allowed {
            bail!("The remote device has disabled audio.");
        }
        let audio = config
            .mobile_audio
            .as_ref()
            .ok_or_else(|| hbb_common::anyhow::anyhow!("Audio playback is unavailable."))?;
        if !enabled {
            audio.set_enabled(false);
        }
        let mailbox = &self.session.ui_handler.0;
        if enabled
            && (!mailbox.connected.load(Ordering::Acquire)
                || mailbox.closed.load(Ordering::Acquire))
        {
            bail!("Session is not connected");
        }
        let mut option = OptionMessage::new();
        option.disable_audio = if enabled {
            option_message::BoolOption::No
        } else {
            option_message::BoolOption::Yes
        }
        .into();
        let mut misc = Misc::new();
        misc.set_option(option);
        let mut message = Message::new();
        message.set_misc(misc);
        let sender = self.session.sender.read().unwrap();
        if let Some(sender) = sender.as_ref() {
            sender
                .send(Data::Message(message))
                .map_err(|_| hbb_common::anyhow::anyhow!("Session is disconnected"))?;
        } else if enabled {
            bail!("Session is disconnected");
        }
        if enabled {
            audio.set_enabled(true);
        }
        Ok(())
    }

    pub fn disconnect(&self) {
        #[cfg(all(any(target_os = "ios", target_os = "android"), feature = "gpui-mobile-session"))]
        if let Some(audio) = &self.session.lc.read().unwrap().mobile_audio {
            audio.stop();
        }
        self.session
            .ui_handler
            .0
            .closed
            .store(true, Ordering::Release);
        self.session
            .ui_handler
            .0
            .connected
            .store(false, Ordering::Release);
        self.session.close();
        #[cfg(all(target_os = "android", feature = "mediacodec"))]
        self.set_android_video_surface(None);
        self.session.ui_handler.0.clear_frames();
        self.session.ui_handler.0.updates.notify_one();
    }
}
impl Drop for SessionHandle {
    fn drop(&mut self) {
        self.disconnect();
    }
}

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

#[cfg(all(any(target_os = "ios", target_os = "android"), feature = "gpui-mobile-session"))]
pub async fn connect_touch(device_id: &str) -> ResultType<SessionHandle> {
    connect_mode(device_id, None, true, false).await
}

#[cfg(all(any(target_os = "ios", target_os = "android"), feature = "gpui-mobile-session"))]
pub async fn connect_interactive(device_id: &str) -> ResultType<SessionHandle> {
    connect_mode(device_id, None, true, true).await
}

#[cfg(all(any(target_os = "ios", target_os = "android"), feature = "gpui-mobile-session"))]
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
    _touch_enabled: bool,
    _keyboard_enabled: bool,
) -> ResultType<SessionHandle> {
    let device_id = uuid::Uuid::parse_str(device_id)?;
    // The transport checks current authorization again before dialing.
    crate::management::rpc(Request::Target {
        device_id,
        direct: direct_address.is_some(),
    })
    .await?;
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
    session.lc.write().unwrap().initialize(
        format!("managed:{device_id}"),
        ConnType::DEFAULT_CONN,
        None,
        None,
        None,
    );
    #[cfg(all(any(target_os = "ios", target_os = "android"), feature = "gpui-mobile-session"))]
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
        #[cfg(all(any(target_os = "ios", target_os = "android"), feature = "gpui-mobile-session"))]
        let audio = running.lc.read().unwrap().mobile_audio.clone();
        let mut remote = Remote::new(running, receiver, sender);
        remote.io_loop(round).await;
        #[cfg(all(any(target_os = "ios", target_os = "android"), feature = "gpui-mobile-session"))]
        if let Some(audio) = audio {
            audio.stop();
        }
        handler.0.closed.store(true, Ordering::Release);
        handler.0.connected.store(false, Ordering::Release);
        handler.0.clear_frames();
        handler.event(SessionEvent::Disconnected);
        handler.0.updates.notify_one();
    });
    Ok(SessionHandle { session })
}

#[cfg(feature = "test-lan-direct")]
pub async fn connect_test_lan(endpoint: &str) -> ResultType<SessionHandle> {
    connect_test_lan_mode(endpoint, false).await
}

#[cfg(all(feature = "test-lan-direct", any(target_os = "ios", target_os = "android"), feature = "gpui-mobile-session"))]
pub async fn connect_test_lan_mobile(endpoint: &str, interactive: bool) -> ResultType<SessionHandle> {
    connect_test_lan_mode(endpoint, interactive).await
}

#[cfg(feature = "test-lan-direct")]
async fn connect_test_lan_mode(endpoint: &str, _interactive: bool) -> ResultType<SessionHandle> {
    let endpoint = crate::test_lan::target(endpoint)?;
    let handler = Handler::default();
    handler.0.virtual_requests.lock().unwrap().runtime = Some(tokio::runtime::Handle::current());
    handler.event(SessionEvent::Connecting);
    let session = Session {
        ui_handler: handler.clone(),
        server_keyboard_enabled: Arc::new(RwLock::new(true)),
        server_clipboard_enabled: Arc::new(RwLock::new(false)),
        ..Default::default()
    };
    session.lc.write().unwrap().initialize(
        format!("{}{}", crate::test_lan::PREFIX, endpoint),
        ConnType::DEFAULT_CONN,
        None,
        None,
        None,
    );
    #[cfg(all(any(target_os = "ios", target_os = "android"), feature = "gpui-mobile-session"))]
    {
        let mut config = session.lc.write().unwrap();
        config.mobile_touch_enabled = _interactive;
        config.mobile_keyboard_enabled = _interactive;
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
        #[cfg(all(any(target_os = "ios", target_os = "android"), feature = "gpui-mobile-session"))]
        let audio = running.lc.read().unwrap().mobile_audio.clone();
        let mut remote = Remote::new(running, receiver, sender);
        remote.io_loop(round).await;
        #[cfg(all(any(target_os = "ios", target_os = "android"), feature = "gpui-mobile-session"))]
        if let Some(audio) = audio {
            audio.stop();
        }
        handler.0.closed.store(true, Ordering::Release);
        handler.0.connected.store(false, Ordering::Release);
        handler.0.clear_frames();
        handler.event(SessionEvent::Disconnected);
        handler.0.updates.notify_one();
    });
    Ok(SessionHandle { session })
}

impl InvokeUiSession for Handler {
    fn on_video_received(&self, display: usize, frames: usize) {
        let monitors = self.0.monitors.read().unwrap();
        if !self.0.closed.load(Ordering::Acquire)
            && monitors.pending.is_none()
            && monitors.current == display
        {
            self.0.metrics.lock().unwrap().received(frames);
        }
    }
    fn on_video_decoded(&self, display: usize, elapsed: Duration) {
        let monitors = self.0.monitors.read().unwrap();
        if !self.0.closed.load(Ordering::Acquire)
            && monitors.pending.is_none()
            && monitors.current == display
        {
            self.0.metrics.lock().unwrap().decoded(elapsed);
        }
    }
    #[cfg(target_os = "ios")]
    fn on_ios_surface(&self, display: usize, surface: scrap::video_toolbox::Surface) {
        let (width, height) = surface.extent();
        let metrics_epoch = self.0.metrics.lock().unwrap().epoch();
        self.publish_frame(Frame {
            display,
            width,
            height,
            stride: 0,
            bgra: Vec::new(),
            ios_surface: Some(surface),
            ready_at: Instant::now(),
            metrics_epoch,
            recycle: self.0.recycle.clone(),
            metrics: self.0.metrics.clone(),
        });
    }
    #[cfg(all(target_os = "android", feature = "mediacodec"))]
    fn on_mediacodec_decoded(
        &self,
        display: usize,
        frames: usize,
        elapsed: Duration,
        surface_outputs: usize,
    ) {
        let monitors = self.0.monitors.read().unwrap();
        if !self.0.closed.load(Ordering::Acquire)
            && monitors.pending.is_none()
            && monitors.current == display
        {
            let mut metrics = self.0.metrics.lock().unwrap();
            metrics.decoded_frames(frames, elapsed);
            metrics.surface_submitted(surface_outputs);
        }
    }
    #[cfg(all(target_os = "android", feature = "mediacodec"))]
    fn android_video_surface(&self, display: usize) -> Option<Arc<VideoSurface>> {
        let monitors = self.0.monitors.read().unwrap();
        if self.0.closed.load(Ordering::Acquire)
            || monitors.pending.is_some()
            || monitors.current != display
            || !monitors.list.get(display).is_some_and(|monitor| monitor.available)
        {
            return None;
        }
        let target = self.0.video_surface.lock().unwrap();
        target.as_ref()
            .filter(|(index, surface)| *index == display && surface.is_valid())
            .map(|(_, surface)| Arc::clone(surface))
    }
    fn on_rgba(&self, display: usize, image: &mut scrap::ImageRgb) {
        if self.0.closed.load(Ordering::Acquire) {
            return;
        }
        {
            let monitors = self.0.monitors.read().unwrap();
            if !monitors.accepts_frame(display) {
                return;
            }
        }
        #[cfg(debug_assertions)]
        self.0.metrics.lock().unwrap().callback();
        if let Some(frame) = take_frame(display, image, &self.0) {
            self.publish_frame(frame);
        }
    }
    fn set_display(&self, x: i32, y: i32, width: i32, height: i32, _: bool, _: f64) {
        let index = self.0.monitors.read().unwrap().current;
        self.0.controls.write().unwrap().display(width, height, index);
        self.publish_media_controls();
        self.event(SessionEvent::Display {
            index: self.0.monitors.read().unwrap().current,
            x,
            y,
            width,
            height,
        });
    }
    fn switch_display(&self, display: &SwitchDisplay) {
        if display.display < 0 || display.width <= 0 || display.height <= 0 {
            return;
        }
        let index = display.display as usize;
        let extent = (display.width as u32, display.height as u32);
        {
            let mut monitors = self.0.monitors.write().unwrap();
            if monitors.pending.is_some_and(|pending| pending != index) {
                return;
            }
            monitors.current = index;
            monitors.pending = None;
            let mut metrics = self.0.metrics.lock().unwrap();
            metrics.reset();
            // The keyframe can arrive before its display metadata.
            for _ in 0..self.0.frame.len() {
                let Some(mut frame) = self.0.frame.pop() else {
                    break;
                };
                if frame.display == index && (frame.width, frame.height) == extent {
                    frame.metrics_epoch = metrics.epoch();
                    let _ = self.0.frame.push(frame);
                }
            }
        }
        self.0.controls.write().unwrap().resolutions(&display.resolutions);
        self.set_display(
            display.x,
            display.y,
            display.width,
            display.height,
            false,
            1.0,
        );
    }
    fn set_peer_info(&self, peer: &PeerInfo) {
        self.0.controls.write().unwrap().peer(peer);
        self.set_platform_additions(&peer.platform_additions);
        #[cfg(all(any(target_os = "ios", target_os = "android"), feature = "gpui-mobile-session"))]
        { *self.0.platform.write().unwrap() = peer.platform.clone(); }
        self.set_displays(&peer.displays);
        self.0.monitors.write().unwrap().current = peer.current_display.max(0) as usize;
        if let Some(display) = peer.displays.get(peer.current_display as usize) {
            self.set_display(
                display.x,
                display.y,
                display.width,
                display.height,
                false,
                1.0,
            );
        }
        self.0.metrics.lock().unwrap().reset();
        self.0.connected.store(true, Ordering::Release);
        self.event(SessionEvent::Connected);
        self.publish_media_controls();
        self.event(SessionEvent::Permission {
            name: "keyboard".to_owned(),
            enabled: self.0.keyboard.load(Ordering::Acquire),
        });
    }
    fn set_permission(&self, name: &str, enabled: bool) {
        if name == "keyboard" {
            let previous = self.0.keyboard.swap(enabled, Ordering::AcqRel);
            if previous && !enabled && self.cancel_resolution_request() {
                self.event(SessionEvent::ControlError("Display change cancelled because input permission was revoked".into()));
            }
            self.publish_media_controls();
        }
        self.event(SessionEvent::Permission {
            name: name.to_owned(),
            enabled,
        });
    }
    fn msgbox(&self, kind: &str, title: &str, text: &str, _: &str, _: bool) {
        if kind == "media-control-error" || title == "Virtual display" {
            if title == "Display resolution" { self.cancel_resolution_request(); }
            self.event(SessionEvent::ControlError(format!("{title}: {text}")));
            self.publish_media_controls();
        } else if kind.contains("error") || kind.contains("password") {
            self.event(SessionEvent::Error(format!("{title}: {text}")));
        }
    }
    fn close_success(&self) {}
    #[cfg(feature = "vram")]
    fn on_texture(&self, _: usize, _: *mut std::ffi::c_void) {
        self.event(SessionEvent::Error(
            "GPU texture import is unavailable in the CPU beta renderer".into(),
        ));
    }
    #[cfg(feature = "flutter")]
    fn is_multi_ui_session(&self) -> bool {
        false
    }
    #[cfg(any(target_os = "android", target_os = "ios"))]
    fn clipboard(&self, _: String) {}
    fn set_cursor_data(&self, data: CursorData) {
        if self.0.closed.load(Ordering::Acquire) {
            return;
        }
        self.0.cursor.lock().unwrap().insert(data);
        self.0.updates.notify_one();
    }
    fn set_cursor_id(&self, id: String) {
        if self.0.closed.load(Ordering::Acquire) {
            return;
        }
        if self.0.cursor.lock().unwrap().select(id.parse().ok()) {
            self.0.updates.notify_one();
        }
    }
    fn set_cursor_position(&self, position: CursorPosition) {
        if self.0.closed.load(Ordering::Acquire) {
            return;
        }
        if self.0.cursor.lock().unwrap().position((position.x, position.y)) {
            self.0.updates.notify_one();
        }
    }
    fn set_displays(&self, displays: &Vec<DisplayInfo>) {
        let current = self.0.monitors.read().unwrap().current;
        self.0.controls.write().unwrap().displays(displays, current);
        let list: Vec<_> = displays
            .iter()
            .enumerate()
            .map(|(index, display)| Monitor {
                index,
                name: display.name.clone(),
                width: display.width,
                height: display.height,
                available: display.online && display.width > 0 && display.height > 0,
            })
            .collect();
        let pending_unavailable = {
            let mut monitors = self.0.monitors.write().unwrap();
            let pending_unavailable = monitors.pending.is_some_and(|pending| {
                !list
                    .iter()
                    .any(|monitor| monitor.index == pending && monitor.available)
            });
            monitors.list = list.clone();
            let frame_display = monitors.pending.unwrap_or(monitors.current);
            if !monitors
                .list
                .get(frame_display)
                .is_some_and(|monitor| monitor.available)
            {
                self.0.clear_frames();
            }
            pending_unavailable
        };
        self.event(SessionEvent::Monitors(list));
        self.publish_media_controls();
        if pending_unavailable {
            self.event(SessionEvent::Error(
                "Requested display disconnected. Reconnect and select an available display.".into(),
            ));
        }
    }
    fn set_platform_additions(&self, text: &str) {
        let result = self.0.controls.write().unwrap().additions(text);
        if let Err(error) = result {
            self.event(SessionEvent::ControlError(format!("Invalid display capabilities: {error}")));
        }
        self.publish_media_controls();
    }
    fn virtual_display_result(&self, reply: &base::message_proto::VirtualDisplayResult) {
        self.virtual_display_reply(reply);
    }
    fn media_options(&self, options: &OptionMessage) {
        if let Some(limit) = options.bitrate_limit_kbps {
            if limit != 0 && base::session_protocol::validate_bitrate_limit(limit).is_err() { return; }
            self.0.controls.write().unwrap().state.bitrate_mode = if limit == 0 {
                BitrateMode::Auto
            } else { BitrateMode::LimitKbps(limit) };
            self.publish_media_controls();
        }
    }
    fn on_connected(&self, _: ConnType) {}
    fn update_privacy_mode(&self) {}
    fn update_quality_status(&self, status: QualityStatus) {
        let monitors = self.0.monitors.read().unwrap();
        if self.0.closed.load(Ordering::Acquire) || monitors.pending.is_some() {
            return;
        }
        let index = monitors.current;
        let sample = self.0.metrics.lock().unwrap().snapshot(Instant::now());
        drop(monitors);
        #[cfg(all(debug_assertions, not(target_os = "ios")))]
        if let Some(sample) = sample.as_ref() {
            hbb_common::log::info!(
                target: "xscc::session_metrics",
                "session_pipeline {}",
                serde_json::json!({
                    "schema": 1,
                    "display": index,
                    "elapsed_ms": sample.elapsed_ms,
                    "received_fps": sample.received_fps,
                    "decoded_fps": sample.decoded_fps,
                    "submitted_fps": sample.submitted_fps,
                    "surface_submitted_fps": sample.surface_submitted_fps(),
                    "decode_p50_ms": sample.decode_p50_ms,
                    "decode_p95_ms": sample.decode_p95_ms,
                    "ui_queue_p95_ms": sample.ui_queue_p95_ms,
                    "mailbox_dropped": sample.mailbox_dropped,
                    "video_callback_count": sample.video_callback_count,
                    "mailbox_publish_count": sample.mailbox_publish_count,
                    "codec": status.codec_format.as_ref().map(ToString::to_string),
                    "round_trip_ms": status.delay.filter(|delay| *delay > 0),
                    "target_bitrate_kbps": status.target_bitrate
                        .and_then(|value| u32::try_from(value).ok())
                        .filter(|value| *value > 0),
                })
            );
        }
        self.event(SessionEvent::Quality {
            index,
            update: SessionQuality {
                received_fps: sample.as_ref().map(|s| s.received_fps),
                decoded_fps: sample.as_ref().map(|s| s.decoded_fps),
                submitted_fps: sample.as_ref().map(|s| s.submitted_fps),
                #[cfg(all(target_os = "android", feature = "mediacodec"))]
                surface_submitted_fps: sample.as_ref().and_then(metrics::Sample::surface_submitted_fps),
                decode_p50_ms: sample.as_ref().and_then(|s| s.decode_p50_ms),
                decode_p95_ms: sample.as_ref().and_then(|s| s.decode_p95_ms),
                ui_queue_p95_ms: sample.as_ref().and_then(|s| s.ui_queue_p95_ms),
                mailbox_dropped: sample.as_ref().map(|s| s.mailbox_dropped),
                target_bitrate_kbps: status.target_bitrate.and_then(|value| u32::try_from(value).ok()).filter(|value| *value > 0),
                receive_rate: status.speed,
                codec: status.codec_format.map(|codec| codec.to_string()),
                round_trip_ms: status.delay.filter(|delay| *delay > 0),
            },
        });
    }
    fn set_connection_type(&self, _: bool, _: bool, protocol: &str) {
        self.event(SessionEvent::Transport(protocol.to_owned()));
    }
    fn set_fingerprint(&self, _: String) {}
    fn update_block_input_state(&self, _: bool) {}
    fn adapt_size(&self) {}
    fn cancel_msgbox(&self, _: &str) {}
    fn portable_service_running(&self, _: bool) {}
    fn get_rgba(&self, _: usize) -> *const u8 {
        std::ptr::null()
    }
    fn next_rgba(&self, _: usize) {}
    fn set_multiple_windows_session(&self, _: Vec<WindowsSession>) {}
    fn set_current_display(&self, _: i32) {}
    fn handle_screenshot_resp(&self, _: String, _: String) {}
}

fn take_frame(display: usize, image: &mut scrap::ImageRgb, mailbox: &Mailbox) -> Option<Frame> {
    #[cfg(any(target_os = "android", target_os = "linux"))]
    if matches!(image.fmt, scrap::ImageFormat::NV12) {
        return nv12::take_frame(display, image, mailbox);
    }
    if matches!(image.fmt, scrap::ImageFormat::Raw) {
        return None;
    }
    let layout = pixels::Layout::new(image.w, image.h, image.align, image.raw.len())?;
    let mut replacement = mailbox.recycle.pop().unwrap_or_default();
    // Preserve the decoder's complete destination length, including padding.
    replacement.resize(image.raw.len(), 0);
    let mut bgra = std::mem::replace(&mut image.raw, replacement);
    layout.pack(&mut bgra, matches!(image.fmt, scrap::ImageFormat::ABGR));
    Some(Frame {
        display,
        width: image.w as u32,
        height: image.h as u32,
        stride: layout.row,
        bgra,
        #[cfg(target_os = "ios")]
        ios_surface: None,
        #[cfg(any(target_os = "android", target_os = "linux"))]
        nv12: false,
        ready_at: Instant::now(),
        metrics_epoch: mailbox.metrics.lock().unwrap().epoch(),
        recycle: mailbox.recycle.clone(),
        metrics: mailbox.metrics.clone(),
    })
}

#[cfg(test)]
mod tests {
    #[cfg(feature = "test-lan-direct")]
    #[tokio::test]
    async fn test_ip_view_and_interactive_modes_reject_malformed_targets() {
        for interactive in [false, true] {
            for endpoint in [
                "",
                "example.com",
                "192.168.1.2:65536",
                "[::1]:invalid",
                "192.168.1.2:0",
            ] {
                assert!(super::connect_test_lan_mode(endpoint, interactive)
                    .await
                    .is_err());
            }
        }
    }

    use super::*;
    use base::message_proto::option_message::BoolOption;
    #[test]
    fn connection_type_reports_the_actual_transport() {
        let handler = Handler::default();
        for protocol in ["TCP", "TCP+UDP"] {
            InvokeUiSession::set_connection_type(&handler, true, true, protocol);
            assert!(matches!(handler.0.drain_events().as_slice(),
                [SessionEvent::Transport(value)] if value == protocol));
        }
    }

    #[test]
    fn disconnect_discards_queued_and_late_decoder_frames() {
        let handle = SessionHandle {
            session: Session::default(),
        };
        handle.session.ui_handler.set_displays(&vec![DisplayInfo { width: 1, height: 1, online: true, ..Default::default() }]);
        let mut image = scrap::ImageRgb {
            raw: vec![1, 2, 3, 255],
            w: 1,
            h: 1,
            fmt: scrap::ImageFormat::ARGB,
            align: 1,
        };
        assert!(!handle.has_pending_frame());
        handle.session.ui_handler.on_rgba(0, &mut image);
        assert!(handle.has_pending_frame());
        assert!(handle.take_frame(0).is_some());
        assert!(!handle.has_pending_frame());
        image.raw = vec![3, 2, 1, 255];
        handle.session.ui_handler.on_rgba(0, &mut image);
        assert!(handle.has_pending_frame());
        handle.disconnect();
        assert!(!handle.has_pending_frame());
        assert!(handle.take_frame(0).is_none());
        image.raw = vec![2, 3, 1, 255];
        handle.session.ui_handler.on_rgba(0, &mut image);
        assert!(handle.take_frame(0).is_none());
    }

    #[test]
    fn bgra_keeps_channels_and_removes_padding() {
        let mut image = scrap::ImageRgb {
            raw: vec![1, 2, 3, 255, 0, 0, 0, 0, 4, 5, 6, 255, 0, 0, 0, 0],
            w: 1,
            h: 2,
            fmt: scrap::ImageFormat::ARGB,
            align: 8,
        };
        let original = image.raw.clone();
        let mailbox = Mailbox::default();
        let frame = take_frame(0, &mut image, &mailbox).unwrap();
        assert_eq!((frame.width, frame.height, frame.stride), (1, 2, 4));
        assert_eq!(frame.bgra, vec![1, 2, 3, 255, 4, 5, 6, 255]);
        let mut rgba = scrap::ImageRgb {
            raw: original,
            fmt: scrap::ImageFormat::ABGR,
            ..image
        };
        assert_eq!(
            take_frame(0, &mut rgba, &mailbox).unwrap().bgra,
            vec![3, 2, 1, 255, 6, 5, 4, 255]
        );
        let mut raw = scrap::ImageRgb {
            fmt: scrap::ImageFormat::Raw,
            ..rgba
        };
        assert!(take_frame(0, &mut raw, &mailbox).is_none());
    }
    #[test]
    fn pixels_transfer_without_copy_and_return_only_after_final_consumer_drop() {
        let mailbox = Mailbox::default();
        let mut image = scrap::ImageRgb {
            raw: vec![7; 16],
            w: 2,
            h: 2,
            fmt: scrap::ImageFormat::ARGB,
            align: 1,
        };
        let pointer = image.raw.as_ptr();
        let frame = Arc::new(take_frame(0, &mut image, &mailbox).unwrap());
        assert_eq!(frame.bgra.as_ptr(), pointer);
        assert_ne!(image.raw.as_ptr(), pointer);
        assert_eq!(image.raw.len(), 16);
        let retained = frame.clone();
        drop(frame);
        assert!(mailbox.recycle.is_empty());
        drop(retained);
        assert_eq!(mailbox.recycle.pop().unwrap().as_ptr(), pointer);
    }

    #[test]
    fn single_slot_latest_frame_replacement_recycles_and_is_counted() {
        let handler = Handler(Arc::new(Mailbox {
            frame: ArrayQueue::new(1), ..Default::default()
        }));
        handler.set_displays(&vec![DisplayInfo { width: 1, height: 1, online: true, ..Default::default() }]);
        let mut image = scrap::ImageRgb {
            raw: vec![1; 4],
            w: 1,
            h: 1,
            fmt: scrap::ImageFormat::ARGB,
            align: 1,
        };
        for _ in 0..20 {
            handler.on_rgba(0, &mut image);
        }
        assert_eq!(handler.0.frame.len(), 1);
        assert!(!handler.0.recycle.is_empty());
        assert!(handler.0.recycle.len() <= 3);
        let mut metrics = handler.0.metrics.lock().unwrap();
        assert_eq!(
            metrics
                .snapshot(Instant::now() + Duration::from_secs(1))
                .unwrap()
                .mailbox_dropped,
            19
        );
    }

    #[test]
    fn late_submission_after_monitor_reset_is_not_counted() {
        let mailbox = Mailbox::default();
        let mut image = scrap::ImageRgb { raw: vec![1; 4], w: 1, h: 1, fmt: scrap::ImageFormat::ARGB, align: 1 };
        let frame = take_frame(0, &mut image, &mailbox).unwrap();
        let submitted = frame.submission();
        mailbox.metrics.lock().unwrap().reset();
        submitted();
        assert_eq!(mailbox.metrics.lock().unwrap().snapshot(Instant::now() + Duration::from_secs(1)).unwrap().submitted_fps, 0);
    }

    #[test]
    fn quality_idle_window_clears_latency_but_network_only_updates_preserve_it() {
        let mut quality = SessionQuality { decoded_fps: Some(60), submitted_fps: Some(60),
            decode_p50_ms: Some(2.), decode_p95_ms: Some(3.), ui_queue_p95_ms: Some(4.), ..Default::default() };
        quality.merge(SessionQuality { round_trip_ms: Some(10), ..Default::default() });
        assert_eq!(quality.decode_p95_ms, Some(3.));
        assert_eq!(quality.ui_queue_p95_ms, Some(4.));
        quality.merge(SessionQuality { decoded_fps: Some(0), submitted_fps: Some(0), ..Default::default() });
        assert!(quality.decode_p95_ms.is_none());
        assert!(quality.ui_queue_p95_ms.is_none());
        assert_eq!(quality.round_trip_ms, Some(10));
    }

    #[test]
    fn quality_flood_preserves_errors_permissions_and_latest_partial_metrics() {
        let handler = Handler::default();
        handler.event(SessionEvent::Error("connection failed".into()));
        handler.event(SessionEvent::Permission { name: "keyboard".into(), enabled: false });
        for fps in 0..1000 {
            handler.event(SessionEvent::Quality {
                index: 0, update: SessionQuality { received_fps: Some(fps), ..Default::default() },
            });
        }
        handler.event(SessionEvent::Quality {
            index: 0, update: SessionQuality { round_trip_ms: Some(25), ..Default::default() },
        });
        let events = handler.0.drain_events();
        assert!(matches!(events.as_slice(), [SessionEvent::Error(_), SessionEvent::Permission { enabled: false, .. }, SessionEvent::Quality { .. }]));
        let SessionEvent::Quality { index, update } = &events[2] else { unreachable!() };
        assert_eq!((*index, update.received_fps, update.round_trip_ms), (0, Some(999), Some(25)));
    }

    #[test]
    fn display_changes_discard_metrics_from_the_previous_display() {
        let handle = SessionHandle { session: Session::default() };
        let mailbox = &handle.session.ui_handler.0;
        mailbox.connected.store(true, Ordering::Release);
        mailbox.monitors.write().unwrap().list = vec![Monitor {
            index: 1, name: "second".into(), width: 1920, height: 1080, available: true,
        }];
        let (sender, _receiver) = tokio::sync::mpsc::unbounded_channel();
        *handle.session.sender.write().unwrap() = Some(sender);
        let quality = || SessionEvent::Quality {
            index: 0, update: SessionQuality { received_fps: Some(60), ..Default::default() },
        };
        handle.session.ui_handler.event(quality());
        handle.switch_monitor(1).unwrap();
        assert!(handle.drain_events().is_empty());
        handle.session.ui_handler.event(quality());
        handle.session.ui_handler.set_display(1920, 0, 1920, 1080, false, 1.0);
        let events = handle.drain_events();
        assert!(!events.iter().any(|event| matches!(event, SessionEvent::Quality { .. })));
        assert!(matches!(events.as_slice(), [
            SessionEvent::MediaControls(MediaControls {
                current_resolution: Some(ResolutionMode { width: 1920, height: 1080, refresh_rate: 0 }), ..
            }),
            SessionEvent::Display { x: 1920, y: 0, width: 1920, height: 1080, .. }
        ]));
    }

    #[test]
    fn quality_reports_active_decoder_output_and_merges_partial_network_updates() {
        let handler = Handler::default();
        handler.0.monitors.write().unwrap().current = 1;
        handler
            .0
            .metrics
            .lock()
            .unwrap()
            .restart(Instant::now() - Duration::from_secs(1));
        for _ in 0..57 {
            handler.on_video_decoded(1, Duration::from_millis(3));
        }
        handler.update_quality_status(QualityStatus {
            fps: [(0, 90), (1, 57)].into_iter().collect(),
            speed: Some("123.00kB/s".into()),
            codec_format: Some(scrap::CodecFormat::VP9),
            ..Default::default()
        });
        handler.update_quality_status(QualityStatus {
            delay: Some(23),
            ..Default::default()
        });
        let SessionEvent::Quality { index, update: quality } = handler.0.drain_events().pop().unwrap() else {
            panic!("expected quality update")
        };
        assert_eq!(index, 1);
        assert_eq!(quality.decoded_fps, Some(57));
        assert_eq!(quality.receive_rate.as_deref(), Some("123.00kB/s"));
        assert_eq!(quality.codec, Some(scrap::CodecFormat::VP9.to_string()));
        assert_eq!(quality.round_trip_ms, Some(23));
        handler.0.monitors.write().unwrap().pending = Some(0);
        handler.update_quality_status(QualityStatus::default());
        assert!(handler.0.drain_events().is_empty());
    }

    #[test]
    fn monitor_selection_accepts_only_available_advertised_displays() {
        let handle = SessionHandle {
            session: Session::default(),
        };
        let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel();
        *handle.session.sender.write().unwrap() = Some(sender);
        let handler = &handle.session.ui_handler;
        let online = DisplayInfo {
            width: 1920,
            height: 1080,
            online: true,
            ..Default::default()
        };
        handler.set_displays(&vec![online.clone(), online, DisplayInfo::default()]);
        assert!(handle.switch_monitor(1).is_err());
        handler.0.connected.store(true, Ordering::Release);
        handler.0.keyboard.store(false, Ordering::Release);
        assert!(handle.switch_monitor(2).is_err());
        assert!(handle.switch_monitor(99).is_err());
        assert!(receiver.try_recv().is_err());
        handle.switch_monitor(1).unwrap();
        let Data::Message(message) = receiver.try_recv().unwrap() else {
            panic!("expected monitor request")
        };
        assert_eq!(message.misc().switch_display().display, 1);
        if !crate::ui_interface::use_texture_render() {
            let Data::Message(message) = receiver.try_recv().unwrap() else {
                panic!("expected single-display capture")
            };
            assert_eq!(message.misc().capture_displays().set, vec![1]);
        }
        assert!(handle.switch_monitor(0).is_err());
    }

    #[test]
    fn removed_pending_monitor_reports_failure_without_resuming_input() {
        let handle = SessionHandle {
            session: Session::default(),
        };
        let (sender, _receiver) = tokio::sync::mpsc::unbounded_channel();
        *handle.session.sender.write().unwrap() = Some(sender);
        let handler = &handle.session.ui_handler;
        let online = DisplayInfo {
            width: 1,
            height: 1,
            online: true,
            ..Default::default()
        };
        handler.set_peer_info(&PeerInfo {
            displays: vec![online.clone(), online.clone(), online.clone()],
            ..Default::default()
        });
        handle.switch_monitor(2).unwrap();
        handler.set_displays(&vec![online.clone(), online, DisplayInfo::default()]);
        assert!(handle.drain_events().iter().any(|event| matches!(
            event, SessionEvent::Error(message) if message == "Requested display disconnected. Reconnect and select an available display."
        )));
        assert!(handle
            .send_input(InputCommand::Key(KeyEvent::default()))
            .is_err());
        assert!(handle.switch_monitor(1).is_err());
    }

    #[test]
    fn monitor_switch_waits_for_host_and_rejects_old_display_frames() {
        let handle = SessionHandle {
            session: Session::default(),
        };
        let (sender, _receiver) = tokio::sync::mpsc::unbounded_channel();
        *handle.session.sender.write().unwrap() = Some(sender);
        let handler = &handle.session.ui_handler;
        let online = DisplayInfo {
            width: 1,
            height: 1,
            online: true,
            ..Default::default()
        };
        handler.set_peer_info(&PeerInfo {
            displays: vec![online.clone(), online],
            ..Default::default()
        });
        handle.drain_events();
        let mut image = scrap::ImageRgb {
            raw: vec![1, 2, 3, 255],
            w: 1,
            h: 1,
            fmt: scrap::ImageFormat::ABGR,
            align: 1,
        };
        handler.on_rgba(0, &mut image);
        handle.switch_monitor(1).unwrap();
        assert!(handle.take_frame(0).is_none());
        handler.on_rgba(0, &mut image);
        handler.on_rgba(1, &mut image);
        assert!(handle.take_frame(1).is_none());
        handler.switch_display(&SwitchDisplay {
            display: 0,
            width: 1,
            height: 1,
            ..Default::default()
        });
        assert!(handle.take_frame(1).is_none());
        assert!(!handle
            .drain_events()
            .iter()
            .any(|event| matches!(event, SessionEvent::Display { .. })));
        handler.switch_display(&SwitchDisplay {
            display: 1,
            x: -1920,
            y: 100,
            width: 1,
            height: 1,
            ..Default::default()
        });
        handler.on_rgba(0, &mut image);
        assert!(handle.take_frame(0).is_none());
        assert!(handle.drain_events().iter().any(|event| matches!(
            event,
            SessionEvent::Display {
                index: 1,
                x: -1920,
                y: 100,
                ..
            }
        )));
        assert_eq!(handle.take_frame(1).unwrap().display, 1);
    }

    #[test]
    fn refresh_metadata_keeps_the_last_decoded_frame_at_the_same_size() {
        let handle = SessionHandle {
            session: Session::default(),
        };
        let handler = &handle.session.ui_handler;
        handler.set_peer_info(&PeerInfo {
            displays: vec![DisplayInfo {
                width: 1,
                height: 1,
                online: true,
                ..Default::default()
            }],
            ..Default::default()
        });
        let mut image = scrap::ImageRgb {
            raw: vec![1, 2, 3, 255],
            w: 1,
            h: 1,
            fmt: scrap::ImageFormat::ARGB,
            align: 1,
        };
        for width in [1, 2] {
            image.raw[0] = 42;
            handler.on_rgba(0, &mut image);
            handler.switch_display(&SwitchDisplay {
                width,
                height: 1,
                ..Default::default()
            });
            assert_eq!(
                handle.take_frame(0).map(|frame| frame.bgra[0]),
                (width == 1).then_some(42)
            );
        }
    }

    #[tokio::test]
    async fn single_slot_latest_frame_replaces_old_frame_without_waiting() {
        let handle = SessionHandle {
            session: Session {
                ui_handler: Handler(Arc::new(Mailbox {
                    frame: ArrayQueue::new(1), ..Default::default()
                })),
                ..Default::default()
            },
        };
        let handler = &handle.session.ui_handler;
        handler.set_displays(&vec![DisplayInfo { width: 1, height: 1, online: true, ..Default::default() }]);
        let updates = handle.updates();
        let mut image = scrap::ImageRgb {
            raw: vec![1, 2, 3, 255],
            w: 1,
            h: 1,
            fmt: scrap::ImageFormat::ABGR,
            align: 1,
        };
        handler.on_rgba(0, &mut image);
        image.raw[0] = 9;
        handler.on_rgba(0, &mut image);
        assert!(
            tokio::time::timeout(std::time::Duration::from_secs(1), updates.wait())
                .await
                .unwrap()
        );
        // The notification relay can wake before the UI renders. Further
        // replacements must not wake it again until the pending frame is taken.
        image.raw[0] = 10;
        handler.on_rgba(0, &mut image);
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(10), updates.wait())
                .await
                .is_err()
        );
        assert_eq!(handle.take_frame(0).unwrap().bgra[2], 10);
        assert!(handle.take_frame(0).is_none());
        image.raw[0] = 11;
        handler.on_rgba(0, &mut image);
        assert!(
            tokio::time::timeout(std::time::Duration::from_secs(1), updates.wait())
                .await
                .unwrap()
        );
        assert_eq!(handle.take_frame(0).unwrap().bgra[2], 11);
    }
    #[test]
    fn mobile_keyboard_gates_unicode_controls_and_view_only() {
        let text = |value: &str| {
            let mut event = KeyEvent::new();
            event.set_seq(value.into());
            InputCommand::Key(event)
        };
        for platform in ["Mac OS", "Windows"] {
            assert!(mobile_keyboard_permitted(true, platform, &text("你好😀")));
            assert!(!mobile_keyboard_permitted(false, platform, &text("a")));
        }
        assert!(mobile_keyboard_permitted(true, "Linux", &text("ASCII !")));
        for value in ["你好", "😀", "a\nb", "\t", "\u{7f}"] {
            assert!(!mobile_keyboard_permitted(true, "Linux", &text(value)));
        }
        assert!(!mobile_keyboard_permitted(true, "unknown", &text("a")));
        let mut key = KeyEvent::new(); key.press = true; key.set_control_key(ControlKey::Return);
        assert!(mobile_keyboard_permitted(true, "Linux", &InputCommand::Key(key.clone())));
        key.modifiers.push(ControlKey::Control.into());
        assert!(mobile_keyboard_permitted(true, "Linux", &InputCommand::Key(key.clone())));
        assert!(!mobile_keyboard_permitted(true, "Mac OS", &InputCommand::Key(key)));
    }

    #[test]
    fn mobile_pointer_requires_explicit_capability_and_rejects_keys() {
        use base::session_protocol::input::{MOUSE_BUTTON_WHEEL, MOUSE_TYPE_DOWN, MOUSE_TYPE_UP};
        for mask in [
            0,
            MOUSE_TYPE_DOWN | (MOUSE_BUTTON_WHEEL << 3),
            MOUSE_TYPE_UP | (MOUSE_BUTTON_WHEEL << 3),
        ] {
            let pointer = InputCommand::Mouse(MouseEvent { mask, ..Default::default() });
            assert!(!mobile_pointer_permitted(false, &pointer));
            assert!(mobile_pointer_permitted(true, &pointer));
        }
        assert!(!mobile_pointer_permitted(true, &InputCommand::Key(KeyEvent::default())));
    }

    #[test]
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    fn offline_current_monitor_releases_input_and_allows_switching_to_an_available_display() {
        use base::session_protocol::input::{
            MOUSE_BUTTON_LEFT, MOUSE_TYPE_DOWN, MOUSE_TYPE_MOVE, MOUSE_TYPE_UP, MOUSE_TYPE_WHEEL,
        };

        for remove_all in [false, true] {
            let handle = SessionHandle { session: Session::default() };
            let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel();
            *handle.session.sender.write().unwrap() = Some(sender);
            let handler = &handle.session.ui_handler;
            handler.0.connected.store(true, Ordering::Release);
            let online = DisplayInfo { width: 1, height: 1, online: true, ..Default::default() };
            handler.set_peer_info(&PeerInfo {
                displays: vec![online.clone(), online.clone()],
                ..Default::default()
            });
            handle.send_input(InputCommand::Key(KeyEvent { down: true, ..Default::default() })).unwrap();
            assert!(receiver.try_recv().is_ok());
            let mut image = scrap::ImageRgb {
                raw: vec![1, 2, 3, 255], w: 1, h: 1, fmt: scrap::ImageFormat::ABGR, align: 1,
            };
            handler.on_rgba(0, &mut image);
            let displays = if remove_all { vec![] } else { vec![DisplayInfo::default(), online.clone()] };
            handler.set_displays(&displays);
            assert!(handle.take_frame(0).is_none());
            handler.on_rgba(0, &mut image);
            assert!(handle.take_frame(0).is_none());
            handler.on_rgba(0, &mut image);
            for event in [
                KeyEvent { down: true, ..Default::default() },
                KeyEvent { press: true, ..Default::default() },
            ] {
                assert!(handle.send_input(InputCommand::Key(event)).is_err());
            }
            let mut text = KeyEvent::new();
            text.set_seq("must not type".into());
            assert!(handle.send_input(InputCommand::Key(text)).is_err());
            let mut unicode = KeyEvent::new();
            unicode.set_unicode(u32::from('a'));
            assert!(handle.send_input(InputCommand::Key(unicode)).is_err());
            for kind in [MOUSE_TYPE_MOVE, MOUSE_TYPE_DOWN, MOUSE_TYPE_WHEEL] {
                assert!(handle.send_input(InputCommand::Mouse(MouseEvent {
                    mask: kind | (MOUSE_BUTTON_LEFT << 3), ..Default::default()
                })).is_err());
            }
            assert!(receiver.try_recv().is_err());
            let mut release = KeyEvent::new();
            release.set_control_key(ControlKey::Control);
            handle.send_input(InputCommand::Key(release)).unwrap();
            handle.send_input(InputCommand::Mouse(MouseEvent {
                mask: MOUSE_TYPE_UP | (MOUSE_BUTTON_LEFT << 3), ..Default::default()
            })).unwrap();
            assert!(matches!(receiver.try_recv(), Ok(Data::Message(message)) if !message.key_event().down));
            assert!(matches!(receiver.try_recv(), Ok(Data::Message(message)) if message.mouse_event().mask & 7 == MOUSE_TYPE_UP));
            assert!(receiver.try_recv().is_err());
            handler.set_displays(&vec![online.clone(), online]);
            assert!(handle.take_frame(0).is_none());
            handle.send_input(InputCommand::Key(KeyEvent { down: true, ..Default::default() })).unwrap();
            assert!(matches!(receiver.try_recv(), Ok(Data::Message(message)) if message.key_event().down));
            image.raw = vec![5, 6, 7, 255];
            handler.on_rgba(0, &mut image);
            assert_eq!(handle.take_frame(0).unwrap().display, 0);
            if !remove_all {
                handler.set_displays(&displays);
                handle.switch_monitor(1).unwrap();
                assert!(matches!(receiver.try_recv(), Ok(Data::Message(message)) if message.misc().switch_display().display == 1));
                handler.switch_display(&SwitchDisplay { display: 1, width: 1, height: 1, ..Default::default() });
                handle.send_input(InputCommand::Key(KeyEvent { down: true, ..Default::default() })).unwrap();
                image.raw = vec![5, 6, 7, 255];
                handler.on_rgba(1, &mut image);
                assert_eq!(handle.take_frame(1).unwrap().display, 1);
            }
        }
    }

    #[test]
    fn typed_input_preserves_key_order_and_rejects_disconnected_input() {
        let handle = SessionHandle {
            session: Session::default(),
        };
        let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel();
        *handle.session.sender.write().unwrap() = Some(sender);
        handle
            .session
            .ui_handler
            .0
            .connected
            .store(true, Ordering::Release);
        if cfg!(all(any(target_os = "ios", target_os = "android"), feature = "gpui-mobile-session")) {
            assert!(handle.send_input(InputCommand::Key(KeyEvent::default())).is_err());
            assert!(receiver.try_recv().is_err());
            return;
        }
        handle.session.ui_handler.set_displays(&vec![DisplayInfo {
            width: 1,
            height: 1,
            online: true,
            ..Default::default()
        }]);
        for down in [true, false] {
            handle
                .send_input(InputCommand::Key(KeyEvent {
                    down,
                    ..Default::default()
                }))
                .unwrap();
        }
        for down in [true, false] {
            let Data::Message(message) = receiver.try_recv().unwrap() else {
                panic!("Expected key message");
            };
            let Some(message::Union::KeyEvent(key)) = message.union else {
                panic!("Expected key input");
            };
            assert_eq!(key.down, down);
        }
        handle.session.ui_handler.set_permission("keyboard", false);
        let error = handle
            .send_input(InputCommand::Mouse(MouseEvent {
                mask: base::session_protocol::input::MOUSE_TYPE_UP,
                ..Default::default()
            }))
            .unwrap_err();
        assert!(error.is::<InputPermissionDenied>());
        assert_eq!(error.to_string(), "Remote input permission is disabled");
        assert!(receiver.try_recv().is_err());
        handle.session.ui_handler.set_permission("keyboard", true);
        handle.disconnect();
        assert!(handle
            .send_input(InputCommand::Key(KeyEvent::default()))
            .is_err());
    }
    #[test]
    fn target_fps_requires_connected_session_and_sends_only_requested_option() {
        let handle = SessionHandle {
            session: Session::default(),
        };
        let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel();
        *handle.session.sender.write().unwrap() = Some(sender);
        assert!(handle.set_target_fps(TargetFps::FPS_60).is_err());
        assert!(receiver.try_recv().is_err());
        handle
            .session
            .ui_handler
            .0
            .connected
            .store(true, Ordering::Release);
        for target in [
            TargetFps::FPS_30,
            TargetFps::FPS_60,
            TargetFps::FPS_90,
            TargetFps::FPS_120,
            TargetFps::new(75).unwrap(),
            TargetFps::new(144).unwrap(),
            TargetFps::new(240).unwrap(),
        ] {
            handle.set_target_fps(target).unwrap();
            let Data::Message(message) = receiver.try_recv().unwrap() else {
                panic!("Expected option message");
            };
            let Some(message::Union::Misc(misc)) = message.union else {
                panic!("Expected misc message");
            };
            let Some(misc::Union::Option(option)) = misc.union else {
                panic!("Expected FPS option");
            };
            assert_eq!(
                option,
                OptionMessage {
                    custom_fps: target.value(),
                    streaming_mode: if target == TargetFps::FPS_30 { BoolOption::No } else { BoolOption::Yes }.into(),
                    ..Default::default()
                }
            );
        }
        assert!(TargetFps::new(0).is_none());
        assert!(TargetFps::new(1001).is_none());
        handle.disconnect();
        assert!(handle.set_target_fps(TargetFps::FPS_120).is_err());
    }
    #[tokio::test]
    async fn updates_coalesce_before_waiting_and_wake_on_close() {
        let handle = SessionHandle {
            session: Session::default(),
        };
        let updates = handle.updates();
        handle.session.ui_handler.event(SessionEvent::Connecting);
        handle.session.ui_handler.event(SessionEvent::Connected);
        assert!(
            tokio::time::timeout(std::time::Duration::from_secs(1), updates.wait())
                .await
                .unwrap()
        );
        assert_eq!(handle.drain_events().len(), 2);
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(10), updates.wait())
                .await
                .is_err()
        );
        let close = async {
            tokio::task::yield_now().await;
            handle.disconnect();
        };
        let (open, ()) = tokio::join!(updates.wait(), close);
        assert!(!open);
        assert!(!updates.wait().await);
        // A decoder callback that arrives after close cannot restore the image.
        let mut image = scrap::ImageRgb {
            raw: vec![1, 2, 3, 255],
            w: 1,
            h: 1,
            fmt: scrap::ImageFormat::ARGB,
            align: 1,
        };
        handle.session.ui_handler.on_rgba(0, &mut image);
        assert!(handle.take_frame(0).is_none());
    }
    #[test]
    fn mobile_pc_keyboard_accepts_one_shot_keys_and_chords_with_permission() {
        for platform in ["Windows", "Linux"] {
            for chr in ['a', 'c', 'v', 'x', 'z', 's', 'q', '0', ' ', '+'] {
                let mut key = KeyEvent::new();
                key.set_chr(chr as u32);
                key.press = true;
                for modifiers in [vec![], vec![ControlKey::Control],
                    vec![ControlKey::Control, ControlKey::Shift, ControlKey::Alt, ControlKey::Meta]] {
                    key.modifiers = modifiers.into_iter().map(Into::into).collect();
                    let input = InputCommand::Key(key.clone());
                    assert!(mobile_keyboard_permitted(true, platform, &input));
                    assert!(!mobile_keyboard_permitted(false, platform, &input));
                    assert!(!mobile_keyboard_permitted(true, "unknown", &input));
                    if !key.modifiers.is_empty() {
                        assert!(!mobile_keyboard_permitted(true, "Mac OS", &input));
                    }
                }
            }
            for control in [ControlKey::Return, ControlKey::F1, ControlKey::F12,
                ControlKey::Home, ControlKey::PageDown, ControlKey::Snapshot, ControlKey::Meta,
                ControlKey::CapsLock, ControlKey::Scroll, ControlKey::Pause] {
                let mut key = KeyEvent::new(); key.set_control_key(control); key.press = true;
                assert!(mobile_keyboard_permitted(true, platform, &InputCommand::Key(key.clone())));
                key.modifiers.push(ControlKey::Shift.into());
                assert!(mobile_keyboard_permitted(true, platform, &InputCommand::Key(key)));
            }
        }
    }

    #[test]
    fn mobile_pc_keyboard_rejects_held_keys_and_malformed_chords() {
        let mut key = KeyEvent::new(); key.set_chr('c' as u32); key.press = true;
        key.modifiers.push(ControlKey::Control.into());
        key.down = true;
        assert!(!mobile_keyboard_permitted(true, "Windows", &InputCommand::Key(key.clone())));
        key.down = false; key.press = false;
        assert!(!mobile_keyboard_permitted(true, "Windows", &InputCommand::Key(key.clone())));
        key.press = true; key.mode = KeyboardMode::Map.into();
        assert!(!mobile_keyboard_permitted(true, "Windows", &InputCommand::Key(key.clone())));
        key.mode = KeyboardMode::Legacy.into();
        for modifiers in [vec![ControlKey::Control, ControlKey::Control],
            vec![ControlKey::CapsLock], vec![ControlKey::Unknown],
            vec![ControlKey::Control, ControlKey::Shift, ControlKey::Alt, ControlKey::Meta, ControlKey::Control]] {
            key.modifiers = modifiers.into_iter().map(Into::into).collect();
            assert!(!mobile_keyboard_permitted(true, "Windows", &InputCommand::Key(key.clone())));
        }
        key.modifiers = vec![ControlKey::Control.into()];
        for chr in [0, 31, 127, '中' as u32, u32::MAX] {
            key.set_chr(chr);
            assert!(!mobile_keyboard_permitted(true, "Windows", &InputCommand::Key(key.clone())));
        }
        for control in [ControlKey::Unknown, ControlKey::Sleep] {
            key.set_control_key(control);
            assert!(!mobile_keyboard_permitted(true, "Windows", &InputCommand::Key(key.clone())));
        }
        key.set_seq("text".into());
        assert!(!mobile_keyboard_permitted(true, "Windows", &InputCommand::Key(key)));
    }

}
