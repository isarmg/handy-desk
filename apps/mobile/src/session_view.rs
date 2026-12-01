mod virtual_displays;

#[cfg(target_os = "android")]
use crate::android_video::{Layer, Placement, VideoApp};
use crate::{
    display_state::{accepts_display_update, frame_visible},
    presentation::VideoPresentation,
    remote_cursor::{CursorPresentation, PreparedCursor},
    remote_image::remote_image,
    remote_keyboard::{Command, KeyboardControl, KeyboardEvent, KeyboardPage, RemoteKeyboard},
    session_chrome::{ChromeAction, ChromeModel, ChromeMonitor, SessionChrome},
    session_input::{Control, ControlRegions, InputMode, SessionInput},
    session_layout::{self, Panel, Rect, SessionLayout},
    touch_input::{Geometry, Output, Phase, Point},
};
use base::{
    message_proto::{ControlKey, KeyEvent, MouseEvent},
    session_protocol::input,
};
use gpui::{
    Animation, AnimationExt, AppContext, AppLifecyclePhase, Bounds, Context, Entity, EventEmitter,
    FocusHandle, HitboxBehavior, IntoElement, Pixels, Render, StyleRefinement, Subscription,
    TouchEvent, TouchPhase, Window, canvas, div, prelude::*, px, rgb,
};
use librustdesk::gpui_session::{
    self, BitrateMode, InputCommand, Monitor, ResolutionMode, SessionEvent, SessionHandle,
    SessionQuality, TargetFps, VirtualDisplayRequest,
};
use native_management::manager::{NativeManager, TargetAvailability};
use std::{
    cell::Cell,
    rc::Rc,
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};
use uuid::Uuid;

pub enum SessionUiEvent {
    BackToDevices,
}

enum Reply {
    Connected(u64, Result<SessionHandle, String>),
}

pub struct SessionView {
    keyboard: Option<Entity<RemoteKeyboard>>,
    keyboard_control: Option<Rc<KeyboardControl>>,
    keyboard_subscription: Option<Subscription>,
    input: SessionInput,
    chrome: Entity<SessionChrome>,
    _chrome_events: Subscription,
    cursor_presentation: CursorPresentation,
    prepared_cursor: PreparedCursor,
    viewport_bounds: Rc<Cell<Bounds<Pixels>>>,
    layout: SessionLayout,
    monitors: Vec<Monitor>,
    current_monitor: Option<usize>,
    pending_monitor: Option<usize>,
    pending_virtual: Option<virtual_displays::PendingVirtual>,
    connected: bool,
    rail_expanded: bool,
    panel: Panel,
    mouse_buttons: bool,
    keyboard_page: KeyboardPage,
    ime_height: [Option<f32>; 2],
    rail_position: Option<(u16, u16)>,
    keyboard_pan_y: f32,
    controls_idle: Option<gpui::Task<()>>,
    presentation_active: bool,
    entry_pending: Option<(Instant, gpui::Size<Pixels>)>,
    interactive_session: bool,
    target_fps: Option<TargetFps>,
    quality: SessionQuality,
    transport: Option<String>,
    view_only: bool,
    extent: (u32, u32),
    origin: (i32, i32),
    focus: FocusHandle,
    _focus_subscriptions: Vec<Subscription>,
    runtime: tokio::runtime::Handle,
    manager: Option<Arc<NativeManager>>,
    selected: Option<SessionTarget>,
    session: Option<SessionHandle>,
    connecting: Option<tokio::task::JoinHandle<()>>,
    updates: Option<tokio::task::JoinHandle<()>>,
    generation: u64,
    sender: mpsc::Sender<Reply>,
    receiver: mpsc::Receiver<Reply>,
    wake: Arc<tokio::sync::Notify>,
    presentation: VideoPresentation,
    #[cfg(target_os = "android")]
    video_layer: Layer,
    frame_scheduled: bool,
    notice: String,
    _refresh: gpui::Task<()>,
    _lifecycle: Subscription,
}

#[derive(Clone)]
struct SessionTarget {
    device_id: Uuid,
    endpoint: Option<String>,
}

impl EventEmitter<SessionUiEvent> for SessionView {}

impl SessionView {
    pub fn new(
        runtime: tokio::runtime::Handle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let chrome = cx.new(SessionChrome::new);
        let chrome_events = cx.subscribe_in(&chrome, window, |view, _, action, window, cx| {
            view.chrome_action(*action, window, cx);
        });
        let focus = cx.focus_handle();
        let focus_subscriptions = vec![
            cx.on_blur(&focus, window, |view: &mut Self, _, cx| {
                view.release_input();
                view.publish_pointer_chrome(cx);
            }),
            cx.observe_window_activation(window, |view: &mut Self, window, cx| {
                if !window.is_window_active() {
                    view.chrome
                        .update(cx, |chrome, cx| chrome.cancel_bitrate(cx));
                    view.release_input();
                    if let Some(control) = &view.keyboard_control {
                        control.cancel();
                    }
                    view.publish_pointer_chrome(cx);
                } else {
                    view.wake.notify_one();
                }
            }),
            cx.observe_window_visibility(window, |view: &mut Self, visibility, _, _| {
                if visibility == gpui::WindowVisibility::Visible {
                    view.wake.notify_one();
                }
            }),
        ];
        let mut focus_subscriptions = focus_subscriptions;
        focus_subscriptions.push(cx.observe_window_bounds(window, |view, _, cx| {
            view.chrome
                .update(cx, |chrome, cx| chrome.cancel_bitrate(cx));
            view.release_input();
            if let Some(control) = &view.keyboard_control {
                control.cancel();
            }
            view.publish_pointer_chrome(cx);
            view.wake.notify_one();
        }));
        let (sender, receiver) = mpsc::channel();
        let wake = Arc::new(tokio::sync::Notify::new());
        #[cfg(target_os = "android")]
        let video_layer = Layer::new(
            cx.try_global::<VideoApp>().map(|app| app.0.clone()),
            wake.clone(),
        );
        let refresh_wake = wake.clone();
        let refresh = cx.spawn_in(window, async move |view, cx| {
            loop {
                refresh_wake.notified().await;
                if view
                    .update_in(cx, |view: &mut Self, window, cx| {
                        view.consume(window, cx);
                        view.schedule_frame(window, cx);
                    })
                    .is_err()
                {
                    break;
                }
            }
        });
        let window_handle = window.window_handle();
        let weak = cx.entity().downgrade();
        let lifecycle = cx.on_app_lifecycle(move |phase, cx| {
            if matches!(phase, AppLifecyclePhase::Inactive) {
                let _ = weak.update(cx, |view, cx| {
                    view.release_input();
                    if let Some(session) = &view.session {
                        if let Err(error) = session.set_audio_enabled(false) {
                            view.notice = error.to_string();
                        }
                    }
                    cx.notify();
                });
            }
            if matches!(
                phase,
                AppLifecyclePhase::Background | AppLifecyclePhase::Disconnected
            ) {
                let _ = weak.update(cx, |view, cx| {
                    view.stop();
                    cx.notify();
                });
                // Release the cached image before suspension, without waiting for another frame.
                // A closed window already released its renderer resources.
                let _ = cx.update_window(window_handle, |_, window, cx| {
                    let _ = weak.update(cx, |view, _| {
                        if let Err(error) = view
                            .presentation
                            .update::<librustdesk::gpui_session::Frame>(None, window)
                        {
                            view.notice = error;
                        }
                        view.prepared_cursor = PreparedCursor::default();
                        if let Err(error) = view.cursor_presentation.clear(window) {
                            view.notice = error;
                        }
                        window.set_remote_session_presentation(false);
                        #[cfg(target_os = "android")]
                        window.set_background_appearance(gpui::WindowBackgroundAppearance::Opaque);
                        view.presentation_active = false;
                    });
                });
            }
        });
        Self {
            keyboard: None,
            keyboard_control: None,
            keyboard_subscription: None,
            input: SessionInput::default(),
            chrome,
            _chrome_events: chrome_events,
            cursor_presentation: CursorPresentation::default(),
            prepared_cursor: PreparedCursor::default(),
            viewport_bounds: Rc::new(Cell::new(Bounds::default())),
            layout: SessionLayout::default(),
            monitors: Vec::new(),
            current_monitor: None,
            pending_monitor: None,
            pending_virtual: None,
            connected: false,
            rail_expanded: false,
            panel: Panel::None,
            mouse_buttons: true,
            keyboard_page: KeyboardPage::Input,
            ime_height: [None; 2],
            rail_position: None,
            keyboard_pan_y: 0.,
            controls_idle: None,
            presentation_active: false,
            entry_pending: None,
            interactive_session: false,
            target_fps: None,
            quality: SessionQuality::default(),
            transport: None,
            view_only: false,
            extent: (0, 0),
            origin: (0, 0),
            focus,
            _focus_subscriptions: focus_subscriptions,
            runtime,
            manager: None,
            selected: None,
            session: None,
            connecting: None,
            updates: None,
            generation: 0,
            sender,
            receiver,
            wake,
            presentation: VideoPresentation::default(),
            #[cfg(target_os = "android")]
            video_layer,
            frame_scheduled: false,
            notice: "选择已授权设备查看画面".into(),
            _refresh: refresh,
            _lifecycle: lifecycle,
        }
    }

