use async_trait::async_trait;
use device_management::{
    host::{HostError, RustDeskHost},
    protocol::{DiagnosticSnapshot, HostAddress},
};
use std::{path::Path, sync::Arc};
use xscc_native_management::{
    manager::{NativeHost, NativeManager},
    private_fs::PrivateDirectory,
};

struct ProbeHost;
#[async_trait]
impl RustDeskHost for ProbeHost {
    async fn diagnostics(&self) -> Result<DiagnosticSnapshot, HostError> {
        Ok(DiagnosticSnapshot::awaiting_integration())
    }
}
#[async_trait]
impl NativeHost for ProbeHost {
    fn identity(&self) -> xscc_native_management::identity::ApplicationIdentity {
        xscc_native_management::identity::ApplicationIdentity {
            backend: device_management::protocol::Backend::Rustdesk,
            role: device_management::protocol::InstanceRole::Controller,
        }
    }
    async fn addresses(&self, _: &[HostAddress]) -> Vec<HostAddress> {
        Vec::new()
    }
}
pub fn open(path: &Path) -> Result<Arc<NativeManager>, Box<dyn std::error::Error>> {
    let root = if path.exists() {
        PrivateDirectory::open(path)?
    } else {
        let parent = path.parent().ok_or("state directory needs a parent")?;
        let name = path
            .file_name()
            .and_then(|v| v.to_str())
            .ok_or("invalid state directory name")?;
        PrivateDirectory::create(parent, name)?
    };
    Ok(NativeManager::open(root, Arc::new(ProbeHost))?)
}
