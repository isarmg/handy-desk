use async_trait::async_trait;
use device_management::{
    host::{HostError, RustDeskHost},
    protocol::{DiagnosticSnapshot, HostAddress},
};
use native_management::{
    enrollment::EnrollmentError,
    manager::{Error as ManagementError, NativeHost, NativeManager, Status},
    private_fs::PrivateDirectory,
};
use std::{path::PathBuf, sync::Arc, time::Duration};
use tokio::sync::{Notify, mpsc, watch};

pub enum Command {
    SignIn {
        server: String,
        username: String,
        password: String,
    },
    Resume,
    Refresh,
    Unbind,
    ForgetLocal,
}

pub enum Event {
    Opened(Status),
    #[cfg(all(
        any(target_os = "ios", target_os = "android"),
        feature = "mobile-session"
    ))]
    SessionReady(Arc<NativeManager>),
    Status(Status),
    Action(Result<(), String>),
    SignedIn(Result<(), String>),
    Lifecycle(Result<(), String>),
    Failed(String),
}

struct Controller;
#[async_trait]
impl RustDeskHost for Controller {
    async fn diagnostics(&self) -> Result<DiagnosticSnapshot, HostError> {
        Ok(DiagnosticSnapshot::awaiting_integration())
    }
}
#[async_trait]
impl NativeHost for Controller {
    fn identity(&self) -> native_management::identity::ApplicationIdentity {
        native_management::identity::ApplicationIdentity {
            backend: device_management::protocol::Backend::Rustdesk,
            role: device_management::protocol::InstanceRole::Controller,
        }
    }
    async fn addresses(&self, _: &[HostAddress]) -> Vec<HostAddress> {
        Vec::new()
    }
}

#[cfg(target_os = "ios")]
pub fn application_directory() -> Result<PathBuf, String> {
    use objc2_foundation::{NSFileManager, NSSearchPathDirectory, NSSearchPathDomainMask};
    let url = NSFileManager::defaultManager()
        .URLForDirectory_inDomain_appropriateForURL_create_error(
            NSSearchPathDirectory::ApplicationSupportDirectory,
            NSSearchPathDomainMask::UserDomainMask,
            None,
            true,
        )
        .map_err(|error| format!("Application Support unavailable: {error}"))?;
    let path = url.path().ok_or("Application Support path unavailable")?;
    Ok(PathBuf::from(path.to_string()))
}

#[cfg(not(target_os = "ios"))]
pub fn application_directory() -> Result<PathBuf, String> {
    Err("This management preview is packaged for iOS and iPadOS only".into())
}

fn open(directory: PathBuf) -> Result<Arc<NativeManager>, String> {
    let root = PrivateDirectory::create(&directory, "handy-desk-management")
        .map_err(|error| format!("Private management directory unavailable: {error}"))?;
    let manager = NativeManager::open(root, Arc::new(Controller))
        .map_err(|error| format!("Management store initialization failed: {error}"))?;
    #[cfg(all(
        any(target_os = "ios", target_os = "android"),
        feature = "mobile-session"
    ))]
    librustdesk::platform::gpui_mobile::initialize(&directory, manager.clone())
        .map_err(|error| format!("Remote session initialization failed: {error}"))?;
    #[cfg(target_os = "android")]
    log::info!("Handy Desk protected management storage ready");
    Ok(manager)
}