    pub fn attach(&mut self, manager: Arc<NativeManager>) {
        self.manager = Some(manager);
    }

    pub fn stop(&mut self) {
        #[cfg(target_os = "android")]
        self.video_layer.clear();
        if let Some(control) = self.keyboard_control.take() {
            control.configure(false, false, false);
            control.cancel();
        }
        self.keyboard.take();
        self.keyboard_subscription.take();
        self.release_input();
        drop(self.input.reset());
        self.monitors.clear();
        self.current_monitor = None;
        self.pending_monitor = None;
        self.pending_virtual = None;
        self.connected = false;
        self.interactive_session = false;
        self.controls_idle.take();
        self.entry_pending = None;
        self.panel = Panel::None;
        self.rail_expanded = false;
        self.prepared_cursor = PreparedCursor::default();
        self.target_fps = None;
        self.quality = SessionQuality::default();
        self.transport = None;
        self.extent = (0, 0);
        self.origin = (0, 0);
        self.generation = self.generation.wrapping_add(1);
        if let Some(task) = self.connecting.take() {
            task.abort();
        }
        if let Some(task) = self.updates.take() {
            task.abort();
        }
        drop(self.session.take());
        self.selected = None;
        self.presentation.invalidate();
        self.wake.notify_one();
        self.notice = "会话已断开".into();
        // Dropping a queued result also disconnects its session handle.
        for reply in self.receiver.try_iter() {
            drop(reply);
        }
    }

    pub fn leave(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.stop();
        self.panel = Panel::None;
        self.sync_presentation(window);
        self.prepared_cursor = PreparedCursor::default();
        if let Err(error) = self.cursor_presentation.clear(window) {
            self.notice = error;
        }
        self.publish_chrome(cx);
        if let Err(error) = self
            .presentation
            .update::<librustdesk::gpui_session::Frame>(None, window)
        {
            self.notice = error;
        }
        cx.notify();
    }

    pub fn connect(
        &mut self,
        device_id: Uuid,
        endpoint: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.stop();
        self.selected = Some(SessionTarget {
            device_id,
            endpoint: endpoint.clone(),
        });
        if let Some(reason) = self.authorization_blocker(endpoint.is_none()) {
            self.selected = None;
            self.notice = reason.into();
            cx.notify();
            return;
        }
        self.entry_pending = Some((Instant::now(), gpui::Size::default()));
        let generation = self.generation;
        let sender = self.sender.clone();
        let wake = self.wake.clone();
        self.notice = "正在建立授权会话…".into();
        let interactive = !self.view_only;
        self.interactive_session = interactive;
        self.sync_presentation(window);
        self.connecting = Some(self.runtime.spawn(async move {
            let device_id = device_id.to_string();
            let result = if let Some(endpoint) = endpoint {
                gpui_session::connect_direct_mobile(&device_id, &endpoint, interactive).await
            } else if interactive {
                gpui_session::connect_interactive(&device_id).await
            } else {
                gpui_session::connect(&device_id).await
            }
            .map_err(|error| error.to_string());
            let _ = sender.send(Reply::Connected(generation, result));
            wake.notify_one();
        }));
        self.publish_chrome(cx);
        cx.notify();
    }

    fn authorized(&self) -> bool {
        self.authorization_blocker(false).is_none()
    }

