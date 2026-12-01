use super::*;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum BitrateMode {
    #[default]
    Auto,
    LimitKbps(u32),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ResolutionMode {
    pub width: i32,
    pub height: i32,
    pub refresh_rate: u32,
}

impl ResolutionMode {
    fn from_wire(value: &Resolution) -> Option<Self> {
        (value.width > 0 && value.height > 0).then_some(Self {
            width: value.width,
            height: value.height,
            refresh_rate: value.refresh_rate,
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VirtualDisplayRequest {
    Add,
    Remove(u32),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct MediaControls {
    pub bitrate_supported: bool,
    pub max_bitrate_kbps: u32,
    pub bitrate_mode: BitrateMode,
    pub can_change_resolution: bool,
    pub current_resolution: Option<ResolutionMode>,
    pub resolutions: Vec<ResolutionMode>,
    pub virtual_display_supported: bool,
    pub virtual_display_driver: String,
    pub can_add_virtual_display: bool,
    pub virtual_display_count: Option<u32>,
    pub virtual_display_pending: bool,
    pub virtual_display_remove_latest_only: bool,
    /// Amyuni exposes only the latest count token, never a physical monitor index.
    pub virtual_display_ids: Vec<u32>,
    pub virtual_display_configuration: Option<VirtualDisplayState>,
}

#[derive(Default)]
pub(super) struct Controls {
    pub(super) state: MediaControls,
    idd_impl: String,
    installed: bool,
    display_controls_supported: bool,
    windows: bool,
    retina: bool,
    display_scales: Vec<f64>,
    current_refresh_rate: u32,
    pending_virtual: Option<(String, Vec<u32>)>,
}

impl Controls {
    pub(super) fn peer(&mut self, peer: &PeerInfo) {
        self.state.bitrate_supported = peer.features.as_ref().is_some_and(|v| v.bitrate_limit);
        self.state.max_bitrate_kbps = peer.features.as_ref().map_or(0, |features| {
            if !features.bitrate_limit {
                0
            } else if features.max_bitrate_kbps == 0 {
                100_000
            } else {
                features.max_bitrate_kbps.min(1_000_000)
            }
        });
        self.display_controls_supported =
            peer.features.as_ref().is_some_and(|v| v.display_controls);
        self.windows = peer.platform == "Windows";
        self.retina = peer.platform == "Mac OS";
        self.resolutions(&peer.resolutions);
    }

    pub(super) fn resolutions(&mut self, resolutions: &SupportedResolutions) {
        self.state.resolutions = resolutions
            .resolutions
            .iter()
            .filter_map(ResolutionMode::from_wire)
            .collect();
        self.state
            .resolutions
            .sort_by_key(|v| (v.width, v.height, v.refresh_rate));
        self.state.resolutions.dedup();
        self.current_refresh_rate = resolutions
            .current_resolution
            .as_ref()
            .map_or(0, |mode| mode.refresh_rate);
    }

    pub(super) fn displays(&mut self, displays: &[DisplayInfo], current: usize) {
        self.display_scales = displays
            .iter()
            .map(|display| {
                if self.retina && display.scale.is_finite() && display.scale >= 1.0 {
                    display.scale
                } else {
                    1.0
                }
            })
            .collect();
        if let Some(display) = displays.get(current) {
            self.display(display.width, display.height, current);
        }
    }

    pub(super) fn display(&mut self, width: i32, height: i32, index: usize) {
        let scale = self.display_scales.get(index).copied().unwrap_or(1.0);
        self.state.current_resolution = ResolutionMode::from_wire(&Resolution {
            width: (width as f64 / scale).round() as i32,
            height: (height as f64 / scale).round() as i32,
            refresh_rate: self.current_refresh_rate,
            ..Default::default()
        });
    }

    pub(super) fn additions(&mut self, text: &str) -> ResultType<()> {
        self.state.virtual_display_count = None;
        self.state.can_add_virtual_display = false;
        if text.is_empty() {
            return Ok(());
        }
        let value: serde_json::Value = serde_json::from_str(text)?;
        let object = value
            .as_object()
            .ok_or_else(|| hbb_common::anyhow::anyhow!("Invalid remote display capabilities"))?;
        if let Some(installed) = object.get("is_installed") {
            self.installed = installed.as_bool().ok_or_else(|| {
                hbb_common::anyhow::anyhow!("Invalid remote installation capability")
            })?;
        }
        if let Some(state) = object.get("virtual_display_configuration") {
            let state: VirtualDisplayState = serde_json::from_value(state.clone())?;
            if state.protocol_version != 1 { bail!("Unsupported virtual display configuration version"); }
            self.state.virtual_display_configuration = Some(state);
        }
        let implementation = match object.get("idd_impl") {
            Some(implementation) => implementation.as_str().ok_or_else(|| {
                hbb_common::anyhow::anyhow!("Invalid remote display implementation")
            })?,
            None => "",
        };
        let supported = self.windows && self.installed && self.display_controls_supported;
        let (ids, count, can_add) = match implementation {
            "mtt_vdd" if supported => {
                let count = object
                    .get("virtual_display_count")
                    .and_then(|value| value.as_u64())
                    .filter(|value| *value <= i32::MAX as u64)
                    .ok_or_else(|| {
                        hbb_common::anyhow::anyhow!("Invalid remote virtual display count")
                    })? as u32;
                let maximum = match object.get("virtual_display_max_count") {
                    None | Some(serde_json::Value::Null) => None,
                    Some(value) => Some(
                        value
                            .as_u64()
                            .filter(|value| *value > 0 && *value <= i32::MAX as u64)
                            .ok_or_else(|| {
                                hbb_common::anyhow::anyhow!(
                                    "Invalid remote virtual display maximum"
                                )
                            })? as u32,
                    ),
                };
                (
                    (count > 0).then_some(count).into_iter().collect(),
                    Some(count),
                    count < maximum.unwrap_or(8).min(8),
                )
            }
            "amyuni_idd" if supported => {
                let count = object
                    .get("amyuni_virtual_displays")
                    .map(|v| {
                        v.as_u64().filter(|n| *n <= 4).ok_or_else(|| {
                            hbb_common::anyhow::anyhow!("Invalid remote virtual display count")
                        })
                    })
                    .transpose()?
                    .unwrap_or(0) as u32;
                (
                    (count > 0).then_some(count).into_iter().collect(),
                    Some(count),
                    count < 4,
                )
            }
            "rustdesk_idd" if supported => {
                let mut parsed_ids = Vec::new();
                if let Some(ids) = object.get("rustdesk_virtual_displays") {
                    let ids = ids.as_array().ok_or_else(|| {
                        hbb_common::anyhow::anyhow!("Invalid remote virtual displays")
                    })?;
                    for id in ids {
                        let id = id
                            .as_u64()
                            .filter(|id| (1..5).contains(id))
                            .ok_or_else(|| {
                                hbb_common::anyhow::anyhow!("Invalid remote virtual display index")
                            })?;
                        parsed_ids.push(id as u32);
                    }
                    parsed_ids.sort_unstable();
                    parsed_ids.dedup();
                }
                let count = parsed_ids.len() as u32;
                (parsed_ids, Some(count), count < 4)
            }
            _ => (Vec::new(), None, false),
        };
        self.idd_impl = implementation.into();
        self.state.virtual_display_driver.clone_from(&self.idd_impl);
        self.state.virtual_display_ids = ids;
        self.state.virtual_display_count = count;
        self.state.virtual_display_supported = count.is_some();
        self.state.virtual_display_remove_latest_only =
            matches!(implementation, "amyuni_idd" | "mtt_vdd");
        self.state.can_add_virtual_display = can_add;
        if count.is_some()
            && self.pending_virtual.as_ref().is_some_and(|(driver, ids)| {
                driver == implementation && *ids == self.state.virtual_display_ids
            })
        {
            self.pending_virtual = None;
        }
        Ok(())
    }

    fn next_virtual_id(&self) -> Option<u32> {
        match self.idd_impl.as_str() {
            "amyuni_idd" | "mtt_vdd" => self.state.can_add_virtual_display.then_some(0),
            "rustdesk_idd" => (1..5).find(|id| !self.state.virtual_display_ids.contains(id)),
            _ => None,
        }
    }
}

impl Handler {
    pub(super) fn cancel_resolution_request(&self) -> bool {
        let mut monitors = self.0.monitors.write().unwrap();
        if monitors.pending == Some(monitors.current) {
            monitors.pending = None;
            true
        } else {
            false
        }
    }

    pub(super) fn publish_media_controls(&self) {
        self.event(SessionEvent::MediaControls(self.media_controls()));
    }

    pub(super) fn media_controls(&self) -> MediaControls {
        let mailbox = &self.0;
        let connected =
            mailbox.connected.load(Ordering::Acquire) && !mailbox.closed.load(Ordering::Acquire);
        let pending = mailbox.monitors.read().unwrap().pending.is_some();
        let keyboard = mailbox.keyboard.load(Ordering::Acquire);
        let controls = mailbox.controls.read().unwrap();
        let display_controls_supported = controls.display_controls_supported;
        let mut state = controls.state.clone();
        state.bitrate_supported &= connected;
        state.can_change_resolution = display_controls_supported
            && connected
            && keyboard
            && !pending
            && !state.resolutions.is_empty()
            && state.current_resolution.is_some();
        state.virtual_display_supported &= connected && keyboard && !pending;
        state.virtual_display_pending = controls.pending_virtual.is_some();
        state.can_add_virtual_display &=
            state.virtual_display_supported && !state.virtual_display_pending;
        state
    }
}

impl SessionHandle {
    pub fn media_controls(&self) -> MediaControls {
        self.session.ui_handler.media_controls()
    }

    pub fn set_bitrate_mode(&self, mode: BitrateMode) -> ResultType<()> {
        let value = match mode {
            BitrateMode::Auto => 0,
            BitrateMode::LimitKbps(value) => {
                base::session_protocol::validate_bitrate_limit(value)?;
                value
            }
        };
        let controls = self.media_controls();
        if !controls.bitrate_supported {
            bail!("The remote host does not support bitrate limits");
        }
        if value > controls.max_bitrate_kbps {
            bail!(
                "The host supports at most {} kbps; upgrade it for higher limits",
                controls.max_bitrate_kbps
            );
        }
        let mut option = OptionMessage::new();
        option.bitrate_limit_kbps = Some(value);
        let mut misc = Misc::new();
        misc.set_option(option);
        self.send_media_request(misc)
    }

    pub fn set_resolution(&self, mode: ResolutionMode) -> ResultType<()> {
        let mailbox = &self.session.ui_handler.0;
        let state = self.media_controls();
        if !state.can_change_resolution {
            bail!("Display controls are unavailable or input is disabled");
        }
        if state.current_resolution == Some(mode) {
            let index = mailbox.monitors.read().unwrap().current;
            self.session.refresh_video(index as i32);
            self.session.ui_handler.publish_media_controls();
            return Ok(());
        }
        if !state.resolutions.contains(&mode) {
            bail!("The requested display resolution is unavailable");
        }
        let mut monitors = mailbox.monitors.write().unwrap();
        if monitors.pending.is_some() {
            bail!("Display switch is pending");
        }
        let index = monitors.current;
        let mut misc = Misc::new();
        let resolution = Resolution {
            width: mode.width,
            height: mode.height,
            refresh_rate: mode.refresh_rate,
            ..Default::default()
        };
        if crate::common::is_support_multi_ui_session_num(self.session.lc.read().unwrap().version) {
            misc.set_change_display_resolution(DisplayResolution {
                display: index as i32,
                resolution: Some(resolution).into(),
                ..Default::default()
            });
        } else {
            misc.set_change_resolution(resolution);
        }
        self.send_media_request(misc)?;
        monitors.pending = Some(index);
        mailbox.clear_frames();
        drop(monitors);
        self.session.refresh_video(index as i32);
        Ok(())
    }

    pub fn request_virtual_display(&self, request: VirtualDisplayRequest) -> ResultType<()> {
        let state = self.media_controls();
        if !state.virtual_display_supported {
            bail!("Virtual displays are unavailable or input is disabled");
        }
        let mut controls = self.session.ui_handler.0.controls.write().unwrap();
        if controls.pending_virtual.is_some() {
            bail!("A virtual display request is unconfirmed; reconnect before retrying");
        }
        let (index, on) = match request {
            VirtualDisplayRequest::Add => {
                if !state.can_add_virtual_display || !controls.state.can_add_virtual_display {
                    bail!("No additional virtual display is available");
                }
                let index = controls.next_virtual_id().ok_or_else(|| {
                    hbb_common::anyhow::anyhow!("No virtual display slot is available")
                })?;
                (index, true)
            }
            VirtualDisplayRequest::Remove(index) => {
                if !controls.state.virtual_display_ids.contains(&index) {
                    bail!("The virtual display is no longer available");
                }
                (index, false)
            }
        };
        let mut misc = Misc::new();
        misc.set_toggle_virtual_display(ToggleVirtualDisplay {
            display: index as i32,
            on,
            ..Default::default()
        });
        let mut expected = controls.state.virtual_display_ids.clone();
        if controls.state.virtual_display_remove_latest_only {
            let count = if on {
                controls.state.virtual_display_count.ok_or_else(|| {
                    hbb_common::anyhow::anyhow!("Virtual display count is unknown")
                })? + 1
            } else {
                index - 1
            };
            expected.clear();
            if count > 0 {
                expected.push(count);
            }
        } else if on {
            expected.push(index);
            expected.sort_unstable();
        } else {
            expected.retain(|id| *id != index);
        }
        self.send_media_request(misc)?;
        // Legacy replies have no request ID. Only the expected inventory confirms
        // this operation; an error or elapsed time cannot rule out a late apply.
        controls.pending_virtual = Some((controls.idd_impl.clone(), expected));
        drop(controls);
        self.session.ui_handler.publish_media_controls();
        Ok(())
    }

    pub(super) fn send_media_request(&self, misc: Misc) -> ResultType<()> {
        let mailbox = &self.session.ui_handler.0;
        if !mailbox.connected.load(Ordering::Acquire) || mailbox.closed.load(Ordering::Acquire) {
            bail!("Session is not connected");
        }
        let mut message = Message::new();
        message.set_misc(misc);
        self.session
            .sender
            .read()
            .unwrap()
            .as_ref()
            .ok_or_else(|| hbb_common::anyhow::anyhow!("Session is disconnected"))?
            .send(Data::Message(message))
            .map_err(|_| hbb_common::anyhow::anyhow!("Session is disconnected"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_virtual_display_inventory_distinguishes_unknown_from_zero() {
        let handle = SessionHandle {
            session: Session::default(),
        };
        let handler = &handle.session.ui_handler;
        handler.set_peer_info(&PeerInfo {
            platform: "Windows".into(),
            features: Some(Features {
                display_controls: true,
                ..Default::default()
            })
            .into(),
            ..Default::default()
        });
        for count in [0, 7, 8, 12] {
            handler.set_platform_additions(&format!(
                r#"{{"is_installed":true,"idd_impl":"mtt_vdd","virtual_display_count":{count}}}"#
            ));
            let state = handle.media_controls();
            assert_eq!(state.virtual_display_count, Some(count));
            assert_eq!(state.can_add_virtual_display, count < 8);
            assert_eq!(
                state.virtual_display_ids.last().copied(),
                (count > 0).then_some(count)
            );
        }
        for invalid in [
            "{",
            r#"{"idd_impl":"mtt_vdd"}"#,
            r#"{"idd_impl":"mtt_vdd","virtual_display_count":-1}"#,
            r#"{"idd_impl":"mtt_vdd","virtual_display_count":0,"virtual_display_max_count":0}"#,
            "",
        ] {
            handler.set_platform_additions(invalid);
            let state = handle.media_controls();
            assert_eq!(state.virtual_display_count, None);
            assert!(!state.can_add_virtual_display);
            assert_eq!(state.virtual_display_ids, vec![12]);
        }
        // Older hosts omit these inventories when no virtual displays exist.
        for driver in ["amyuni_idd", "rustdesk_idd"] {
            handler.set_platform_additions(&format!(r#"{{"idd_impl":"{driver}"}}"#));
            let state = handle.media_controls();
            assert_eq!(state.virtual_display_count, Some(0));
            assert!(state.can_add_virtual_display);
        }
    }

    #[test]
    fn legacy_virtual_display_requests_wait_for_confirmed_inventory() {
        let handle = SessionHandle {
            session: Session::default(),
        };
        let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel();
        *handle.session.sender.write().unwrap() = Some(sender);
        let handler = &handle.session.ui_handler;
        handler.set_peer_info(&PeerInfo {
            platform: "Windows".into(),
            features: Some(Features {
                display_controls: true,
                ..Default::default()
            })
            .into(),
            platform_additions:
                r#"{"is_installed":true,"idd_impl":"mtt_vdd","virtual_display_count":7}"#.into(),
            ..Default::default()
        });
        let update_count = |count| {
            handler.set_platform_additions(&format!(
                r#"{{"idd_impl":"mtt_vdd","virtual_display_count":{count}}}"#
            ))
        };
        handle
            .request_virtual_display(VirtualDisplayRequest::Add)
            .unwrap();
        assert!(handle
            .request_virtual_display(VirtualDisplayRequest::Add)
            .is_err());
        assert!(handle
            .request_virtual_display(VirtualDisplayRequest::Remove(7))
            .is_err());
        let Data::Message(message) = receiver.try_recv().unwrap() else {
            panic!("expected add")
        };
        assert!(message.misc().toggle_virtual_display().on);
        assert_eq!(message.misc().toggle_virtual_display().display, 0);
        assert!(receiver.try_recv().is_err());
        update_count(7);
        handler.media_options(&OptionMessage::default());
        handler.msgbox(
            "media-control-error",
            "Virtual display",
            "unconfirmed failure",
            "",
            false,
        );
        handler.set_platform_additions(
            r#"{"idd_impl":"mtt_vdd","virtual_display_count":8,"virtual_display_max_count":0}"#,
        );
        assert!(handle.media_controls().virtual_display_pending);
        assert!(!handle.media_controls().can_add_virtual_display);
        update_count(8);
        assert!(!handle.media_controls().virtual_display_pending);
        assert!(handle
            .request_virtual_display(VirtualDisplayRequest::Add)
            .is_err());
        handle
            .request_virtual_display(VirtualDisplayRequest::Remove(8))
            .unwrap();
        update_count(8);
        assert!(handle.media_controls().virtual_display_pending);
        update_count(7);
        assert!(!handle.media_controls().virtual_display_pending);
        assert!(handle.media_controls().can_add_virtual_display);
        update_count(12);
        assert!(handle
            .request_virtual_display(VirtualDisplayRequest::Add)
            .is_err());
        handle
            .request_virtual_display(VirtualDisplayRequest::Remove(12))
            .unwrap();
        update_count(11);
        assert!(!handle.media_controls().virtual_display_pending);
        for (initial, added, removed, index) in [
            (
                r#"{"idd_impl":"amyuni_idd","amyuni_virtual_displays":2}"#,
                r#"{"idd_impl":"amyuni_idd","amyuni_virtual_displays":3}"#,
                r#"{"idd_impl":"amyuni_idd","amyuni_virtual_displays":2}"#,
                3,
            ),
            (
                r#"{"idd_impl":"rustdesk_idd","rustdesk_virtual_displays":[1,3]}"#,
                r#"{"idd_impl":"rustdesk_idd","rustdesk_virtual_displays":[1,2,3]}"#,
                r#"{"idd_impl":"rustdesk_idd","rustdesk_virtual_displays":[1,3]}"#,
                2,
            ),
        ] {
            handler.set_platform_additions(initial);
            handle
                .request_virtual_display(VirtualDisplayRequest::Add)
                .unwrap();
            assert!(handle
                .request_virtual_display(VirtualDisplayRequest::Add)
                .is_err());
            handler.set_platform_additions(initial);
            assert!(handle.media_controls().virtual_display_pending);
            handler.set_platform_additions(added);
            assert!(!handle.media_controls().virtual_display_pending);
            handle
                .request_virtual_display(VirtualDisplayRequest::Remove(index))
                .unwrap();
            handler.set_platform_additions(removed);
            assert!(!handle.media_controls().virtual_display_pending);
        }
        update_count(7);
        drop(receiver);
        assert!(handle
            .request_virtual_display(VirtualDisplayRequest::Add)
            .is_err());
        assert!(!handle.media_controls().virtual_display_pending);
    }

    #[test]
    fn same_screen_switch_confirms_hz_without_geometry_change() {
        let handle = SessionHandle {
            session: Session {
                ui_handler: Handler(Arc::new(Mailbox {
                    frame: ArrayQueue::new(2),
                    ..Default::default()
                })),
                ..Default::default()
            },
        };
        let (sender, _receiver) = tokio::sync::mpsc::unbounded_channel();
        *handle.session.sender.write().unwrap() = Some(sender);
        let handler = &handle.session.ui_handler;
        let resolution = |refresh_rate| Resolution {
            width: 2,
            height: 1,
            refresh_rate,
            ..Default::default()
        };
        let mut modes = SupportedResolutions {
            resolutions: vec![resolution(165), resolution(60), resolution(120)],
            current_resolution: Some(resolution(60)).into(),
            ..Default::default()
        };
        let peer = PeerInfo {
            platform: "Windows".into(),
            current_display: 1,
            features: Some(Features {
                display_controls: true,
                ..Default::default()
            })
            .into(),
            displays: [1, 2]
                .into_iter()
                .map(|width| DisplayInfo {
                    width,
                    height: 1,
                    online: true,
                    ..Default::default()
                })
                .collect(),
            resolutions: Some(modes.clone()).into(),
            ..Default::default()
        };
        handler.set_peer_info(&peer);
        let expected = ResolutionMode::from_wire(&resolution(60));
        let mut controls = handle
            .drain_events()
            .into_iter()
            .filter_map(|event| match event {
                SessionEvent::MediaControls(controls) => Some(controls),
                _ => None,
            });
        assert_eq!(controls.next().unwrap().current_resolution, expected);
        assert!(controls.all(|state| state.current_resolution == expected));
        let mut image = scrap::ImageRgb {
            raw: vec![42; 8],
            w: 2,
            h: 1,
            fmt: scrap::ImageFormat::ARGB,
            align: 1,
        };
        handler.on_rgba(1, &mut image);
        handler.on_rgba(1, &mut image);
        let requested = ResolutionMode {
            width: 2,
            height: 1,
            refresh_rate: 120,
        };
        handle.set_resolution(requested).unwrap();
        assert!(!handle.media_controls().can_change_resolution);
        // Partial PeerInfo topology updates cannot confirm a Hz-only change.
        handler.set_displays(&peer.displays);
        assert_eq!(
            handle
                .media_controls()
                .current_resolution
                .unwrap()
                .refresh_rate,
            60
        );
        modes.current_resolution = Some(resolution(120)).into();
        handler.switch_display(&SwitchDisplay {
            display: 1,
            width: 2,
            height: 1,
            resolutions: Some(modes).into(),
            ..Default::default()
        });
        let actual = handle.media_controls();
        assert_eq!(actual.current_resolution, Some(requested));
        assert!(actual.can_change_resolution);
        assert!(handle.take_frame(1).is_none());
    }

    #[test]
    fn media_controls_require_capabilities_and_confirm_remote_changes() {
        let handle = SessionHandle {
            session: Session::default(),
        };
        let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel();
        *handle.session.sender.write().unwrap() = Some(sender);
        let handler = &handle.session.ui_handler;
        assert!(handle
            .set_bitrate_mode(BitrateMode::LimitKbps(1_000_000))
            .is_err());
        let mode = ResolutionMode {
            width: 1280,
            height: 720,
            refresh_rate: 120,
        };
        let mut peer = PeerInfo {
            platform: "Windows".into(),
            features: Some(Features {
                bitrate_limit: true,
                max_bitrate_kbps: 1_000_000,
                display_controls: true,
                ..Default::default()
            })
            .into(),
            platform_additions:
                r#"{"is_installed":true,"idd_impl":"amyuni_idd","amyuni_virtual_displays":2}"#
                    .into(),
            resolutions: Some(SupportedResolutions {
                resolutions: vec![
                    Resolution {
                        width: mode.width,
                        height: mode.height,
                        refresh_rate: 60,
                        ..Default::default()
                    },
                    Resolution {
                        width: mode.width,
                        height: mode.height,
                        refresh_rate: mode.refresh_rate,
                        ..Default::default()
                    },
                ],
                current_resolution: Some(Resolution {
                    width: 1920,
                    height: 1080,
                    refresh_rate: 60,
                    ..Default::default()
                })
                .into(),
                ..Default::default()
            })
            .into(),
            ..Default::default()
        };
        peer.displays.push(DisplayInfo {
            width: 1920,
            height: 1080,
            online: true,
            ..Default::default()
        });
        handler.set_peer_info(&peer);
        assert_eq!(handle.media_controls().resolutions.len(), 2);
        assert_eq!(
            handle
                .media_controls()
                .current_resolution
                .unwrap()
                .refresh_rate,
            60
        );
        assert_eq!(handle.media_controls().virtual_display_ids, vec![2]);
        assert!(handle.media_controls().virtual_display_remove_latest_only);
        assert!(handle.set_bitrate_mode(BitrateMode::LimitKbps(0)).is_err());
        assert!(handle
            .set_bitrate_mode(BitrateMode::LimitKbps(1_000_001))
            .is_err());
        handle
            .set_bitrate_mode(BitrateMode::LimitKbps(1_000_000))
            .unwrap();
        let Data::Message(message) = receiver.try_recv().unwrap() else {
            panic!("expected command")
        };
        assert_eq!(message.misc().option().bitrate_limit_kbps, Some(1_000_000));
        assert_eq!(handle.media_controls().bitrate_mode, BitrateMode::Auto);
        handler.media_options(&OptionMessage {
            bitrate_limit_kbps: Some(1_000_000),
            ..Default::default()
        });
        assert_eq!(
            handle.media_controls().bitrate_mode,
            BitrateMode::LimitKbps(1_000_000)
        );
        handle
            .set_resolution(handle.media_controls().current_resolution.unwrap())
            .unwrap();
        assert!(handle.media_controls().can_change_resolution);
        let Data::Message(refresh) = receiver.try_recv().unwrap() else {
            panic!("expected no-op refresh")
        };
        assert!(refresh.misc().refresh_video());
        assert!(receiver.try_recv().is_err());
        handle.session.lc.write().unwrap().version = hbb_common::get_version_number("1.2.4");
        assert!(handle
            .set_resolution(ResolutionMode {
                width: 1,
                height: 1,
                refresh_rate: 0
            })
            .is_err());
        handle.set_resolution(mode).unwrap();
        let Data::Message(resolution) = receiver.try_recv().unwrap() else {
            panic!("expected resolution request")
        };
        let change = resolution.misc().change_display_resolution();
        assert_eq!(change.display, 0);
        assert_eq!(change.resolution.width, mode.width);
        assert_eq!(change.resolution.height, mode.height);
        assert_eq!(change.resolution.refresh_rate, 120);
        let Data::Message(refresh) = receiver.try_recv().unwrap() else {
            panic!("expected refresh after resolution request")
        };
        assert!(matches!(
            refresh.misc().union,
            Some(misc::Union::RefreshVideoDisplay(0))
        ));
        assert!(receiver.try_recv().is_err());
        assert!(!handle.media_controls().can_change_resolution);
        handler.set_permission("keyboard", false);
        assert!(handle
            .request_virtual_display(VirtualDisplayRequest::Remove(2))
            .is_err());
        assert!(handle.set_resolution(mode).is_err());
        // Viewing clients may still constrain their stream bitrate.
        handle.set_bitrate_mode(BitrateMode::Auto).unwrap();
        handler.set_permission("keyboard", true);
        handler.msgbox(
            "media-control-error",
            "Display",
            "OS rejected mode",
            "",
            false,
        );
        assert!(handle.media_controls().can_change_resolution);
        assert!(handle
            .request_virtual_display(VirtualDisplayRequest::Remove(1))
            .is_err());
        handle
            .request_virtual_display(VirtualDisplayRequest::Remove(2))
            .unwrap();
        peer.platform_additions = r#"{"is_installed":true,"idd_impl":"mtt_vdd","virtual_display_count":8,"virtual_display_max_count":null}"#.into();
        handler.set_peer_info(&peer);
        assert_eq!(handle.media_controls().virtual_display_ids, vec![8]);
        assert_eq!(handle.media_controls().virtual_display_driver, "mtt_vdd");
        assert!(handle.media_controls().virtual_display_remove_latest_only);
        assert!(!handle.media_controls().can_add_virtual_display);
        peer.platform = "Mac OS".into();
        peer.resolutions.as_mut().unwrap().current_resolution = None.into();
        peer.displays[0].width = 3840;
        peer.displays[0].height = 2160;
        peer.displays[0].scale = 2.0;
        handler.set_peer_info(&peer);
        assert_eq!(
            handle.media_controls().current_resolution,
            Some(ResolutionMode {
                width: 1920,
                height: 1080,
                refresh_rate: 0
            })
        );
    }
}
