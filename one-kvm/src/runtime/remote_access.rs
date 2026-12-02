use std::sync::Arc;

use tokio::sync::RwLock;

use crate::audio::AudioController;
use crate::config::{AppConfig, ConfigStore, RtspConfig, VncConfig};
use crate::error::{AppError, Result};
use crate::hid::HidController;
use crate::rustdesk::config::RustDeskConfig;
use crate::rustdesk::RustDeskService;
use crate::video::codec_constraints::{
    enforce_constraints_with_stream_manager, validate_third_party_codec_compatibility,
    StreamCodecConstraints,
};
use crate::video::VideoStreamManager;

use super::ConfigApplyOptions;

#[derive(Debug, Clone)]
pub struct RustDeskRuntimeStatus {
    pub service_status: String,
    pub rendezvous_status: Option<String>,
    pub connection_count: usize,
    pub listening: bool,
    pub listen_port: Option<u16>,
}

pub struct RemoteAccessCoordinator {
    managed: Arc<one_kvm_management::ManagedKvm>,
    config: ConfigStore,
    stream_manager: Arc<VideoStreamManager>,
    hid: Arc<HidController>,
    audio: Arc<AudioController>,
    rustdesk: RwLock<Option<Arc<RustDeskService>>>,
}

impl RemoteAccessCoordinator {
    pub fn new(
        managed: Arc<one_kvm_management::ManagedKvm>,
        config: ConfigStore,
        stream_manager: Arc<VideoStreamManager>,
        hid: Arc<HidController>,
        audio: Arc<AudioController>,
    ) -> Arc<Self> {
        Arc::new(Self {
            managed,
            config,
            stream_manager,
            hid,
            audio,
            rustdesk: RwLock::new(None),
        })
    }

    pub async fn start_configured(&self, config: &AppConfig) {
        if let Err(error) = validate_third_party_codec_compatibility(config) {
            tracing::warn!(
                "Managed transport codec configuration is invalid; RustDesk will not start: {}",
                error
            );
            return;
        }

        if config.rustdesk.is_valid() {
            if let Err(error) = self
                .apply_rustdesk(
                    &RustDeskConfig::default(),
                    &config.rustdesk,
                    ConfigApplyOptions::default(),
                )
                .await
            {
                tracing::error!("Failed to start RustDesk service: {}", error);
            }
        } else if config.rustdesk.enabled {
            tracing::warn!(
                "RustDesk enabled but configuration is incomplete (missing server or credentials)"
            );
        } else {
            tracing::info!("RustDesk disabled in configuration");
        }

        if let Err(error) = self.enforce_codec_constraints().await {
            tracing::warn!("Failed to enforce startup codec constraints: {}", error);
        }
    }

    pub async fn runtime_config(&self) -> AppConfig {
        let mut config = self.config.get().as_ref().clone();
        let rustdesk = self.rustdesk.read().await.clone();

        config.rustdesk.enabled = rustdesk.is_some_and(|service| service.is_running());
        config.vnc.enabled = false;
        config.rtsp.enabled = false;
        config
    }

    pub async fn rustdesk_status(&self) -> RustDeskRuntimeStatus {
        let service = self.rustdesk.read().await.clone();
        match service {
            Some(service) => RustDeskRuntimeStatus {
                service_status: service.status().to_string(),
                rendezvous_status: service.rendezvous_status().map(|status| status.to_string()),
                connection_count: service.connection_count(),
                listening: service.is_listening(),
                listen_port: service.is_listening().then(|| service.listen_port()),
            },
            None => RustDeskRuntimeStatus {
                service_status: "not_initialized".to_string(),
                rendezvous_status: None,
                connection_count: 0,
                listening: false,
                listen_port: None,
            },
        }
    }

    pub async fn enforce_codec_constraints(&self) -> Result<Option<String>> {
        let mut config = self.runtime_config().await;
        // Native XSCC sessions reserve the encoder while streaming. Merely
        // listening must leave browser MJPEG/codec selection available.
        config.rustdesk.enabled = false;
        let constraints = StreamCodecConstraints::from_config(&config);
        self.stream_manager
            .set_runtime_codec_constraints(constraints)
            .await;
        let constraints = self.stream_manager.codec_constraints().await;
        let enforcement =
            enforce_constraints_with_stream_manager(&self.stream_manager, &constraints).await?;
        Ok(enforcement.message)
    }