    fn authorization_blocker(&self, require_address: bool) -> Option<&'static str> {
        let Some(target) = self.selected.as_ref() else {
            return Some("未选择被控端。");
        };
        let Some(manager) = self.manager.as_ref() else {
            return Some("管理连接暂时不可用，请在恢复后重连。");
        };
        let availability = if require_address {
            manager.target_availability(target.device_id)
        } else {
            manager.session_availability(target.device_id)
        };
        match availability {
            TargetAvailability::Available => None,
            TargetAvailability::ManagementUnavailable => {
                Some("管理连接暂时不可用，请在恢复后重连。")
            }
            TargetAvailability::Denied => Some("当前设备没有访问该被控端的授权。"),
            TargetAvailability::Offline => Some("被控端暂时不可达，请确认被控端在线。"),
        }
    }

    pub fn check_authorization(&mut self, cx: &mut Context<Self>) {
        if self.selected.is_some()
            && let Some(reason) = self.authorization_blocker(false)
        {
            self.stop_for_authorization(reason);
            self.publish_chrome(cx);
            cx.notify();
        }
    }

    fn stop_for_authorization(&mut self, reason: &'static str) {
        #[cfg(debug_assertions)]
        log::info!("session_management_gate closed reason={reason}");
        self.stop();
        self.notice = reason.into();
    }

    fn input_allowed(&self) -> bool {
        !self.view_only
            && self.pending_monitor.is_none()
            && !self
                .pending_virtual
                .as_ref()
                .is_some_and(|pending| pending.configure)
            && self.authorized()
            && self.extent.0 > 0
            && self.extent.1 > 0
            && self
                .session
                .as_ref()
                .is_some_and(SessionHandle::touch_input_allowed)
    }

    fn release_input(&mut self) {
        let releases = self.input.cancel();
        self.send_outputs(releases);
    }

    fn send_outputs(&mut self, outputs: Vec<Output>) {
        let Some(session) = &self.session else {
            return;
        };
        let mut failure = None;
        for output in outputs {
            let update_position = !matches!(output, Output::Scroll(_, _));
            let (mask, x, y) = match output {
                Output::Move(x, y) => (input::MOUSE_TYPE_MOVE, x, y),
                Output::Down(x, y) => (
                    input::MOUSE_TYPE_DOWN | (input::MOUSE_BUTTON_LEFT << 3),
                    x,
                    y,
                ),
                Output::Up(x, y) => (input::MOUSE_TYPE_UP | (input::MOUSE_BUTTON_LEFT << 3), x, y),
                Output::RightDown(x, y) => (
                    input::MOUSE_TYPE_DOWN | (input::MOUSE_BUTTON_RIGHT << 3),
                    x,
                    y,
                ),
                Output::RightUp(x, y) => (
                    input::MOUSE_TYPE_UP | (input::MOUSE_BUTTON_RIGHT << 3),
                    x,
                    y,
                ),
                Output::MiddleDown(x, y) => (
                    input::MOUSE_TYPE_DOWN | (input::MOUSE_BUTTON_WHEEL << 3),
                    x,
                    y,
                ),
                Output::MiddleUp(x, y) => (
                    input::MOUSE_TYPE_UP | (input::MOUSE_BUTTON_WHEEL << 3),
                    x,
                    y,
                ),
                Output::Scroll(x, y) => (input::MOUSE_TYPE_TRACKPAD, x, y),
            };
            if let Err(error) = session.send_input(InputCommand::Mouse(MouseEvent {
                mask,
                x,
                y,
                ..Default::default()
            })) {
                if error.is::<gpui_session::InputPermissionDenied>() {
                    drop(self.input.cancel());
                    return;
                }
                failure = Some(error.to_string());
                break;
            }
            if update_position {
                session.update_local_cursor_position(x, y);
            }
        }
        if let Some(error) = failure {
            // Stop sending after a failure; remote release delivery is best-effort.
            drop(self.input.reset());
            self.stop();
            self.notice = error;
        }
    }

    fn touch_event(
        &mut self,
        event: &TouchEvent,
        geometry: Geometry,
        controls: ControlRegions,
        generation: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if generation != self.generation {
            return;
        }
        let phase = match event.phase {
            TouchPhase::Started => Phase::Started,
            TouchPhase::Moved => Phase::Moved,
            TouchPhase::Ended => Phase::Ended,
            TouchPhase::Cancelled => Phase::Cancelled,
        };
        if !self.input_allowed() {
            // The raw owner still receives new fingers until the captured sequence ends.
            let output = self.input.cancel_event(event.id.0, phase);
            self.send_outputs(output);
            self.publish_pointer_chrome(cx);
            return;
        }
        if phase == Phase::Started {
            self.controls_idle.take();
            if let Some(control) = &self.keyboard_control {
                control.cancel();
            }
            if self.panel != Panel::Keyboard {
                window.dismiss_virtual_keyboard();
                self.focus.focus(window, cx);
            }
        }
        let had_pending = self.input.pending();
        let output = self.input.event(
            event.id.0,
            phase,
            Point(event.position.x.into(), event.position.y.into()),
            geometry,
            controls,
        );
        self.send_outputs(output);
        if self.input.pending() && !had_pending {
            cx.on_next_frame(window, |view, window, cx| view.flush_touch(window, cx));
        }
        self.prepare_cursor(window);
        self.publish_pointer_chrome(cx);
        if !self.input.active() {
            self.arm_controls_hide(window, cx);
        }
        cx.notify();
    }

    fn flush_touch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.input_allowed() {
            self.release_input();
        }
        let pending = self.input.flush();
        self.send_outputs(pending);
        self.prepare_cursor(window);
        self.publish_pointer_chrome(cx);
        if self.input.pending() {
            cx.on_next_frame(window, |view, window, cx| view.flush_touch(window, cx));
        }
        cx.notify();
    }

    fn keyboard_event(&mut self, event: &KeyboardEvent, generation: u64, cx: &mut Context<Self>) {
        if generation != self.generation {
            return;
        }
        let Some(control) = &self.keyboard_control else {
            return;
        };
        if control.epoch() != event.epoch {
            return;
        }
        let allowed = self.input_allowed()
            && self
                .session
                .as_ref()
                .is_some_and(SessionHandle::keyboard_input_allowed);
        if !allowed {
            control.cancel();
            return;
        }
        let mut failure = None;
        if let Some(session) = &self.session {
            for command in &event.commands {
                let mut key = KeyEvent::new();
                match command {
                    Command::Text(text) => key.set_seq(text.clone()),
                    Command::Shortcut(shortcut) => {
                        key.set_chr(shortcut.character() as u32);
                        key.press = true;
                        key.modifiers.push(ControlKey::Control.into());
                    }
                    Command::Chord(event) => key = event.clone(),
                    Command::Key(control) => {
                        key.set_control_key(*control);
                        key.press = true;
                    }
                }
                if let Err(error) = session.send_input(InputCommand::Key(key)) {
                    if error.is::<gpui_session::InputPermissionDenied>() {
                        control.cancel();
                        break;
                    }
                    failure = Some(error.to_string());
                    break;
                }
            }
        }
        if let Some(error) = failure {
            control.cancel();
            self.stop();
            self.notice = error;
        }
        cx.notify();
    }

    fn switch_monitor(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if !self.authorized()
            || !self.connected
            || self.pending_monitor.is_some()
            || self.current_monitor == Some(index)
            || !self
                .monitors
                .iter()
                .any(|monitor| monitor.index == index && monitor.available)
        {
            return;
        }
        // Releases must precede the core's pending-display input gate.
        self.release_input();
        if let Some(control) = &self.keyboard_control {
            control.cancel();
        }
        window.dismiss_virtual_keyboard();
        let Some(session) = &self.session else { return };
        match session.switch_monitor(index) {
            Ok(()) => {
                #[cfg(target_os = "android")]
                self.video_layer.clear();
                self.pending_monitor = Some(index);
                self.quality = SessionQuality::default();
                self.extent = (0, 0);
                self.presentation.invalidate();
                if let Err(error) = self
                    .presentation
                    .update::<librustdesk::gpui_session::Frame>(None, window)
                {
                    self.stop();
                    self.notice = error;
                } else {
                    self.notice = format!("正在切换至屏幕 {}… 未响应时请断开重连。", index + 1);
                }
            }
            Err(error) => self.notice = error.to_string(),
        }
        cx.notify();
    }

    fn request_fps(&mut self, target: TargetFps, cx: &mut Context<Self>) {
        if !self.authorized() || !self.connected {
            return;
        }
        let Some(session) = &self.session else { return };
        match session.set_target_fps(target) {
            Ok(()) => self.target_fps = Some(target),
            Err(error) => self.notice = error.to_string(),
        }
        cx.notify();
    }

    fn request_bitrate(&mut self, limit_kbps: Option<u32>) {
        if !self.connected || !self.authorized() {
            return;
        }
        let Some(session) = &self.session else { return };
        let mode = limit_kbps.map_or(BitrateMode::Auto, BitrateMode::LimitKbps);
        self.notice = match session.set_bitrate_mode(mode) {
            Ok(()) => match limit_kbps {
                Some(value) => format!("已发送码率上限 {value} kbps 请求。"),
                None => "已发送自动码率请求。".into(),
            },
            Err(error) => error.to_string(),
        };
    }

    fn request_resolution(
        &mut self,
        mode: ResolutionMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.connected || !self.authorized() || self.view_only {
            return;
        }
        self.release_input();
        self.hide_keyboard(window, cx);
        let Some(session) = &self.session else { return };
        self.notice = match session.set_resolution(mode) {
            Ok(()) => {
                self.extent = (0, 0);
                self.presentation.invalidate();
                if mode.refresh_rate == 0 {
                    format!("已发送 {}×{} 分辨率请求。", mode.width, mode.height)
                } else {
                    format!(
                        "已发送 {}×{} @{} Hz 显示模式请求。",
                        mode.width, mode.height, mode.refresh_rate
                    )
                }
            }
            Err(error) => error.to_string(),
        };
    }

    fn request_virtual_display(
        &mut self,
        request: VirtualDisplayRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.connected || !self.authorized() || self.view_only {
            return;
        }
        self.release_input();
        self.hide_keyboard(window, cx);
        let Some(session) = &self.session else { return };
        self.notice = match session.request_virtual_display(request) {
            Ok(()) => "已发送虚拟屏幕请求，可在屏幕列表查看结果。".into(),
            Err(error) => error.to_string(),
        };
    }

    fn consume(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut changed = false;
        while let Ok(Reply::Connected(generation, result)) = self.receiver.try_recv() {
            if generation != self.generation {
                continue;
            }
            changed = true;
            drop(self.connecting.take());
            match result {
                Ok(session) => {
                    if let Some(reason) = self.authorization_blocker(false) {
                        self.stop_for_authorization(reason);
                        continue;
                    }
                    let updates = session.updates();
                    let wake = self.wake.clone();
                    self.updates = Some(self.runtime.spawn(async move {
                        loop {
                            let alive = updates.wait().await;
                            wake.notify_one();
                            if !alive {
                                break;
                            }
                        }
                    }));
                    let control = KeyboardControl::new(false);
                    let keyboard_control = control.clone();
                    let keyboard = cx.new(|cx| RemoteKeyboard::new(keyboard_control, window, cx));
                    let generation = self.generation;
                    self.keyboard_subscription =
                        Some(cx.subscribe(&keyboard, move |view, _, event, cx| {
                            view.keyboard_event(event, generation, cx);
                        }));
                    self.keyboard = Some(keyboard);
                    self.keyboard_control = Some(control);
                    self.session = Some(session);
                }
                Err(error) => {
                    self.stop();
                    self.notice = error;
                }
            }
        }
        if self.selected.is_some()
            && let Some(reason) = self.authorization_blocker(false)
        {
            self.stop_for_authorization(reason);
            changed = true;
        }
        let events = self
            .session
            .as_ref()
            .map(|session| session.drain_events())
            .unwrap_or_default();
        changed |= !events.is_empty();
        for event in events {
            match event {
                SessionEvent::Transport(protocol) => self.transport = Some(protocol),
                SessionEvent::Connected => {
                    self.connected = true;
                    self.notice = "已连接，等待首帧…".into();
                    self.request_fps(TargetFps::FPS_60, cx);
                    if let Some(session) = &self.session {
                        if let Err(error) = session.subscribe_remote_cursor() {
                            self.notice = error.to_string();
                        }
                    }
                }
                SessionEvent::Monitors(monitors) => {
                    if self.current_monitor.is_some_and(|index| {
                        !monitors
                            .iter()
                            .any(|monitor| monitor.index == index && monitor.available)
                    }) {
                        self.release_input();
                        if let Some(control) = &self.keyboard_control {
                            control.cancel();
                        }
                        #[cfg(target_os = "android")]
                        {
                            self.video_layer.clear();
                            if let Some(session) = &self.session {
                                session.set_android_video_surface(None);
                            }
                        }
                        self.extent = (0, 0);
                        self.quality = SessionQuality::default();
                        self.presentation.invalidate();
                        self.notice = "当前屏幕已离线，请选择可用屏幕。".into();
                    }
                    self.monitors = monitors;
                }
                SessionEvent::Quality { index, update } => {
                    if accepts_display_update(self.current_monitor, self.pending_monitor, index)
                        && self
                            .monitors
                            .iter()
                            .any(|monitor| monitor.index == index && monitor.available)
                    {
                        self.quality.merge(update);
                    }
                }
                SessionEvent::Display { index, x, y, .. } => {
                    self.release_input();
                    if let Some(control) = &self.keyboard_control {
                        control.cancel();
                    }
                    if self.current_monitor != Some(index)
                        || self.pending_monitor.is_some()
                        || self.origin != (x, y)
                    {
                        self.quality = SessionQuality::default();
                        self.presentation.invalidate();
                        self.extent = (0, 0);
                    }
                    self.current_monitor = Some(index);
                    if self.pending_monitor == Some(index) {
                        self.pending_monitor = None;
                        self.notice = "屏幕已切换，等待首帧…".into();
                    }
                    self.origin = (x, y);
                }
                SessionEvent::Permission { name, enabled } if name == "keyboard" && !enabled => {
                    self.release_input();
                    if let Some(control) = &self.keyboard_control {
                        control.configure(false, false, false);
                        control.cancel();
                    }
                    self.notice = "服务端未允许输入 · 仅查看画面".into();
                }
                SessionEvent::Permission { name, enabled } if name == "keyboard" && enabled => {
                    self.initialize_pointer();
                    self.notice.clear();
                }
                SessionEvent::MediaControls(controls) => {
                    if let Some(target) = controls.current_resolution.and_then(|mode| {
                        let refresh_rate = mode.refresh_rate;
                        #[cfg(target_os = "ios")]
                        let refresh_rate = native_ui::presentation::stream_fps(
                            refresh_rate,
                            window.refresh_interval(cx),
                        );
                        #[cfg(target_os = "android")]
                        let refresh_rate = crate::display_state::stream_fps(
                            refresh_rate,
                            cx.try_global::<crate::android_display::DisplayLimit>()
                                .and_then(|limit| limit.0),
                        );
                        TargetFps::new(refresh_rate.min(base::session_protocol::MAX_SESSION_FPS))
                    }) && self.target_fps != Some(target)
                    {
                        self.request_fps(target, cx);
                    }
                }
                SessionEvent::VirtualDisplayResult(result) => {
                    self.finish_virtual_display_result(result, window, cx);
                }
                SessionEvent::ControlError(error) => {
                    self.notice = error;
                    if self
                        .session
                        .as_ref()
                        .is_some_and(|session| session.media_controls().virtual_display_pending)
                    {
                        self.notice
                            .push_str(" 虚拟屏结果尚未确认，请断开重连后重试。");
                    }
                }
                SessionEvent::Error(error) => {
                    self.stop();
                    self.notice = error;
                    break;
                }
                SessionEvent::Disconnected => {
                    self.stop();
                    break;
                }
                _ => {}
            }
        }
        self.sync_presentation(window);
        let audio_changed = self.session.as_ref().is_some_and(|session| {
            let audio = session.audio_status();
            let model = self.chrome.read(cx).model();
            model.audio_on != audio.enabled
                || model.audio_error.as_deref() != audio.error.as_deref()
        });
        if changed || audio_changed {
            self.publish_chrome(cx);
            cx.notify();
        }
    }

    fn schedule_frame(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.frame_scheduled && (self.session.is_some() || self.presentation.has_frame()) {
            self.frame_scheduled = true;
            cx.on_next_frame(window, |view, window, cx| {
                view.frame_scheduled = false;
                view.consume(window, cx);
                if view.session.is_some() && window.visibility() != gpui::WindowVisibility::Visible
                {
                    return;
                }
                view.prepare_frame(window, cx);
                // Mobile can have one more decoded frame waiting after this tick.
                // A new first frame will wake the UI through SessionUpdates.
                if view
                    .session
                    .as_ref()
                    .is_some_and(SessionHandle::has_pending_frame)
                {
                    view.schedule_frame(window, cx);
                }
            });
        }
    }

    fn prepare_frame(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let had_frame = self.chrome.read(cx).model().has_frame;
        let mut first_image = !had_frame || self.extent.0 == 0 || self.extent.1 == 0;
        let mut changed = false;
        let frame = self
            .session
            .as_ref()
            .filter(|_| self.pending_monitor.is_none())
            .and_then(|session| session.take_frame(self.current_monitor?));
        let extent = frame.as_ref().map(|frame| (frame.width, frame.height));
        #[cfg(target_os = "android")]
        let surface_extent = self.video_surface_size();
        #[cfg(target_os = "android")]
        let extent = surface_extent.or(extent);
        if let Some(extent) = extent {
            if self.extent != extent {
                first_image = true;
                self.release_input();
                if let Some(control) = &self.keyboard_control {
                    control.cancel();
                }
                self.extent = extent;
            }
        }
        if !self.input_allowed() {
            self.release_input();
        }
        if let Some(control) = &self.keyboard_control {
            control.configure(
                self.input_allowed()
                    && self
                        .session
                        .as_ref()
                        .is_some_and(SessionHandle::keyboard_input_allowed),
                self.session
                    .as_ref()
                    .is_some_and(SessionHandle::native_unicode_supported),
                self.session
                    .as_ref()
                    .is_some_and(SessionHandle::common_shortcuts_supported),
            );
        }
        #[cfg(target_os = "ios")]
        let result = {
            let mut frame = frame;
            let surface = frame.as_mut().and_then(|frame| {
                frame
                    .take_ios_surface()
                    .map(|surface| (surface, frame.submission()))
            });
            if let Some((surface, submitted)) = surface {
                self.presentation
                    .update_surface(surface.into_pixel_buffer().into(), window)
                    .map(|()| {
                        submitted();
                        Some(self.extent)
                    })
            } else {
                self.presentation.update(frame, window)
            }
        };
        #[cfg(target_os = "android")]
        let result = self
            .presentation
            .update(frame, window)
            .map(|image_extent| image_extent.or(surface_extent));
        match result {
            Ok(Some(_)) => {
                cx.notify();
                if first_image {
                    self.notice.clear();
                    changed = true;
                    self.arm_controls_hide(window, cx);
                }
            }
            Ok(None) => {}
            Err(error) => {
                self.stop();
                self.notice = error;
                changed = true;
            }
        }
        if self.input_allowed() {
            if let Some((geometry, controls)) = self.input_geometry() {
                let initialize = first_image || self.input.snapshot().position.is_none();
                let output = self.input.configure(geometry, controls);
                self.send_outputs(output);
                if initialize {
                    self.initialize_pointer();
                }
            }
        }
        let cursor_changed = self.prepare_cursor(window);
        self.publish_pointer_chrome(cx);
        changed |= had_frame != self.has_visible_frame();
        if changed {
            self.publish_chrome(cx);
        }
        if changed || cursor_changed {
            cx.notify();
        }
    }

    fn has_visible_frame(&self) -> bool {
        let image_ready = self.presentation.has_frame();
        #[cfg(target_os = "android")]
        let surface_extent = if image_ready {
            None
        } else {
            self.video_surface_size()
        };
        #[cfg(target_os = "ios")]
        let surface_extent = None;
        self.connected && frame_visible(self.extent, image_ready, surface_extent)
    }
}

