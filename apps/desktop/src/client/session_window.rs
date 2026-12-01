use super::{ManagementPanel, Reply};
use std::{collections::HashSet, process::Stdio};

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(super) struct ViewerKey {
    pub(super) device_id: String,
    pub(super) output: Option<String>,
}

fn missing_outputs(
    device_id: &str,
    outputs: Vec<String>,
    viewers: &HashSet<ViewerKey>,
) -> Vec<ViewerKey> {
    // The default stream reserves the same host slot as the first named output.
    let default_open = viewers.contains(&ViewerKey {
        device_id: device_id.to_owned(),
        output: None,
    });
    outputs
        .into_iter()
        .skip(usize::from(default_open))
        .map(|output| ViewerKey {
            device_id: device_id.to_owned(),
            output: Some(output),
        })
        .filter(|key| !viewers.contains(key))
        .collect()
}

impl ManagementPanel {
    pub(super) fn has_viewer(&self, device_id: &str) -> bool {
        self.viewers.iter().any(|key| key.device_id == device_id)
    }

    pub(super) fn open_viewer(&mut self, device_id: String, endpoint: Option<String>) {
        self.spawn_viewer(
            ViewerKey {
                device_id,
                output: None,
            },
            endpoint,
        );
    }

    pub(super) fn request_outputs(&mut self, device_id: String, endpoint: Option<String>) {
        self.output_query = Some(device_id.clone());
        let sender = self.sender.clone();
        let wake = self.wake.clone();
        self.runtime.spawn(async move {
            let result = librustdesk::gpui_session::remote_outputs(&device_id, endpoint.as_deref())
                .await
                .map_err(|error| error.to_string());
            let _ = sender.send(Reply::Outputs(device_id, endpoint, result));
            wake.notify_one();
        });
    }

    pub(super) fn open_outputs(
        &mut self,
        device_id: String,
        endpoint: Option<String>,
        outputs: Vec<String>,
    ) {
        if self.connectable_status().is_none() {
            return;
        }
        if outputs.is_empty() {
            self.notice = "被控端没有可用屏幕。".into();
            return;
        }
        let windows = missing_outputs(&device_id, outputs, &self.viewers);
        self.notice = if windows.is_empty() {
            "被控端的所有可用屏幕均已打开。".into()
        } else {
            String::new()
        };
        for key in windows {
            self.spawn_viewer(key, endpoint.clone());
        }
    }

    fn spawn_viewer(&mut self, key: ViewerKey, endpoint: Option<String>) {
        if !self.viewers.insert(key.clone()) {
            return;
        }
        let sender = self.sender.clone();
        let wake = self.wake.clone();
        self.runtime.spawn(async move {
            let launch = async {
                let mut command = tokio::process::Command::new(std::env::current_exe()?);
                command
                    .arg("--session-window")
                    .arg(&key.device_id)
                    .stdin(Stdio::null());
                if let Some(endpoint) = endpoint {
                    command.arg("--endpoint").arg(endpoint);
                }
                if let Some(output) = &key.output {
                    command.arg("--output").arg(output);
                }
                let status = command.spawn()?.wait().await?;
                if !status.success() {
                    return Err(std::io::Error::other(format!(
                        "Session window exited with {status}"
                    )));
                }
                Ok(())
            };
            let result = launch
                .await
                .map_err(|error: std::io::Error| error.to_string());
            let _ = sender.send(Reply::ViewerClosed(key, result));
            wake.notify_one();
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expansion_opens_all_remote_outputs_and_only_reopens_missing_windows() {
        let outputs = || ["eDP-1", "DP-1", "DP-2"].map(str::to_owned).to_vec();
        let key = |output: Option<&str>| ViewerKey {
            device_id: "host".into(),
            output: output.map(str::to_owned),
        };
        let mut viewers = HashSet::new();
        assert_eq!(
            missing_outputs("host", outputs(), &viewers),
            [key(Some("eDP-1")), key(Some("DP-1")), key(Some("DP-2"))]
        );
        viewers.extend([key(None), key(Some("DP-1"))]);
        assert_eq!(
            missing_outputs("host", outputs(), &viewers),
            [key(Some("DP-2"))]
        );
        viewers.remove(&key(Some("DP-1")));
        assert_eq!(
            missing_outputs("host", outputs(), &viewers),
            [key(Some("DP-1")), key(Some("DP-2"))]
        );
    }
}
