#[cfg(all(feature = "managed", feature = "gpui-host"))]
use super::configuration_state;
use super::{
    prepare_session_display_removal, reset_all, session_display_active,
    session_display_cleanup_required,
};
use crate::server::{capture_lifecycle, display_service};
use base::session_protocol::virtual_display::VirtualDisplayState;
use hbb_common::ResultType;
use std::time::{Duration, Instant};

pub(in crate::virtual_display_manager) fn temporary_displays_need_cleanup(
    state: &VirtualDisplayState,
) -> bool {
    state.status != "external_owned"
        && !state.persistent
        && (state.configured_count > 0 || state.present_count > 0)
}

#[cfg(all(feature = "managed", feature = "gpui-host"))]
pub(crate) fn cleanup_orphaned_virtual_displays() {
    if temporary_displays_need_cleanup(&configuration_state()) {
        if let Err(error) = restore_session_display(true) {
            hbb_common::log::error!("Virtual display recovery failed: {error:#}");
        }
    }
}

pub(crate) fn finish_session_display() -> ResultType<()> {
    let remove_virtual = session_display_active() || session_display_cleanup_required()?;
    restore_session_display(remove_virtual)
}

fn restore_session_display(remove_virtual: bool) -> ResultType<()> {
    if !remove_virtual && !display_service::has_resolution_changes() {
        return Ok(());
    }
    let started = Instant::now();
    hbb_common::throttled_log!(
        Duration::from_secs(1),
        info,
        "session_display_cleanup stage=begin"
    );
    let idle = capture_lifecycle::wait_for_capture_idle(Duration::from_secs(5))
        .map_err(|error| hbb_common::anyhow::anyhow!(error))?;
    if !remove_virtual {
        display_service::restore_session_resolutions(&idle);
        return Ok(());
    }
    hbb_common::throttled_log!(
        Duration::from_secs(1),
        info,
        "session_display_cleanup stage=capture_idle elapsed_ms={}",
        started.elapsed().as_millis()
    );
    let temporary_resolutions = display_service::temporary_resolution_changes_before_removal()?;
    prepare_session_display_removal(&idle)?;
    display_service::discard_detached_resolution_changes(&temporary_resolutions);
    display_service::restore_resolutions(&idle);
    let removal = reset_all()
        .map_err(|error| hbb_common::anyhow::anyhow!("remove temporary displays: {error:#}"));
    hbb_common::throttled_log!(
        Duration::from_secs(1),
        info,
        "session_display_cleanup stage=end elapsed_ms={} primary_and_removal_success={}",
        started.elapsed().as_millis(),
        removal.is_ok()
    );
    removal
}