impl SessionView {
    #[cfg(target_os = "android")]
    fn video_surface_size(&self) -> Option<(u32, u32)> {
        let (display, surface) = self.video_layer.target()?;
        accepts_display_update(self.current_monitor, self.pending_monitor, display)
            .then(|| surface.size())
            .flatten()
    }

    #[cfg(target_os = "android")]
    fn place_video_layer(&mut self, layout: SessionLayout, window: &Window) -> bool {
        use gpui::WindowBackgroundAppearance::{Opaque, Transparent};

        let placement = self
            .current_monitor
            .zip(self.target_fps)
            .and_then(|(display, fps)| {
                (self.connected
                    && self.authorized()
                    && self.pending_monitor.is_none()
                    && fps.value() > 60
                    && matches!(self.quality.codec.as_deref(), Some("H264" | "H265")))
                .then(|| {
                    Placement::new(
                        layout.video,
                        self.extent,
                        window.scale_factor(),
                        fps.value(),
                    )
                })
                .flatten()
                .map(|placement| (display, placement))
            });
        window.set_background_appearance(if placement.is_some() {
            Transparent
        } else {
            Opaque
        });
        match placement.filter(|_| matches!(window.background_appearance(), Transparent)) {
            Some((display, placement)) => self.video_layer.place(display, placement),
            None => self.video_layer.clear(),
        }
        if let Some(session) = &self.session {
            session.set_android_video_surface(self.video_layer.target());
        }
        self.video_surface_size().is_some()
    }

