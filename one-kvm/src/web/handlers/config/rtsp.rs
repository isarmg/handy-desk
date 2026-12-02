use axum::{extract::State, Json};

use crate::config::{AppConfig, RtspConfig};
use crate::error::{AppError, Result};
use crate::web::state::RemoteAccessApiState;

use super::types::{RtspConfigResponse, RtspConfigUpdate, RtspStatusResponse};
use crate::runtime::try_apply_lock;

const UNAVAILABLE: &str = "RTSP is unavailable in the XSCC managed KVM product";

fn validate_update(current: &AppConfig, config: &RtspConfig) -> Result<()> {
    let mut candidate = current.clone();
    candidate.rtsp = config.clone();
    crate::video::codec_constraints::validate_third_party_codec_compatibility(&candidate)?;
    if config.enabled {
        return Err(AppError::Config(UNAVAILABLE.into()));
    }
    Ok(())
}

async fn persist_and_apply(
    state: &RemoteAccessApiState,
    new_config: RtspConfig,
) -> Result<RtspConfig> {
    validate_update(&state.config.get(), &new_config)?;
    state
        .config
        .update(|config| {
            config.rtsp = new_config.clone();
        })
        .await?;
    let stored_config = state.config.get().rtsp.clone();
    state
        .coordinator
        .apply_disabled_rtsp(&stored_config, false)
        .await?;
    Ok(stored_config)
}

pub async fn get_rtsp_config(
    State(state): State<RemoteAccessApiState>,
) -> Json<RtspConfigResponse> {
    let config = state.config.get();
    Json(RtspConfigResponse::from(&config.rtsp))
}

pub async fn get_rtsp_status(
    State(state): State<RemoteAccessApiState>,
) -> Json<RtspStatusResponse> {
    Json(RtspStatusResponse::stopped(&state.config.get().rtsp))
}

pub async fn update_rtsp_config(
    State(state): State<RemoteAccessApiState>,
    Json(req): Json<RtspConfigUpdate>,
) -> Result<Json<RtspConfigResponse>> {
    req.validate()?;

    let _apply_guard = try_apply_lock(&state.rtsp_apply_lock, "rtsp")?;
    let mut merged_config = state.config.get().rtsp.clone();
    req.apply_to(&mut merged_config);
    let new_config = persist_and_apply(&state, merged_config).await?;

    Ok(Json(RtspConfigResponse::from(&new_config)))
}

pub async fn start_rtsp_service(
    State(state): State<RemoteAccessApiState>,
) -> Result<Json<RtspStatusResponse>> {
    let _apply_guard = try_apply_lock(&state.rtsp_apply_lock, "rtsp")?;
    Err(AppError::Config(UNAVAILABLE.into()))
}

pub async fn stop_rtsp_service(
    State(state): State<RemoteAccessApiState>,
) -> Result<Json<RtspStatusResponse>> {
    let _apply_guard = try_apply_lock(&state.rtsp_apply_lock, "rtsp")?;
    let config = state.config.get().rtsp.clone();
    let mut disabled = config.clone();
    disabled.enabled = false;
    state
        .coordinator
        .apply_disabled_rtsp(&disabled, true)
        .await?;
    Ok(Json(RtspStatusResponse::stopped(&config)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_settings_stay_readable_but_cannot_enable_retired_service() {
        let current = AppConfig::default();
        let mut settings = current.rtsp.clone();
        settings.port += 1;
        validate_update(&current, &settings).unwrap();

        let response = serde_json::to_value(RtspStatusResponse::stopped(&settings)).unwrap();
        assert_eq!(response["service_status"], "stopped");
        assert_eq!(response["config"]["port"], settings.port);
        assert_eq!(response["config"]["enabled"], false);

        settings.enabled = true;
        assert!(validate_update(&current, &settings).is_err());
    }
}
