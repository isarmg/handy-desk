use super::{attach_ui_runtime, MANAGER};
use async_trait::async_trait;
use hbb_common::{bail, tokio, ResultType};
use std::{
    path::PathBuf,
    sync::{Arc, OnceLock},
    time::Duration,
};
use device_management::{
    host::{HostError, RustDeskHost},
    protocol::{Backend, DiagnosticSnapshot, ExecutionMode, HostAddress, IntegrationState},
};
use xscc_native_management::{
    manager::{NativeHost, NativeManager},
    private_fs::PrivateDirectory,
};

static STARTED: OnceLock<Result<(), String>> = OnceLock::new();

struct Host;
#[async_trait]
impl RustDeskHost for Host {
    async fn diagnostics(&self) -> Result<DiagnosticSnapshot, HostError> {
        Ok(DiagnosticSnapshot {
            backend: Backend::Rustdesk,
            execution_mode: ExecutionMode::Embedded,
            integration_state: IntegrationState::Unavailable,
            rustdesk_version: Some(crate::VERSION.into()),
            one_kvm_version: None,
        })
    }
}
#[async_trait]
impl NativeHost for Host {
    fn identity(&self) -> xscc_native_management::identity::ApplicationIdentity {
        xscc_native_management::identity::ApplicationIdentity { backend: device_management::protocol::Backend::Rustdesk, role: device_management::protocol::InstanceRole::Controller }
    }
    async fn addresses(&self, _: &[HostAddress]) -> Vec<HostAddress> {
        Vec::new()
    }
}

// Mobile has no desktop IPC runtime. This application startup boundary owns one
// process-wide loop; the manager library and individual requests never create runtimes.
pub(crate) fn start_runtime(directory: String) -> ResultType<()> {
    let result = STARTED.get_or_init(|| {
        let (sender, receiver) = std::sync::mpsc::sync_channel(1);
        std::thread::Builder::new()
            .name("xscc-management".into())
            .spawn(move || {
                let runtime = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(runtime) => runtime,
                    Err(error) => {
                        let _ = sender.send(Err(format!("management runtime: {error}")));
                        return;
                    }
                };
                runtime.block_on(async move {
                    attach_ui_runtime();
                    let opened = tokio::task::spawn_blocking(
                        move || -> Result<Arc<NativeManager>, String> {
                            let directory =
                                PrivateDirectory::create(&PathBuf::from(directory), "xscc-managed")
                                    .map_err(|error| {
                                        format!("protected storage directory: {error}")
                                    })?;
                            NativeManager::open(directory, Arc::new(Host))
                                .map_err(|error| format!("open management storage: {error}"))
                        },
                    )
                    .await
                    .unwrap_or_else(|error| {
                        Err(format!("management startup task failed: {error}"))
                    });
                    if MANAGER.set(opened).is_err() {
                        let _ =
                            sender.send(Err("management owner was already initialized".to_owned()));
                        return;
                    }
                    let result = match MANAGER.get() {
                        Some(Ok(manager)) => manager
                            .resume()
                            .await
                            .map_err(|error| format!("management resume: {error}")),
                        Some(Err(error)) => Err(error.clone()),
                        None => Err("management owner is unavailable".to_owned()),
                    };
                    let succeeded = result.is_ok();
                    let _ = sender.send(result);
                    if succeeded {
                        std::future::pending::<()>().await;
                    }
                });
            })
            .map_err(|error| format!("spawn management thread: {error}"))?;
        receiver
            .recv_timeout(Duration::from_secs(55))
            .map_err(|error| format!("receive management startup result: {error}"))?
    });
    match result {
        Ok(()) => Ok(()),
        Err(error) => bail!("Protected native management storage unavailable: {error}"),
    }
}