    fn sync_presentation(&mut self, window: &mut Window) {
        let active = self.selected.is_some();
        if active != self.presentation_active {
            window.set_remote_session_presentation(active);
            #[cfg(target_os = "android")]
            if !active {
                window.set_background_appearance(gpui::WindowBackgroundAppearance::Opaque);
            }
            self.presentation_active = active;
        }
    }

    fn input_geometry(&self) -> Option<(Geometry, ControlRegions)> {
        let bounds = self.viewport_bounds.get();
        if bounds.size.width <= px(0.) || bounds.size.height <= px(0.) {
            return None;
        }
        Some(stage_geometry(
            bounds,
            self.layout,
            self.extent,
            self.origin,
        ))
    }

    fn initialize_pointer(&mut self) {
        if self.input.mode() != InputMode::Pointer || !self.input_allowed() {
            return;
        }
        if let Some(position) = self
            .session
            .as_ref()
            .and_then(|session| session.cursor_snapshot().position)
        {
            self.input.set_position(position);
        }
        // An unknown/out-of-screen host point uses the model's clamped center.
        // Align the host once as well, so the initial visible arrow has the same click target.
        if let Some((x, y)) = self.input.snapshot().position {
            self.send_outputs(vec![Output::Move(x, y)]);
        }
    }

    fn prepare_cursor(&mut self, window: &mut Window) -> bool {
        let mut snapshot = self
            .session
            .as_ref()
            .filter(|_| {
                self.pending_monitor.is_none() && self.has_visible_frame() && self.authorized()
            })
            .map(SessionHandle::cursor_snapshot);
        // Pointer-mode painting and clicks share one continuous local position.
        // The host cursor mailbox can still contain an older position after a finger lifts.
        let local = if snapshot.is_some()
            && self.input.mode() == InputMode::Pointer
            && self.input_allowed()
        {
            self.input.snapshot().position
        } else {
            if snapshot
                .as_ref()
                .is_some_and(|snapshot| snapshot.position.is_none())
            {
                snapshot = None;
            }
            None
        };
        let cursor = match self
            .cursor_presentation
            .prepare(snapshot.as_ref(), local, window)
        {
            Ok(cursor) => cursor,
            Err(error) => {
                gpui_session::log_cursor_render_failure(&error);
                PreparedCursor::default()
            }
        };
        let changed = !self.prepared_cursor.same_visual(&cursor);
        self.prepared_cursor = cursor;
        changed
    }