pub async fn run(
    directory: Result<PathBuf, String>,
    mut commands: mpsc::Receiver<Command>,
    mut lifecycle: watch::Receiver<bool>,
    events: std::sync::mpsc::Sender<Event>,
    wake: Arc<Notify>,
) {
    let publish = |event| {
        let sent = events.send(event).is_ok();
        wake.notify_one();
        sent
    };
    let manager = match directory {
        Ok(directory) => tokio::task::spawn_blocking(move || open(directory))
            .await
            .map_err(|error| error.to_string())
            .and_then(|result| result),
        Err(error) => Err(error),
    };
    let manager = match manager {
        Ok(manager) => manager,
        Err(error) => {
            publish(Event::Failed(error));
            return;
        }
    };
    #[cfg(all(
        any(target_os = "ios", target_os = "android"),
        feature = "mobile-session"
    ))]
    publish(Event::SessionReady(manager.clone()));
    let mut last_status = manager.status();
    publish(Event::Opened(last_status.clone()));
    let mut active = *lifecycle.borrow_and_update();
    if active {
        publish(Event::Lifecycle(
            manager.resume().await.map_err(|error| error.to_string()),
        ));
    }
    let mut publish_status = |force: bool| {
        let status = manager.status();
        if !force && status == last_status {
            return true;
        }
        last_status = status.clone();
        publish(Event::Status(status))
    };
    let mut timer = tokio::time::interval(Duration::from_secs(2));
    loop {
        tokio::select! {
            biased;
            changed = lifecycle.changed() => {
                if changed.is_err() { break; }
                let next = *lifecycle.borrow_and_update();
                if next == active {
                    // A coalesced background/active pair still cleared the view's peers.
                    if next && !publish_status(true) { break; }
                    continue;
                }
                active = next;
                let result = if active { manager.resume().await } else { manager.shutdown().await };
                publish_status(false);
                if !publish(Event::Lifecycle(result.map_err(|error| error.to_string()))) { break; }
            }
            command = commands.recv() => {
                let Some(command) = command else { break };
                let signing_in = matches!(command, Command::SignIn { .. });
                let refreshing = matches!(command, Command::Refresh);
                let result = match command {
                    Command::SignIn { server, username, password } if active => {
                        let name = if cfg!(target_os = "android") { "Android" } else { "iPhone / iPad" };
                        manager.sign_in(&server, &username, password, name, Vec::new()).await
                    }
                    Command::Resume if active => manager.resume().await,
                    Command::Refresh if active => Ok(()),
                    Command::Unbind if active => manager.unbind().await,
                    Command::ForgetLocal if active => manager.forget_local_binding().await,
                    _ => {
                        publish(Event::Action(Err("应用在后台，操作未执行".into())));
                        continue;
                    }
                };
                publish_status(refreshing);
                let result = result.map_err(|error| match error {
                    ManagementError::Denied if signing_in => {
                        "请先退出此设备上的当前账号。".into()
                    }
                    ManagementError::Enrollment(EnrollmentError::Unauthorized) if signing_in => {
                        "账号或密码不正确。".into()
                    }
                    error => error.to_string(),
                });
                if !publish(if signing_in { Event::SignedIn(result) } else { Event::Action(result) }) {
                    break;
                }
            }
            _ = timer.tick(), if active => {
                if !publish_status(false) { break; }
            }
        }
    }
    if let Err(error) = manager.shutdown().await {
        eprintln!("Management shutdown failed: {error}");
    }
}

