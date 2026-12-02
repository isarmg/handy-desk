use axum::{extract::State, Json};

use crate::config::{AppConfig, VncConfig};
use crate::error::{AppError, Result};
use crate::web::state::RemoteAccessApiState;

use super::types::{VncConfigResponse, VncConfigUpdate, VncStatusResponse};
use crate::runtime::try_apply_lock;

const UNAVAILABLE: &str = "VNC is unavailable in the XSCC managed KVM product";

fn validate_update(current: &AppConfig, config: &VncConfig) -> Result<()> {
    let mut candidate = current.clone();
    candidate.vnc = config.clone();
    crate::video::codec_constraints::validate_third_party_codec_compatibility(&candidate)?;
    if config.enabled {
        return Err(AppError::Config(UNAVAILABLE.into()));
    }
    Ok(())
}

async fn persist_and_apply(
    state: &RemoteAccessApiState,
    new_config: VncConfig,
) -> Result<VncConfig> {
    validate_update(&state.config.get(), &new_config)?;
    state
        .config
        .update(|config| {
            config.vnc = new_config.clone();
        })
        .await?;
    let stored_config = state.config.get().vnc.clone();
    state
        .coordinator
        .apply_disabled_vnc(&stored_config, false)
        .await?;
    Ok(stored_config)
}

pub async fn get_vnc_config(State(state): State<RemoteAccessApiState>) -> Json<VncConfigResponse> {
    Json(VncConfigResponse::from(&state.config.get().vnc))
}

pub async fn get_vnc_status(State(state): State<RemoteAccessApiState>) -> Json<VncStatusResponse> {
    Json(VncStatusResponse::stopped(&state.config.get().vnc))
}

pub async fn update_vnc_config(
    State(state): State<RemoteAccessApiState>,
    Json(req): Json<VncConfigUpdate>,
) -> Result<Json<VncConfigResponse>> {
    req.validate()?;

    let _apply_guard = try_apply_lock(&state.vnc_apply_lock, "vnc")?;
    let mut merged_config = state.config.get().vnc.clone();
    req.apply_to(&mut merged_config);
    req.validate_merged(&merged_config)?;
    let new_config = persist_and_apply(&state, merged_config).await?;

    Ok(Json(VncConfigResponse::from(&new_config)))
}

pub async fn start_vnc_service(
    State(state): State<RemoteAccessApiState>,
) -> Result<Json<VncStatusResponse>> {
    let _apply_guard = try_apply_lock(&state.vnc_apply_lock, "vnc")?;
    Err(AppError::Config(UNAVAILABLE.into()))
}

pub async fn stop_vnc_service(
    State(state): State<RemoteAccessApiState>,
) -> Result<Json<VncStatusResponse>> {
    let _apply_guard = try_apply_lock(&state.vnc_apply_lock, "vnc")?;
    let config = state.config.get().vnc.clone();
    let mut disabled = config.clone();
    disabled.enabled = false;
    state
        .coordinator
        .apply_disabled_vnc(&disabled, true)
        .await?;
    Ok(Json(VncStatusResponse::stopped(&config)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_settings_stay_readable_but_cannot_enable_retired_service() {
        let current = AppConfig::default();
        let mut settings = current.vnc.clone();
        settings.port += 1;
        validate_update(&current, &settings).unwrap();

        let response = serde_json::to_value(VncStatusResponse::stopped(&settings)).unwrap();
        assert_eq!(response["service_status"], "stopped");
        assert_eq!(response["config"]["port"], settings.port);
        assert_eq!(response["config"]["enabled"], false);

        settings.enabled = true;
        assert!(validate_update(&current, &settings).is_err());
    }
}