    fn publish_chrome(&self, cx: &mut Context<Self>) {
        let audio = self.session.as_ref().map(SessionHandle::audio_status);
        let pointer = self.input.snapshot();
        let media = self
            .session
            .as_ref()
            .map(SessionHandle::media_controls)
            .unwrap_or_default();
        let (submission, submitted_fps) = ("UI提交", self.quality.submitted_fps);
        #[cfg(target_os = "ios")]
        let decoder = if self.presentation.surface().is_some() {
            " · VideoToolbox"
        } else {
            ""
        };
        #[cfg(target_os = "android")]
        let decoder = "";
        #[cfg(target_os = "android")]
        let (submission, submitted_fps) = if self.video_surface_size().is_some() {
            ("Surface提交", self.quality.surface_submitted_fps)
        } else {
            (submission, submitted_fps)
        };
        let model = ChromeModel {
            layout: self.mouse_layout(),
            connecting: self.connecting.is_some(),
            connected: self.connected,
            has_frame: self.has_visible_frame(),
            notice: self.notice.clone(),
            pointer_mode: self.input.mode() == InputMode::Pointer,
            view_only: self.view_only,
            can_control: self
                .session
                .as_ref()
                .is_some_and(SessionHandle::touch_input_allowed)
                && self.authorized(),
            can_request_control: self.connected && self.authorized() && !self.interactive_session,
            mouse_buttons: self.mouse_buttons,
            rail_expanded: self.rail_expanded,
            panel: self.panel,
            audio_on: audio.as_ref().is_some_and(|audio| audio.enabled),
            audio_error: audio.and_then(|audio| audio.error),
            bitrate_supported: media.bitrate_supported,
            max_bitrate_kbps: media.max_bitrate_kbps,
            bitrate_limit_kbps: match media.bitrate_mode {
                BitrateMode::Auto => None,
                BitrateMode::LimitKbps(value) => Some(value),
            },
            can_change_resolution: media.can_change_resolution && !self.view_only,
            current_resolution: media
                .current_resolution
                .map(|mode| (mode.width, mode.height, mode.refresh_rate)),
            resolutions: media
                .resolutions
                .iter()
                .map(|mode| (mode.width, mode.height, mode.refresh_rate))
                .collect(),
            virtual_display_configuration: media
                .virtual_display_configuration
                .as_ref()
                .map(virtual_displays::project),
            virtual_display_pending: self.pending_virtual.is_some()
                || media.virtual_display_pending,
            virtual_display_supported: media.virtual_display_supported,
            virtual_display_driver: media.virtual_display_driver,
            virtual_display_remove_latest_only: media.virtual_display_remove_latest_only,
            can_add_virtual_display: media.can_add_virtual_display && !self.view_only,
            virtual_display_ids: media.virtual_display_ids,
            current_monitor: self.current_monitor,
            pending_monitor: self.pending_monitor,
            monitors: self
                .monitors
                .iter()
                .map(|monitor| ChromeMonitor {
                    index: monitor.index,
                    name: monitor.name.clone(),
                    width: monitor.width,
                    height: monitor.height,
                    available: monitor.available,
                })
                .collect(),
            quality: format!(
                "{} · {}×{} · 接收 {} / 解码 {} / {submission} {} FPS · 解码p95 {} ms · 排队p95 {} ms · {} · RTT {} ms · 编码目标 {} kbps · {}{decoder}",
                self.transport.as_deref().unwrap_or("—"),
                self.extent.0,
                self.extent.1,
                self.quality
                    .received_fps
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| "—".into()),
                self.quality
                    .decoded_fps
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| "—".into()),
                submitted_fps
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| "—".into()),
                self.quality
                    .decode_p95_ms
                    .map(|v| format!("{v:.1}"))
                    .unwrap_or_else(|| "—".into()),
                self.quality
                    .ui_queue_p95_ms
                    .map(|v| format!("{v:.1}"))
                    .unwrap_or_else(|| "—".into()),
                self.quality.receive_rate.as_deref().unwrap_or("—"),
                self.quality
                    .round_trip_ms
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| "—".into()),
                self.quality
                    .target_bitrate_kbps
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| "—".into()),
                self.quality.codec.as_deref().unwrap_or("—"),
            ),
            left_pressed: pointer.left_down || self.input.control_pressed(Control::Left),
            right_pressed: pointer.right_down || self.input.control_pressed(Control::Right),
            middle_pressed: pointer.middle_down || self.input.control_pressed(Control::Middle),
            moving_control: self.input.moving_control(),
            wheel_position: self.input.wheel_position(),
            right_click_armed: self.input.right_click_armed(),
        };
        self.chrome.update(cx, |chrome, cx| {
            chrome.set_model(model, cx);
        });
    }

    fn mouse_layout(&self) -> SessionLayout {
        let mut layout = self.layout;
        let canvas = layout.control_canvas();
        if let Some(mouse) = &mut layout.mouse {
            let bounds = |rect: Rect| (rect.x, rect.y, rect.width, rect.height);
            let controls = self.input.placed_controls(
                ControlRegions {
                    left: Some(bounds(mouse.left)),
                    middle: Some(bounds(mouse.middle)),
                    right: Some(bounds(mouse.right)),
                    wheel: Some(bounds(mouse.wheel)),
                    reserved: Some(bounds(layout.rail)),
                    canvas: Some(bounds(canvas)),
                },
                bounds(canvas),
            );
            for (rect, placed) in [
                (&mut mouse.left, controls.left),
                (&mut mouse.middle, controls.middle),
                (&mut mouse.right, controls.right),
                (&mut mouse.wheel, controls.wheel),
            ] {
                if let Some((x, y, _, _)) = placed {
                    rect.x = x;
                    rect.y = y;
                }
            }
        }
        layout
    }

    fn publish_pointer_chrome(&self, cx: &mut Context<Self>) {
        let pointer = self.input.snapshot();
        let changed = {
            let model = self.chrome.read(cx).model();
            model.left_pressed != (pointer.left_down || self.input.control_pressed(Control::Left))
                || model.right_pressed
                    != (pointer.right_down || self.input.control_pressed(Control::Right))
                || model.middle_pressed
                    != (pointer.middle_down || self.input.control_pressed(Control::Middle))
                || model.moving_control != self.input.moving_control()
                || model.wheel_position != self.input.wheel_position()
                || model.layout != self.mouse_layout()
                || model.right_click_armed != self.input.right_click_armed()
        };
        if changed {
            self.publish_chrome(cx);
        }
    }

    fn arm_controls_hide(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.controls_idle.take();
        let pointer = self.input.snapshot();
        if !self.rail_expanded
            || self.panel != Panel::None
            || !self.has_visible_frame()
            || self.input.active()
            || pointer.left_down
            || pointer.middle_down
            || pointer.right_down
        {
            return;
        }
        let delay = cx.background_executor().timer(Duration::from_secs(4));
        self.controls_idle = Some(cx.spawn_in(window, async move |view, cx| {
            delay.await;
            let _ = view.update_in(cx, |view, _, cx| {
                let pointer = view.input.snapshot();
                if view.panel == Panel::None
                    && !view.input.active()
                    && !pointer.left_down
                    && !pointer.middle_down
                    && !pointer.right_down
                {
                    view.rail_expanded = false;
                    view.publish_chrome(cx);
                    cx.notify();
                }
            });
        }));
    }

    fn hide_keyboard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(keyboard) = &self.keyboard {
            keyboard.update(cx, |keyboard, cx| keyboard.hide(window, cx));
        }
        window.dismiss_virtual_keyboard();
    }

    fn keyboard_page(&mut self, page: KeyboardPage, window: &mut Window, cx: &mut Context<Self>) {
        if !self.input_allowed() || self.panel != Panel::Keyboard {
            return;
        }
        self.release_input();
        self.keyboard_page = page;
        if let Some(keyboard) = &self.keyboard {
            keyboard.update(cx, |keyboard, cx| keyboard.show(page, window, cx));
        }
        cx.notify();
    }

    fn chrome_action(&mut self, action: ChromeAction, window: &mut Window, cx: &mut Context<Self>) {
        self.controls_idle.take();
        match action {
            ChromeAction::Exit => {
                self.hide_keyboard(window, cx);
                self.leave(window, cx);
                cx.emit(SessionUiEvent::BackToDevices);
                return;
            }
            ChromeAction::MoveRail(x, y) => {
                self.rail_position = Some((x, y));
            }
            ChromeAction::ToggleRail => {
                self.release_input();
                self.rail_expanded = !self.rail_expanded;
                if !self.rail_expanded {
                    self.hide_keyboard(window, cx);
                    self.panel = Panel::None;
                }
            }
            ChromeAction::RotateScreen => {
                self.hide_keyboard(window, cx);
                window.rotate_remote_session();
            }
            ChromeAction::OpenPanel(panel) => {
                if panel == Panel::Keyboard && !self.input_allowed() {
                    return;
                }
                self.release_input();
                self.rail_expanded = true;
                self.hide_keyboard(window, cx);
                self.panel = panel;
                if panel == Panel::Keyboard {
                    self.ime_height = [None; 2];
                    self.keyboard_page(KeyboardPage::Input, window, cx);
                }
            }
            ChromeAction::ClosePanel => {
                self.release_input();
                self.hide_keyboard(window, cx);
                self.panel = Panel::None;
            }
            ChromeAction::SetPointer(pointer) => {
                let mode = if pointer {
                    InputMode::Pointer
                } else {
                    InputMode::Direct
                };
                if self.input.mode() != mode {
                    self.release_input();
                    self.hide_keyboard(window, cx);
                    let output = self.input.set_mode(mode);
                    self.send_outputs(output);
                    if let Some((geometry, controls)) = self.input_geometry() {
                        let output = self.input.configure(geometry, controls);
                        self.send_outputs(output);
                    }
                    self.initialize_pointer();
                }
            }
            ChromeAction::MouseButton(control) => {
                if self.input_allowed() {
                    let output = self.input.click_control(control);
                    self.send_outputs(output);
                }
            }
            ChromeAction::MouseWheel(delta) => {
                if self.input_allowed() {
                    let output = self.input.wheel_step(delta);
                    self.send_outputs(output);
                }
            }
            ChromeAction::ToggleMouseButtons => {
                self.release_input();
                self.mouse_buttons = !self.mouse_buttons;
            }
            ChromeAction::ToggleViewOnly => {
                self.release_input();
                self.hide_keyboard(window, cx);
                self.view_only = !self.view_only;
                if self.view_only && self.panel == Panel::Keyboard {
                    self.panel = Panel::None;
                }
                if !self.view_only && !self.interactive_session {
                    if let Some(target) = self.selected.clone() {
                        self.connect(target.device_id, target.endpoint, window, cx);
                    }
                } else if !self.view_only {
                    self.initialize_pointer();
                }
            }
            ChromeAction::ToggleAudio => {
                if self.connected && self.authorized() {
                    if let Some(session) = &self.session {
                        if let Err(error) =
                            session.set_audio_enabled(!session.audio_status().enabled)
                        {
                            self.notice = error.to_string();
                        }
                    }
                }
            }
            ChromeAction::Bitrate(limit) => self.request_bitrate(limit),
            ChromeAction::Resolution(width, height, refresh_rate) => {
                self.request_resolution(
                    ResolutionMode {
                        width,
                        height,
                        refresh_rate,
                    },
                    window,
                    cx,
                );
            }
            ChromeAction::QueryVirtualDisplays => self.query_virtual_displays(),
            ChromeAction::ConfigureVirtualDisplays(configuration) => {
                self.configure_virtual_displays(configuration, window, cx);
            }
            ChromeAction::AddVirtualDisplay => {
                self.request_virtual_display(VirtualDisplayRequest::Add, window, cx);
            }
            ChromeAction::RemoveVirtualDisplay(id) => {
                self.request_virtual_display(VirtualDisplayRequest::Remove(id), window, cx);
            }
            ChromeAction::Monitor(index) => self.switch_monitor(index, window, cx),
            ChromeAction::ArmRightClick => {
                let armed = self.input.right_click_armed();
                self.release_input();
                self.hide_keyboard(window, cx);
                if !armed && self.input_allowed() && !self.input.arm_right_click() {
                    self.notice = "请先松开画面上的触点。".into();
                }
            }
        }
        self.prepare_cursor(window);
        self.publish_chrome(cx);
        self.arm_controls_hide(window, cx);
        cx.notify();
    }
}