    pub async fn apply_rustdesk(
        &self,
        old_config: &RustDeskConfig,
        new_config: &RustDeskConfig,
        options: ConfigApplyOptions,
    ) -> Result<()> {
        if new_config.enabled && new_config.mode != crate::rustdesk::config::RustDeskMode::DirectIp
        {
            return Err(AppError::Config(
                "XSCC KVM uses managed direct transport".into(),
            ));
        }
        tracing::info!("Applying RustDesk config changes...");
        self.validate_rustdesk_candidate(new_config, options.runtime_only)
            .await?;

        let need_restart = options.force
            || old_config.mode != new_config.mode
            || old_config.codec != new_config.codec
            || old_config.direct_access_port != new_config.direct_access_port
            || old_config.rendezvous_server != new_config.rendezvous_server
            || old_config.relay_server != new_config.relay_server
            || old_config.relay_key != new_config.relay_key
            || old_config.device_id != new_config.device_id
            || old_config.device_password != new_config.device_password;
        let current = self.rustdesk.read().await.clone();
        let mut credentials_to_save = None;

        if !options.preserve_service_state && !new_config.enabled {
            if let Some(service) = current.as_ref() {
                service.stop().await.map_err(|error| {
                    AppError::Config(format!("Failed to stop RustDesk service: {error}"))
                })?;
                tracing::info!("RustDesk service stopped");
            }
            *self.rustdesk.write().await = None;
        } else if !options.preserve_service_state && new_config.enabled {
            match current {
                None => {
                    tracing::info!("Initializing RustDesk service...");
                    let service = Arc::new(RustDeskService::new(
                        self.managed.clone(),
                        new_config.clone(),
                        self.stream_manager.clone(),
                        self.hid.clone(),
                        self.audio.clone(),
                    ));
                    self.persist_direct_identity(&service).await?;
                    *self.rustdesk.write().await = Some(service.clone());
                    service.start().await.map_err(|error| {
                        AppError::Config(format!("Failed to start RustDesk service: {error}"))
                    })?;
                    tracing::info!("RustDesk service started with ID: {}", new_config.device_id);
                    credentials_to_save = service.save_credentials();
                }
                Some(service) => {
                    if service.is_running() {
                        if need_restart {
                            service.stop().await.map_err(|error| {
                                AppError::Config(format!(
                                    "Failed to restart RustDesk service: {error}"
                                ))
                            })?;
                            service.update_config(new_config.clone());
                            self.persist_direct_identity(&service).await?;
                            service.start().await.map_err(|error| {
                                AppError::Config(format!(
                                    "Failed to restart RustDesk service: {error}"
                                ))
                            })?;
                            tracing::info!(
                                "RustDesk service restarted with ID: {}",
                                new_config.device_id
                            );
                        }
                    } else {
                        service.update_config(new_config.clone());
                        self.persist_direct_identity(&service).await?;
                        service.start().await.map_err(|error| {
                            AppError::Config(format!("Failed to start RustDesk service: {error}"))
                        })?;
                    }
                    credentials_to_save = service.save_credentials();
                }
            }
        } else if options.preserve_service_state && need_restart {
            if let Some(service) = current {
                let mut runtime_config = new_config.clone();
                runtime_config.enabled = true;
                service.stop().await.map_err(|error| {
                    AppError::Config(format!("Failed to restart RustDesk service: {error}"))
                })?;
                service.update_config(runtime_config);
                self.persist_direct_identity(&service).await?;
                service.start().await.map_err(|error| {
                    AppError::Config(format!("Failed to restart RustDesk service: {error}"))
                })?;
                credentials_to_save = service.save_credentials();
            }
        }

        if let Some(updated) = credentials_to_save {
            tracing::info!("Saving RustDesk credentials to config store...");
            self.config
                .update(|config| {
                    config.rustdesk.public_key = updated.public_key.clone();
                    config.rustdesk.private_key = updated.private_key.clone();
                    config.rustdesk.signing_public_key = updated.signing_public_key.clone();
                    config.rustdesk.signing_private_key = updated.signing_private_key.clone();
                    config.rustdesk.uuid = updated.uuid.clone();
                })
                .await?;
            tracing::info!("RustDesk credentials saved successfully");
        }

        self.log_enforced_constraints().await?;
        Ok(())
    }

    pub async fn apply_disabled_vnc(&self, config: &VncConfig, runtime_only: bool) -> Result<()> {
        let mut candidate = self.candidate_config(runtime_only).await;
        candidate.vnc = config.clone();
        validate_third_party_codec_compatibility(&candidate)?;
        self.log_enforced_constraints().await
    }

    pub async fn apply_disabled_rtsp(&self, config: &RtspConfig, runtime_only: bool) -> Result<()> {
        let mut candidate = self.candidate_config(runtime_only).await;
        candidate.rtsp = config.clone();
        validate_third_party_codec_compatibility(&candidate)?;
        self.log_enforced_constraints().await
    }

    pub async fn shutdown(&self) {
        let rustdesk = self.rustdesk.write().await.take();

        if let Some(service) = rustdesk {
            if let Err(error) = service.stop().await {
                tracing::warn!("Failed to stop RustDesk service: {}", error);
            } else {
                tracing::info!("RustDesk service stopped");
            }
        }
    }

    async fn validate_rustdesk_candidate(
        &self,
        new_config: &RustDeskConfig,
        runtime_only: bool,
    ) -> Result<()> {
        let mut candidate = self.candidate_config(runtime_only).await;
        candidate.rustdesk = new_config.clone();
        validate_third_party_codec_compatibility(&candidate)
    }

    async fn candidate_config(&self, runtime_only: bool) -> AppConfig {
        if runtime_only {
            self.runtime_config().await
        } else {
            self.config.get().as_ref().clone()
        }
    }

    async fn log_enforced_constraints(&self) -> Result<()> {
        if let Some(message) = self.enforce_codec_constraints().await? {
            tracing::info!("{}", message);
        }
        Ok(())
    }

    async fn persist_direct_identity(&self, service: &RustDeskService) -> Result<()> {
        let Some(identity) = service.prepare_direct_identity().map_err(|error| {
            AppError::Config(format!(
                "Failed to prepare native signing identity: {error}"
            ))
        })?
        else {
            return Ok(());
        };
        // A native controller may pin the key as soon as the listener opens.
        // Complete its durable write first, or leave the listener stopped.
        self.config
            .update(|config| {
                config.rustdesk.signing_public_key = identity.signing_public_key.clone();
                config.rustdesk.signing_private_key = identity.signing_private_key.clone();
            })
            .await?;
        Ok(())
    }
}