#[cfg(test)]
#[path = "../../../src/management/gpui_android_owner.rs"]
mod android_session_owner;

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn android_session_owner_releases_private_directory_on_activity_drop() {
        let temporary = tempfile::tempdir().unwrap();
        let manager = NativeManager::open(
            PrivateDirectory::create(temporary.path(), "handy-desk-management").unwrap(),
            Arc::new(Controller),
        )
        .unwrap();
        android_session_owner::attach(&manager).unwrap();
        assert!(Arc::ptr_eq(
            &manager,
            &android_session_owner::get().unwrap()
        ));
        let other_directory = tempfile::tempdir().unwrap();
        let other = NativeManager::open(
            PrivateDirectory::create(other_directory.path(), "handy-desk-management").unwrap(),
            Arc::new(Controller),
        )
        .unwrap();
        assert!(android_session_owner::attach(&other).is_err());
        assert!(Arc::ptr_eq(
            &manager,
            &android_session_owner::get().unwrap()
        ));
        drop(other);
        assert!(
            NativeManager::open(
                PrivateDirectory::create(temporary.path(), "handy-desk-management").unwrap(),
                Arc::new(Controller),
            )
            .is_err()
        );
        manager.shutdown().await.unwrap();
        drop(manager);
        assert!(android_session_owner::get().is_err());
        let reopened = NativeManager::open(
            PrivateDirectory::create(temporary.path(), "handy-desk-management").unwrap(),
            Arc::new(Controller),
        )
        .unwrap();
        android_session_owner::attach(&reopened).unwrap();
        assert!(Arc::ptr_eq(
            &reopened,
            &android_session_owner::get().unwrap()
        ));
        reopened.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn reopening_preserves_installation_identity_and_single_owner() {
        let temporary = tempfile::tempdir().unwrap();
        let manager = open(temporary.path().to_owned()).unwrap();
        let path = temporary
            .path()
            .join("handy-desk-management/installation.uuid");
        let identity = std::fs::read(&path).unwrap();
        assert!(open(temporary.path().to_owned()).is_err());
        manager.shutdown().await.unwrap();
        drop(manager);
        let manager = open(temporary.path().to_owned()).unwrap();
        assert_eq!(identity, std::fs::read(path).unwrap());
        assert!(!manager.status().configured);
    }

    #[tokio::test]
    async fn invalid_login_does_not_persist_configuration() {
        let temporary = tempfile::tempdir().unwrap();
        let manager = open(temporary.path().to_owned()).unwrap();
        assert!(
            manager
                .sign_in(
                    "http://example.invalid",
                    "account",
                    "password".into(),
                    "Android",
                    vec![]
                )
                .await
                .is_err()
        );
        assert!(!manager.status().configured);
        manager.unbind().await.unwrap();
        assert!(manager.status().binding.is_none());
        assert!(manager.status().peers.is_empty());
    }

    #[tokio::test]
    async fn unchanged_status_is_republished_only_on_foreground_or_refresh() {
        let temporary = tempfile::tempdir().unwrap();
        let (commands, receiver) = mpsc::channel(1);
        let (lifecycle, phases) = watch::channel(true);
        let (events, replies) = std::sync::mpsc::channel();
        let wake = Arc::new(Notify::new());
        let worker = tokio::spawn(run(
            Ok(temporary.path().to_owned()),
            receiver,
            phases,
            events,
            wake.clone(),
        ));
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                wake.notified().await;
                if replies
                    .try_iter()
                    .any(|event| matches!(event, Event::Lifecycle(_)))
                {
                    break;
                }
            }
        })
        .await
        .unwrap();
        tokio::time::sleep(Duration::from_millis(2100)).await;
        assert!(
            !replies
                .try_iter()
                .any(|event| matches!(event, Event::Status(_)))
        );
        let mut republished = [false; 2];
        for (index, received) in republished.iter_mut().enumerate() {
            if index == 0 {
                lifecycle.send_replace(false);
                lifecycle.send_replace(true);
            } else {
                commands.send(Command::Refresh).await.unwrap();
            }
            *received = tokio::time::timeout(Duration::from_secs(1), async {
                loop {
                    wake.notified().await;
                    if replies
                        .try_iter()
                        .any(|event| matches!(event, Event::Status(_)))
                    {
                        break;
                    }
                }
            })
            .await
            .is_ok();
        }
        drop(commands);
        drop(lifecycle);
        tokio::time::timeout(Duration::from_secs(5), worker)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(republished, [true, true], "foreground, then manual refresh");
    }

    #[tokio::test]
    async fn latest_background_state_rejects_queued_user_operation() {
        for command in [Command::Resume, Command::Refresh, Command::ForgetLocal] {
            let temporary = tempfile::tempdir().unwrap();
            let (commands, receiver) = mpsc::channel(1);
            let (lifecycle, phases) = watch::channel(true);
            lifecycle.send_replace(false);
            lifecycle.send_replace(true);
            lifecycle.send_replace(false);
            let (events, replies) = std::sync::mpsc::channel();
            let wake = Arc::new(Notify::new());
            commands.send(command).await.unwrap();
            let worker = tokio::spawn(run(
                Ok(temporary.path().to_owned()),
                receiver,
                phases,
                events,
                wake.clone(),
            ));
            let result = tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    wake.notified().await;
                    for event in replies.try_iter() {
                        if let Event::Action(result) = event {
                            return result;
                        }
                    }
                }
            })
            .await
            .unwrap();
            assert_eq!(result.unwrap_err(), "应用在后台，操作未执行");
            drop(commands);
            drop(lifecycle);
            tokio::time::timeout(Duration::from_secs(5), worker)
                .await
                .unwrap()
                .unwrap();
        }
    }
}