fn stage_geometry(
    bounds: Bounds<Pixels>,
    layout: SessionLayout,
    extent: (u32, u32),
    origin: (i32, i32),
) -> (Geometry, ControlRegions) {
    let global = |rect: Rect| {
        (
            f32::from(bounds.origin.x) + rect.x - layout.stage.x,
            f32::from(bounds.origin.y) + rect.y - layout.stage.y,
            rect.width,
            rect.height,
        )
    };
    (
        Geometry {
            bounds: global(layout.video),
            extent,
            origin,
        },
        layout
            .mouse
            .map(|mouse| ControlRegions {
                left: Some(global(mouse.left)),
                right: Some(global(mouse.right)),
                middle: Some(global(mouse.middle)),
                wheel: Some(global(mouse.wheel)),
                reserved: Some(global(layout.rail)),
                canvas: Some(global(layout.control_canvas())),
            })
            .unwrap_or_default(),
    )
}

fn at(rect: Rect) -> gpui::Div {
    div()
        .absolute()
        .left(px(rect.x))
        .top(px(rect.y))
        .w(px(rect.width))
        .h(px(rect.height))
}

impl Drop for SessionView {
    fn drop(&mut self) {
        self.stop();
    }
}

pub fn visible_bounds(window: &Window) -> Bounds<Pixels> {
    Bounds::new(gpui::point(px(0.), px(0.)), window.viewport_size())
}

