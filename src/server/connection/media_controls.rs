use super::*;

impl Connection {
    fn media_authority_valid(&self, input: bool) -> bool {
        if !self.authorized
            || self.authed_conn_type() != Some(AuthConnType::Remote)
            || input && !self.peer_keyboard_enabled()
        {
            return false;
        }
        #[cfg(feature = "managed")]
        if !self.session_authority_valid() {
            return false;
        }
        true
    }

    async fn media_control_error(&mut self, title: &str, text: String) {
        let mut message = Message::new();
        message.set_message_box(MessageBox {
            msgtype: "media-control-error".into(),
            title: title.into(),
            text,
            ..Default::default()
        });
        self.send(message).await;
    }

    pub(super) async fn update_bitrate_limit(&mut self, value: u32) {
        if !self.media_authority_valid(false) {
            self.media_control_error(
                "Video bitrate",
                "The session is no longer authorized".into(),
            )
            .await;
            return;
        }
        if value != 0 {
            if let Err(error) = base::session_protocol::validate_bitrate_limit(value) {
                self.media_control_error("Video bitrate", error.to_string())
                    .await;
                return;
            }
        }
        #[cfg(feature = "udp-media")]
        if let Err(error) = self.stream.set_media_bitrate_limit(value) {
            self.media_control_error("Video bitrate", error.to_string())
                .await;
            return;
        }
        video_service::VIDEO_QOS
            .lock()
            .unwrap()
            .user_bitrate_limit(self.inner.id(), (value != 0).then_some(value));
        let mut misc = Misc::new();
        misc.set_option(OptionMessage {
            bitrate_limit_kbps: Some(value),
            ..Default::default()
        });
        let mut response = Message::new();
        response.set_misc(misc);
        self.send(response).await;
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    pub(super) async fn request_resolution(&mut self, display: Option<usize>, mode: Resolution) {
        if !self.media_authority_valid(true) {
            self.media_control_error(
                "Display resolution",
                "Display controls require current input permission".into(),
            )
            .await;
            return;
        }
        let index = display.unwrap_or(self.display_idx);
        #[cfg(all(target_os = "macos", feature = "gpui-host"))]
        let expected_name = match self.retina.displays.get(index) {
            Some(display) if display.online => display.name.clone(),
            _ => {
                self.media_control_error(
                    "Display resolution",
                    "The display is no longer available".into(),
                )
                .await;
                return;
            }
        };
        #[cfg(all(target_os = "macos", feature = "gpui-host"))]
        let target_name = expected_name.clone();
        #[cfg(feature = "managed")]
        let permit = self.managed_permit.clone();
        #[cfg(all(target_os = "macos", feature = "gpui-host"))]
        let connection_id = self.inner.id();
        let result = tokio::task::spawn_blocking(move || -> ResultType<()> {
            let authorize = || -> ResultType<()> {
                #[cfg(feature = "managed")]
                if !crate::management::permits_host(permit.as_ref()) {
                    bail!("Session authorization expired");
                }
                #[cfg(all(target_os = "macos", feature = "gpui-host"))]
                if !super::macos_virtual_display::remote_is_connected(connection_id) {
                    bail!("Session has already disconnected");
                }
                Ok(())
            };
            authorize()?;
            let displays = display_service::try_get_displays()?;
            #[cfg(all(target_os = "macos", feature = "gpui-host"))]
            let display = displays
                .iter()
                .find(|display| display.is_online() && display.name() == target_name);
            #[cfg(not(all(target_os = "macos", feature = "gpui-host")))]
            let display = displays.get(index);
            let display = display
                .ok_or_else(|| hbb_common::anyhow::anyhow!("The display is no longer available"))?;
            let name = display.name();
            #[cfg(not(windows))]
            let original = display_service::original_capture_size(display);
            drop(displays);
            #[cfg(all(target_os = "macos", feature = "gpui-host"))]
            if let Some(result) =
                virtual_display_manager::change_session_mode(&name, &mode, authorize)
            {
                return result;
            }
            #[cfg(not(windows))]
            if mode.refresh_rate != 0 {
                bail!("The host does not support refresh rate changes");
            }
            if mode.refresh_rate == 0
                && !crate::platform::resolutions(&name)
                    .iter()
                    .any(|value| value.width == mode.width && value.height == mode.height)
            {
                bail!("The requested resolution is not supported by this display");
            }
            #[cfg(windows)]
            if mode.refresh_rate == 0 {
                if let Some(applied) =
                    virtual_display_manager::rustdesk_idd::change_resolution_if_is_virtual_display(
                        &name,
                        mode.width as _,
                        mode.height as _,
                    )
                {
                    if !applied {
                        bail!("Virtual display rejected the requested resolution");
                    }
                    return Ok(());
                }
            }
            #[cfg(windows)]
            crate::platform::windows::display_modes::change_for_session(&name, &mode)?;
            #[cfg(not(windows))]
            {
                crate::platform::change_resolution(&name, mode.width as _, mode.height as _)?;
                display_service::set_last_changed_resolution(
                    &name,
                    original,
                    (mode.width, mode.height),
                );
            }
            Ok(())
        })
        .await;
        match result {
            Ok(Ok(())) => {
                let snapshot =
                    tokio::task::spawn_blocking(move || -> ResultType<(usize, Message)> {
                        #[cfg(not(all(target_os = "macos", feature = "gpui-host")))]
                        display_service::check_displays_changed()?;
                        #[cfg(not(all(target_os = "macos", feature = "gpui-host")))]
                        let display = None;
                        #[cfg(all(target_os = "macos", feature = "gpui-host"))]
                        let (index, display) = {
                            let displays = display_service::try_get_displays()?;
                            display_service::update_sync_displays(&displays)
                                .into_iter()
                                .enumerate()
                                .find(|(_, display)| {
                                    display.online && display.name == expected_name
                                })
                                .map(|(index, display)| (index, Some(display)))
                                .ok_or_else(|| {
                                    hbb_common::anyhow::anyhow!(
                                        "The display is no longer available"
                                    )
                                })?
                        };
                        video_service::make_display_changed_msg(
                            index,
                            display,
                            VideoSource::Monitor,
                        )
                        .map(|message| (index, message))
                        .ok_or_else(|| {
                            hbb_common::anyhow::anyhow!("The display is no longer available")
                        })
                    })
                    .await;
                match snapshot {
                    Ok(Ok((index, message))) => {
                        self.send(message).await;
                        self.refresh_video_display(Some(index));
                    }
                    Ok(Err(error)) => {
                        self.media_control_error("Display resolution", error.to_string())
                            .await
                    }
                    Err(error) => {
                        self.media_control_error(
                            "Display resolution",
                            format!("Display snapshot task failed: {error}"),
                        )
                        .await
                    }
                }
            }
            Ok(Err(error)) => {
                self.media_control_error("Display resolution", error.to_string())
                    .await
            }
            Err(error) => {
                self.media_control_error(
                    "Display resolution",
                    format!("Display change task failed: {error}"),
                )
                .await
            }
        }
    }

    #[cfg(windows)]
    pub(super) async fn control_virtual_display(&mut self, request: ToggleVirtualDisplay) {
        if !self.media_authority_valid(true) {
            self.media_control_error(
                "Virtual display",
                "Virtual displays require current input permission".into(),
            )
            .await;
            return;
        }
        #[cfg(feature = "managed")]
        let permit = self.managed_permit.clone();
        let result = tokio::task::spawn_blocking(move || -> ResultType<()> {
            #[cfg(feature = "managed")]
            if !crate::management::permits_host(permit.as_ref()) {
                bail!("Session authorization expired");
            }
            if !crate::platform::is_installed()
                || !virtual_display_manager::is_virtual_display_supported()
            {
                bail!("Virtual displays require an installed supported Windows host");
            }
            if request.on {
                if virtual_display_manager::is_count_based_idd() {
                    if request.display != 0 {
                        bail!("Invalid virtual display request");
                    }
                } else if !(1..5).contains(&request.display) {
                    bail!("Invalid virtual display slot");
                }
                virtual_display_manager::plug_in_monitor(request.display as _, Vec::new())?;
            } else {
                if virtual_display_manager::is_count_based_idd() {
                    let count = virtual_display_manager::get_monitor_count();
                    if count == 0 || request.display as usize != count {
                        bail!("Only the most recently added virtual display can be removed");
                    }
                } else if request.display < 1
                    || !virtual_display_manager::rustdesk_idd::get_virtual_displays()
                        .contains(&(request.display as u32))
                {
                    bail!("The virtual display is no longer available");
                }
                virtual_display_manager::plug_out_monitor(request.display, false, true)?;
            }
            Ok(())
        })
        .await;
        match result {
            Ok(Ok(())) => {
                let mut response = Message::new();
                response.set_peer_info(PeerInfo {
                    displays: display_service::get_sync_displays(),
                    platform_additions: serde_json::Value::Object(
                        virtual_display_manager::get_platform_additions(),
                    )
                    .to_string(),
                    ..Default::default()
                });
                self.send(response).await;
            }
            Ok(Err(error)) => {
                self.media_control_error("Virtual display", error.to_string())
                    .await
            }
            Err(error) => {
                self.media_control_error(
                    "Virtual display",
                    format!("Virtual display task failed: {error}"),
                )
                .await
            }
        }
    }
}

#[cfg(any(windows, all(target_os = "macos", feature = "gpui-host")))]
impl Connection {
    pub(super) async fn configure_virtual_displays(
        &mut self,
        request: base::message_proto::VirtualDisplayConfig,
    ) {
        use base::session_protocol::virtual_display::{
            VirtualDisplayConfiguration, VirtualDisplayResult, MAX_JSON_BYTES,
        };
        if request.request_id == 0 {
            return;
        }
        if !self.media_authority_valid(false) {
            self.media_control_error("Virtual display", "Session authorization expired".into())
                .await;
            return;
        }
        let parsed = (|| -> ResultType<Option<VirtualDisplayConfiguration>> {
            if request.configuration_json.len() > MAX_JSON_BYTES {
                bail!("Virtual display request exceeds its size bound");
            }
            if request.configuration_json.is_empty() {
                return Ok(None);
            }
            let config: VirtualDisplayConfiguration =
                serde_json::from_str(&request.configuration_json)?;
            config.validate()?;
            Ok(Some(config))
        })();
        let input = parsed.as_ref().is_ok_and(|config| config.is_some());
        let result = if !self.media_authority_valid(input) {
            Err(hbb_common::anyhow::anyhow!(
                "Virtual display controls require current session authorization and input permission"
            ))
        } else {
            match parsed {
                Err(error) => Err(error),
                Ok(config) => {
                    #[cfg(feature = "managed")]
                    let permit = self.managed_permit.clone();
                    #[cfg(target_os = "macos")]
                    let connection_id = self.inner.id();
                    match tokio::task::spawn_blocking(move || -> ResultType<_> {
                        let authorize = || -> ResultType<()> {
                            #[cfg(feature = "managed")]
                            if !crate::management::permits_host(permit.as_ref()) {
                                bail!("Session authorization expired");
                            }
                            #[cfg(target_os = "macos")]
                            if !super::macos_virtual_display::remote_is_connected(connection_id) {
                                bail!("Session has already disconnected");
                            }
                            Ok(())
                        };
                        authorize()?;
                        match config {
                            #[cfg(windows)]
                            Some(config) => {
                                let result = virtual_display_manager::configure_displays(&config);
                                // The connection can close while this blocking operation continues.
                                #[cfg(not(feature = "gpui-host"))]
                                super::raii::AuthedConnID::cleanup_last_remote_session(true);
                                result
                            }
                            #[cfg(target_os = "macos")]
                            Some(config) => virtual_display_manager::configure_session_displays(
                                &config, authorize,
                            ),
                            None => Ok(virtual_display_manager::configuration_state()),
                        }
                    })
                    .await
                    {
                        Ok(result) => result,
                        Err(error) => Err(error.into()),
                    }
                }
            }
        };
        if !self.media_authority_valid(false) {
            self.media_control_error("Virtual display", "Session authorization expired".into())
                .await;
            return;
        }
        let (mut state, mut error) = match result {
            Ok(state) => (state, None),
            Err(error) => {
                #[allow(unused_mut)]
                let mut state = virtual_display_manager::configuration_state();
                #[cfg(windows)]
                {
                    if error.to_string().to_ascii_lowercase().contains("restart") {
                        state.status = "reboot_required".into();
                    }
                }
                (state, Some(format!("{error:#}")))
            }
        };
        let snapshot = if input && self.media_authority_valid(true) {
            // Publish the topology with a mutation result. Queries use the existing snapshot.
            match display_service::try_get_displays() {
                Ok(displays) => {
                    let displays = display_service::update_sync_displays(&displays);
                    align_virtual_display_indices(&mut state, &displays);
                    let mut snapshot = Message::new();
                    #[cfg(windows)]
                    let mut additions = virtual_display_manager::get_platform_additions();
                    #[cfg(target_os = "macos")]
                    let mut additions = serde_json::Map::new();
                    additions.insert(
                        "virtual_display_configuration".into(),
                        serde_json::to_value(&state)
                            .expect("invariant: VDD state contains only serializable fields"),
                    );
                    // A Hz-only change does not alter the capture rectangle, so the
                    // video service may not otherwise publish fresh current modes.
                    #[cfg(target_os = "macos")]
                    let topology_change = self.synchronize_macos_display_topology(&displays);
                    let current_display = displays
                        .get(self.display_idx)
                        .filter(|display| is_capturable_display(display))
                        .and_then(|display| {
                            video_service::make_display_changed_msg(
                                self.display_idx,
                                Some(display.clone()),
                                self.video_source(),
                            )
                        });
                    #[cfg(target_os = "macos")]
                    let current_display = topology_change.or(current_display);
                    snapshot.set_peer_info(PeerInfo {
                        displays,
                        platform_additions: serde_json::Value::Object(additions).to_string(),
                        ..Default::default()
                    });
                    Some((snapshot, current_display))
                }
                Err(cause) => {
                    if error.is_none() {
                        error = Some(format!("刷新可捕获屏幕列表失败，请重新查询：{cause:#}"));
                    }
                    hbb_common::throttled_log!(
                        std::time::Duration::from_secs(30),
                        warn,
                        "Refresh displays after virtual configuration failed: {cause:#}"
                    );
                    None
                }
            }
        } else {
            if !state.displays.is_empty() {
                align_virtual_display_indices(&mut state, &display_service::get_sync_displays());
            }
            None
        };
        if let Some((snapshot, current_display)) = snapshot {
            self.send(snapshot).await;
            if let Some(current_display) = current_display {
                self.send(current_display).await;
                #[cfg(feature = "gpui-host")]
                self.refresh_video_display(Some(self.display_idx));
            }
        }
        let result = VirtualDisplayResult {
            request_id: request.request_id,
            state,
            error,
        };
        match serde_json::to_string(&result) {
            Ok(json) if json.len() <= MAX_JSON_BYTES => {
                let mut misc = Misc::new();
                misc.set_virtual_display_result(base::message_proto::VirtualDisplayResult {
                    request_id: request.request_id,
                    result_json: json,
                    ..Default::default()
                });
                let mut message = Message::new();
                message.set_misc(misc);
                self.send(message).await;
            }
            _ => {
                self.media_control_error(
                    "Virtual display",
                    "Virtual display response exceeds its size bound".into(),
                )
                .await
            }
        }
    }
}

#[cfg(any(windows, all(target_os = "macos", feature = "gpui-host"), test))]
fn align_virtual_display_indices(
    state: &mut base::session_protocol::virtual_display::VirtualDisplayState,
    displays: &[DisplayInfo],
) {
    for screen in &mut state.displays {
        screen.index = displays.iter().position(|display| {
            is_capturable_display(display)
                && display
                    .name
                    .trim_end_matches('\0')
                    .eq_ignore_ascii_case(screen.name.trim_end_matches('\0'))
        });
    }
}

#[cfg(test)]
mod display_query_tests {
    use super::*;
    use base::session_protocol::virtual_display::{VirtualDisplayScreen, VirtualDisplayState};

    #[test]
    fn virtual_screen_indices_follow_the_advertised_capturable_displays() {
        let mut state = VirtualDisplayState {
            displays: vec![
                VirtualDisplayScreen {
                    name: "Display 1\0".into(),
                    index: Some(0),
                    ..Default::default()
                },
                VirtualDisplayScreen {
                    name: "Display 2".into(),
                    index: Some(1),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let mut displays = vec![
            DisplayInfo {
                name: "Display 2".into(),
                width: 1920,
                height: 1080,
                ..Default::default()
            },
            DisplayInfo {
                name: "DISPLAY 1".into(),
                width: 1920,
                height: 1080,
                online: true,
                ..Default::default()
            },
        ];
        align_virtual_display_indices(&mut state, &displays);
        assert_eq!(state.displays[0].index, Some(1));
        assert_eq!(state.displays[1].index, None);
        displays[0].online = true;
        displays[0].width = 0;
        align_virtual_display_indices(&mut state, &displays);
        assert_eq!(state.displays[1].index, None);
    }
}