impl Render for SessionView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let visible = visible_bounds(window).size;
        let mut entry_ready = true;
        if let Some((started, previous)) = self.entry_pending {
            let settled = previous == visible && visible.width >= visible.height;
            if cx.reduce_motion() || settled || started.elapsed() >= Duration::from_millis(500) {
                self.entry_pending = None;
            } else {
                self.entry_pending = Some((started, visible));
                entry_ready = false;
                window.request_animation_frame();
            }
        }
        let viewport = window.viewport_size();
        let landscape = viewport.width >= viewport.height;
        let orientation = usize::from(landscape);
        let insets = window.insets();
        let ime = f32::from(insets.ime.bottom).max(0.);
        if self.panel == Panel::Keyboard && self.keyboard_page == KeyboardPage::Input && ime > 0. {
            self.ime_height[orientation] =
                Some(self.ime_height[orientation].unwrap_or(0.).max(ime));
        }
        let body_height = self.ime_height[orientation].unwrap_or_else(|| {
            (f32::from(viewport.height) * if landscape { 0.45 } else { 0.34 }).clamp(120., 420.)
        });
        let key_height = crate::remote_keyboard::computer::key_height(body_height, landscape);
        let input_notice = self
            .keyboard
            .as_ref()
            .is_some_and(|keyboard| keyboard.read(cx).input_notice().is_some());
        let input_height = if input_notice { key_height } else { 0. };
        #[cfg(target_os = "ios")]
        let input_height = input_height + crate::remote_keyboard::INPUT_BAR_HEIGHT;
        let keyboard_height = key_height
            + if self.keyboard_page == KeyboardPage::Input {
                input_height
            } else {
                (body_height - ime).max(0.)
            };
        let mut layout = session_layout::layout(
            visible.width.into(),
            visible.height.into(),
            self.rail_expanded,
            self.panel,
            self.input.mode() == InputMode::Pointer && self.mouse_buttons && self.input_allowed(),
            keyboard_height,
        );
        #[cfg(target_os = "ios")]
        layout.overlay_controls(
            visible.height.into(),
            (
                insets.safe_area.left.into(),
                insets.safe_area.right.into(),
                insets.safe_area.bottom.into(),
            ),
            ime,
        );
        if self.panel == Panel::Keyboard {
            #[cfg(not(target_os = "ios"))]
            session_layout::keyboard_overlay(&mut layout, visible.height.into(), ime);
            let body = layout
                .keyboard
                .map_or(0., |bounds| (bounds.height - key_height).max(0.));
            if let Some(keyboard) = &self.keyboard {
                keyboard.update(cx, |keyboard, cx| {
                    keyboard.set_body_size(
                        body,
                        layout.keyboard.map_or(0., |bounds| bounds.width),
                        cx,
                    )
                });
            }
            if let Some((_, y)) = self.input.snapshot().position {
                session_layout::pan_for_keyboard(
                    &mut layout,
                    self.extent,
                    y - self.origin.1,
                    &mut self.keyboard_pan_y,
                );
            }
        } else {
            self.keyboard_pan_y = 0.;
        }
        if !self.rail_expanded {
            session_layout::place_rail(
                &mut layout,
                self.rail_position,
                visible.width.into(),
                visible.height.into(),
            );
        }
        if self.layout != layout {
            self.layout = layout;
            self.publish_chrome(cx);
        }
        #[cfg(target_os = "android")]
        let direct_video = self.place_video_layer(layout, window);
        #[cfg(not(target_os = "android"))]
        let direct_video = false;
        let owner = cx.entity_id();
        let generation = self.generation;
        let extent = self.extent;
        let origin = self.origin;
        let enabled = self.input_allowed();
        let viewport_bounds = self.viewport_bounds.clone();
        let cursor = self.prepared_cursor.clone();
        let touch = cx.listener(
            move |view, event: &(TouchEvent, Geometry, ControlRegions), window, cx| {
                view.touch_event(&event.0, event.1, event.2, generation, window, cx);
            },
        );
        let mut video = at(layout.video).overflow_hidden();
        if !direct_video && self.connected && extent.0 > 0 && extent.1 > 0 {
            video = video.children(
                self.presentation
                    .image()
                    .map(|image| remote_image(image.clone())),
            );
            #[cfg(target_os = "ios")]
            if let Some(surface) = self.presentation.surface() {
                video = video.child(gpui::surface(surface.clone()).size_full());
            }
        }
        let mut root = div()
            .relative()
            .w(visible.width)
            .h(visible.height)
            .overflow_hidden()
            .track_focus(&self.focus)
            .bg(gpui::rgba(if direct_video {
                0x00000000
            } else {
                0x000000ff
            }))
            .child(video)
            .child(
                canvas(
                    |bounds, _, _| bounds,
                    move |_, bounds, window, _| {
                        cursor.paint(bounds, extent, origin, window);
                    },
                )
                .absolute()
                .left(px(layout.video.x))
                .top(px(layout.video.y))
                .w(px(layout.video.width))
                .h(px(layout.video.height)),
            )
            .child(
                canvas(
                    move |bounds, window, _| {
                        viewport_bounds.set(bounds);
                        (
                            bounds,
                            enabled.then(|| window.insert_hitbox(bounds, HitboxBehavior::Normal)),
                        )
                    },
                    move |_, (bounds, hitbox), window, _| {
                        let (geometry, controls) = stage_geometry(bounds, layout, extent, origin);
                        if let Some(hitbox) = hitbox {
                            window.on_touch_event(owner, &hitbox, move |event, window, cx| {
                                touch(&(event.clone(), geometry, controls), window, cx);
                            });
                        }
                    },
                )
                .absolute()
                .left(px(layout.stage.x))
                .top(px(layout.stage.y))
                .w(px(layout.control_canvas().width))
                .h(px(layout.control_canvas().height)),
            );
        if let Some(keyboard_bounds) = layout.keyboard {
            let mut header = div()
                .h(px(key_height))
                .flex_shrink_0()
                .flex()
                .items_center()
                .bg(rgb(0x292a30))
                .px_1();
            for (id, label, page) in [
                ("session-keyboard-input", "输入法", KeyboardPage::Input),
                (
                    "session-keyboard-shortcuts",
                    "快捷键",
                    KeyboardPage::Shortcuts,
                ),
                ("session-keyboard-keys", "电脑键盘", KeyboardPage::Keys),
            ] {
                header = header.child(
                    div()
                        .id(id)
                        .h(px(key_height))
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .relative()
                        .text_color(rgb(if self.keyboard_page == page {
                            0x4d88fa
                        } else {
                            0xe7e7eb
                        }))
                        .when(self.keyboard_page == page, |tab| {
                            tab.child(
                                div()
                                    .absolute()
                                    .bottom_0()
                                    .left_0()
                                    .w_full()
                                    .h(px(2.))
                                    .bg(rgb(0x4d88fa)),
                            )
                        })
                        .text_size(px(13.))
                        .child(label)
                        .on_click(cx.listener(move |view, _, window, cx| {
                            view.keyboard_page(page, window, cx)
                        })),
                );
            }
            header = header.child(
                div()
                    .id("session-keyboard-close")
                    .size(px(key_height))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(10.))
                    .text_color(rgb(0xe7e7eb))
                    .text_size(px(24.))
                    .child("×")
                    .on_click(cx.listener(|view, _, window, cx| {
                        view.chrome_action(ChromeAction::ClosePanel, window, cx);
                    })),
            );
            root = root.child(
                at(keyboard_bounds)
                    .occlude()
                    .bg(rgb(0x111214))
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .child(header)
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .children(self.keyboard.clone()),
                    ),
            );
        }
        root = root.child(
            self.chrome.clone().cached(
                StyleRefinement::default()
                    .absolute()
                    .left_0()
                    .top_0()
                    .w(visible.width)
                    .h(visible.height),
            ),
        );
        if self.selected.is_some() && !cx.reduce_motion() {
            let curtain = div()
                .absolute()
                .top_0()
                .left_0()
                .w(visible.width)
                .h(visible.height)
                .bg(rgb(0x000000))
                .occlude();
            if entry_ready {
                let width = f32::from(visible.width);
                root = root.child(curtain.with_animation(
                    ("session-entry-curtain", self.generation),
                    Animation::new(Duration::from_millis(180)).with_easing(gpui::ease_out_quint()),
                    move |curtain, progress| {
                        curtain
                            .left(px(width * progress))
                            .w(px(width * (1. - progress)))
                    },
                ));
            } else {
                root = root.child(curtain);
            }
        }
        root
    }
}
