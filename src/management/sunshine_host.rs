use ::sunshine_host::{Admin, identity::Identity};
use hbb_common::{
    ResultType,
    anyhow::Context,
    bail, log,
    tokio::{
        self,
        sync::{Semaphore, SemaphorePermit, mpsc},
    },
};
use native_management::private_fs::{self, PrivateDirectory};
use native_management::session::{MAX_SUNSHINE_OUTPUTS, is_valid_sunshine_output};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    net::{Ipv4Addr, SocketAddr},
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, OnceLock},
    time::Duration,
};
use uuid::Uuid;
use zeroize::Zeroizing;

const BASE_PORT: u16 = 47989;
const PORT_STRIDE: u16 = 32;
const ADMIN_USER: &str = "xscc-owner";
const PROFILE_NAME: &str = "sunshine";
const IDENTITY_FILE: &str = "device-identity.json";
const PASSWORD_FILE: &str = "admin-password";
const CAPTURE_FILE: &str = "capture.json";
const OUTPUTS_FILE: &str = "outputs.json";
const STARTUP_TIMEOUT: Duration = Duration::from_secs(15);

pub(crate) struct Host {
    pub admin: tokio::sync::Mutex<Admin>,
    pub certificate_pem: String,
    pub https_port: u16,
    pub rtsp_port: u16,
    pub outputs: Vec<String>,
}

struct Running {
    child: tokio::process::Child,
    host: Arc<Host>,
    output: Option<String>,
    _owner_lock: File,
    #[cfg(windows)]
    _child_job: std::os::windows::io::OwnedHandle,
}

pub(crate) struct StreamReservation {
    slot: usize,
    _permit: SemaphorePermit<'static>,
}

enum OutputRequest {
    Inspect,
    Stream {
        output: Option<String>,
        reservation: Arc<StreamReservation>,
    },
}

enum Request {
    Ready {
        output: OutputRequest,
        reply: tokio::sync::oneshot::Sender<ResultType<Arc<Host>>>,
    },
    Stop(tokio::sync::oneshot::Sender<()>),
}

struct OutputSlot {
    owner: OnceLock<mpsc::Sender<Request>>,
    stream: Semaphore,
}

struct Outputs {
    layout: Semaphore,
    slots: [OutputSlot; MAX_SUNSHINE_OUTPUTS],
}

impl Outputs {
    const fn new() -> Self {
        Self {
            layout: Semaphore::const_new(MAX_SUNSHINE_OUTPUTS),
            slots: [const {
                OutputSlot {
                    owner: OnceLock::new(),
                    stream: Semaphore::const_new(1),
                }
            }; MAX_SUNSHINE_OUTPUTS],
        }
    }

    // Keep lookup and stream reservation on the same layout while allowing other slots to start.
    async fn inspect_layout(&self) -> SemaphorePermit<'_> {
        self.layout
            .acquire()
            .await
            .expect("layout semaphore is never closed")
    }

    async fn change_layout(&self) -> SemaphorePermit<'_> {
        self.layout
            .acquire_many(MAX_SUNSHINE_OUTPUTS as u32)
            .await
            .expect("layout semaphore is never closed")
    }

    fn active_session_count(&self) -> usize {
        self.slots
            .iter()
            .filter(|slot| slot.stream.available_permits() == 0)
            .count()
    }

    #[cfg(any(test, windows, target_os = "macos"))]
    async fn idle_layout(&self) -> ResultType<SemaphorePermit<'_>> {
        let layout = self.change_layout().await;
        if self.active_session_count() != 0 {
            bail!("请先断开远程会话，再修改虚拟显示器。");
        }
        Ok(layout)
    }
}

static OUTPUTS: Outputs = Outputs::new();

pub(crate) async fn ready() -> ResultType<Arc<Host>> {
    let _layout = OUTPUTS.inspect_layout().await;
    ready_output(OutputRequest::Inspect).await
}

pub(crate) fn active_session_count() -> usize {
    OUTPUTS.active_session_count()
}

#[cfg(any(windows, target_os = "macos"))]
pub(super) async fn configure_outputs<T: Send + 'static>(
    configure: impl FnOnce() -> ResultType<T> + Send + 'static,
) -> ResultType<T> {
    let layout = OUTPUTS.idle_layout().await?;
    stop_processes().await;
    tokio::task::spawn_blocking(move || {
        // The caller can close while the system is applying the display change.
        let _layout = layout;
        configure()
    })
    .await?
}

pub(crate) async fn reserve_output(
    output: Option<String>,
) -> ResultType<(Arc<Host>, Arc<StreamReservation>)> {
    let _layout = OUTPUTS.inspect_layout().await;
    let slot = match output.as_deref() {
        Some(name) => ready_output(OutputRequest::Inspect)
            .await?
            .outputs
            .iter()
            .position(|available| available == name)
            .context("The requested remote display is unavailable")?,
        None => 0,
    };
    let permit = OUTPUTS.slots[slot]
        .stream
        .try_acquire()
        .context("This display is already being streamed")?;
    let reservation = Arc::new(StreamReservation {
        slot,
        _permit: permit,
    });
    let host = ready_output(OutputRequest::Stream {
        // The first Sunshine process captures its default display.
        output: if slot == 0 { None } else { output.clone() },
        reservation: Arc::clone(&reservation),
    })
    .await?;
    if slot == 0 && output.is_some() && host.outputs.first() != output.as_ref() {
        bail!("The requested remote display changed during connection");
    }
    Ok((host, reservation))
}

async fn ready_output(output: OutputRequest) -> ResultType<Arc<Host>> {
    let slot = match &output {
        OutputRequest::Inspect => 0,
        OutputRequest::Stream { reservation, .. } => reservation.slot,
    };
    let owner = OUTPUTS.slots[slot].owner.get_or_init(|| {
        let (requests, receiver) = mpsc::channel(16);
        tokio::spawn(serve(slot, receiver));
        requests
    });
    let (reply, result) = tokio::sync::oneshot::channel();
    owner
        .send(Request::Ready { output, reply })
        .await
        .map_err(|_| hbb_common::anyhow::anyhow!("Managed Sunshine owner stopped"))?;
    result.await.context("Managed Sunshine owner stopped")?
}

pub(crate) async fn stop() {
    let _layout = OUTPUTS.change_layout().await;
    stop_processes().await;
}

async fn stop_processes() {
    let mut stopping = tokio::task::JoinSet::new();
    for owner in OUTPUTS.slots.iter().filter_map(|slot| slot.owner.get()) {
        stopping.spawn(async move {
            let (reply, result) = tokio::sync::oneshot::channel();
            if owner.send(Request::Stop(reply)).await.is_ok() {
                let _ = result.await;
            }
        });
    }
    while stopping.join_next().await.is_some() {}
}

async fn serve(slot: usize, mut requests: mpsc::Receiver<Request>) {
    let mut running = None;
    while let Some(request) = requests.recv().await {
        match request {
            Request::Ready { output, reply } => {
                let _ = reply.send(ensure_running(&mut running, slot, output).await);
            }
            Request::Stop(reply) => {
                if let Some(process) = running.take() {
                    process.stop().await;
                }
                let _ = reply.send(());
            }
        }
    }
    if let Some(process) = running.take() {
        process.stop().await;
    }
}

async fn ensure_running(
    running: &mut Option<Running>,
    slot: usize,
    output: OutputRequest,
) -> ResultType<Arc<Host>> {
    let (output, reservation) = match output {
        OutputRequest::Inspect => (None, None),
        OutputRequest::Stream {
            output,
            reservation,
        } => (output, Some(reservation)),
    };
    if let Some(previous) = running {
        match previous.child.try_wait()? {
            None if previous.output == output => return Ok(Arc::clone(&previous.host)),
            None => {}
            Some(status) => log::warn!("Managed Sunshine exited with {status}"),
        }
    }
    if reservation.is_none() && OUTPUTS.slots[slot].stream.available_permits() == 0 {
        bail!("The previous stream is still closing");
    }
    if let Some(previous) = running.take() {
        previous.stop().await;
    }
    let started = Running::start(slot, output).await?;
    let host = Arc::clone(&started.host);
    *running = Some(started);
    Ok(host)
}

impl Running {
    async fn start(slot: usize, output: Option<String>) -> ResultType<Self> {
        let executable = sunshine_executable()?;
        let base_port = BASE_PORT + PORT_STRIDE * slot as u16;
        let output_name = output.clone().unwrap_or_default();
        let profile = tokio::task::spawn_blocking(move || {
            let root = private_fs::desktop_directory(true)?;
            let name = if slot == 0 {
                PROFILE_NAME.to_owned()
            } else {
                format!("{PROFILE_NAME}-{slot}")
            };
            Profile::prepare(root.child(&name)?, base_port, &output_name)
        })
        .await??;
        Self::start_profile(&executable, profile, base_port, output).await
    }

    async fn start_profile(
        executable: &Path,
        profile: Profile,
        base_port: u16,
        output: Option<String>,
    ) -> ResultType<Self> {
        let executable_dir = executable
            .parent()
            .context("Sunshine has no binary directory")?;
        let mut command = tokio::process::Command::new(executable);
        command
            .arg("--managed-host")
            .current_dir(executable_dir)
            .env("SUNSHINE_PROFILE", profile.directory.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        #[cfg(windows)]
        command.creation_flags(winapi::um::winbase::CREATE_NO_WINDOW);
        let mut child = command
            .spawn()
            .context("Could not start embedded Sunshine")?;
        #[cfg(windows)]
        let child_job = terminate_on_windows_owner_exit(&child)?;

        let admin = tokio::time::timeout(STARTUP_TIMEOUT, async {
            loop {
                if let Some(status) = child.try_wait()? {
                    bail!("Embedded Sunshine exited during startup: {status}");
                }
                let result = Admin::connect(
                    SocketAddr::from((Ipv4Addr::LOCALHOST, base_port + 1)),
                    profile.identity.certificate_der(),
                    ADMIN_USER.to_owned(),
                    profile.password.clone(),
                )
                .await;
                match result {
                    Ok(admin) => return Ok::<_, hbb_common::anyhow::Error>(admin),
                    Err(::sunshine_host::Error::Request(error)) if error.is_connect() => {
                        tokio::time::sleep(Duration::from_millis(150)).await;
                    }
                    Err(error) => return Err(error.into()),
                }
            }
        })
        .await
        .with_context(|| {
            format!(
                "Embedded Sunshine did not start; see {}",
                profile.directory.path().join("sunshine.log").display()
            )
        })??;
        let outputs = if output.is_none() {
            read_outputs(&profile.directory)?
        } else {
            Vec::new()
        };
        Ok(Self {
            child,
            host: Arc::new(Host {
                admin: tokio::sync::Mutex::new(admin),
                certificate_pem: profile.identity.certificate_pem().to_owned(),
                https_port: base_port - 5,
                rtsp_port: base_port + 21,
                outputs,
            }),
            output,
            _owner_lock: profile.owner_lock,
            #[cfg(windows)]
            _child_job: child_job,
        })
    }

    async fn stop(mut self) {
        // EOF asks the embedded process to restore the display and exit. Killing it is a fallback.
        drop(self.child.stdin.take());
        if !matches!(
            tokio::time::timeout(Duration::from_secs(5), self.child.wait()).await,
            Ok(Ok(_))
        ) {
            if let Err(error) = self.child.kill().await {
                log::warn!("Could not stop embedded Sunshine: {error}");
            }
        }
    }
}

#[cfg(windows)]
fn terminate_on_windows_owner_exit(
    child: &tokio::process::Child,
) -> ResultType<std::os::windows::io::OwnedHandle> {
    use std::{mem::size_of_val, os::windows::io::FromRawHandle};
    use windows::Win32::{
        Foundation::HANDLE,
        System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
            SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        },
    };

    let process = child
        .raw_handle()
        .context("Embedded Sunshine exited before setup")?;
    // The handle belongs to the host. Windows closes it even if the host is terminated
    // during capture initialization, before Sunshine can respond to its owner pipe.
    unsafe {
        let handle = CreateJobObjectW(None, None)?;
        let job = std::os::windows::io::OwnedHandle::from_raw_handle(handle.0);
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        SetInformationJobObject(
            handle,
            JobObjectExtendedLimitInformation,
            std::ptr::from_ref(&limits).cast(),
            size_of_val(&limits) as u32,
        )?;
        AssignProcessToJobObject(handle, HANDLE(process))
            .context("Could not attach embedded Sunshine to its Windows host process")?;
        Ok(job)
    }
}

struct Profile {
    directory: PrivateDirectory,
    owner_lock: File,
    identity: Identity,
    password: Zeroizing<String>,
}

#[derive(Deserialize)]
struct StoredIdentity {
    certificate: String,
    key: String,
}

#[derive(Serialize)]
struct IdentityView<'a> {
    certificate: &'a str,
    key: &'a str,
}

impl Profile {
    fn prepare(directory: PrivateDirectory, base_port: u16, output_name: &str) -> ResultType<Self> {
        let owner_lock = directory.lock("host.lock")?;
        let identity = match directory.read(IDENTITY_FILE, 32 * 1024)? {
            Some(encoded) => {
                let StoredIdentity { certificate, key } = serde_json::from_slice(&encoded)?;
                Identity::from_pem(certificate, Zeroizing::new(key))?
            }
            None => {
                let identity = Identity::generate()?;
                let encoded = Zeroizing::new(serde_json::to_vec(&IdentityView {
                    certificate: identity.certificate_pem(),
                    key: identity.private_key_pem(),
                })?);
                directory.write(IDENTITY_FILE, &encoded, true)?;
                identity
            }
        };
        let password = match directory.read(PASSWORD_FILE, 64)? {
            Some(password) => {
                let password = Zeroizing::new(std::str::from_utf8(&password)?.to_owned());
                if password.len() != 64 || !password.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                    bail!("Invalid embedded Sunshine admin credentials");
                }
                password
            }
            None => {
                let password = Zeroizing::new(format!(
                    "{}{}",
                    Uuid::new_v4().simple(),
                    Uuid::new_v4().simple()
                ));
                directory.write(PASSWORD_FILE, password.as_bytes(), true)?;
                password
            }
        };
        directory.write(
            "host-cert.pem",
            identity.certificate_pem().as_bytes(),
            false,
        )?;
        directory.write("host-key.pem", identity.private_key_pem().as_bytes(), false)?;
        let salt = Uuid::new_v4().simple().to_string();
        let mut hash = Sha256::new();
        hash.update(password.as_bytes());
        hash.update(salt.as_bytes());
        let mut hash = hash.finalize();
        // Sunshine stores its existing SHA-256 password hash as uppercase reverse byte notation.
        hash.reverse();
        let admin = serde_json::to_vec(&serde_json::json!({
            "username": ADMIN_USER,
            "password": hex::encode_upper(hash),
            "salt": salt,
        }))?;
        directory.write("admin.json", &admin, false)?;
        let capture = serde_json::to_vec(
            &serde_json::json!({ "base_port": base_port, "output_name": output_name }),
        )?;
        directory.write(CAPTURE_FILE, &capture, false)?;
        directory.write(OUTPUTS_FILE, b"[]", false)?;
        Ok(Self {
            directory,
            owner_lock,
            identity,
            password,
        })
    }
}

fn read_outputs(directory: &PrivateDirectory) -> ResultType<Vec<String>> {
    let bytes = directory
        .read(OUTPUTS_FILE, 16 * 1024)?
        .context("Missing Sunshine output list")?;
    let mut names = Vec::new();
    for name in serde_json::from_slice::<Vec<String>>(&bytes)? {
        if is_valid_sunshine_output(&name) && !names.contains(&name) {
            names.push(name);
            if names.len() == MAX_SUNSHINE_OUTPUTS {
                break;
            }
        }
    }
    Ok(names)
}

fn sunshine_executable() -> ResultType<PathBuf> {
    #[cfg(debug_assertions)]
    if let Some(path) = std::env::var_os("HANDY_DESK_SUNSHINE") {
        return Ok(PathBuf::from(path)
            .canonicalize()
            .context("Invalid HANDY_DESK_SUNSHINE executable")?);
    }
    let executable = std::env::current_exe()?;
    let bin = executable
        .parent()
        .context("Handy Desk has no application directory")?;
    #[cfg(target_os = "macos")]
    let sunshine = bin
        .parent()
        .context("Handy Desk has no application bundle")?
        .join("Helpers/Sunshine.app/Contents/MacOS/Sunshine");
    #[cfg(windows)]
    let sunshine = bin.join("sunshine/sunshine.exe");
    #[cfg(not(any(windows, target_os = "macos")))]
    let sunshine = bin.join("sunshine/sunshine");
    if sunshine.is_file() {
        Ok(sunshine)
    } else {
        bail!(
            "Embedded Sunshine executable is missing: {}",
            sunshine.display()
        )
    }
}

#[cfg(test)]
mod display_change_tests {
    use super::*;

    #[tokio::test]
    async fn display_changes_wait_for_output_lookup_and_require_idle_streams() {
        let outputs = Outputs::new();
        let lookup = outputs.inspect_layout().await;
        assert!(
            tokio::time::timeout(Duration::ZERO, outputs.idle_layout())
                .await
                .is_err()
        );
        let stream = outputs.slots[0].stream.try_acquire().unwrap();
        drop(lookup);
        assert!(outputs.idle_layout().await.is_err());
        assert_eq!(outputs.active_session_count(), 1);

        drop(stream);
        let layout = outputs.idle_layout().await.unwrap();
        assert_eq!(outputs.active_session_count(), 0);
        assert!(
            tokio::time::timeout(Duration::ZERO, outputs.inspect_layout())
                .await
                .is_err()
        );
        drop(layout);
        let _lookup = outputs.inspect_layout().await;
    }
}

#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;

    #[tokio::test]
    async fn host_job_stops_the_child_when_its_owner_releases_it() -> ResultType<()> {
        let mut child = tokio::process::Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "Start-Sleep -Seconds 30",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(winapi::um::winbase::CREATE_NO_WINDOW)
            .kill_on_drop(true)
            .spawn()?;
        let job = terminate_on_windows_owner_exit(&child)?;
        assert!(child.try_wait()?.is_none());
        drop(job);
        tokio::time::timeout(Duration::from_secs(5), child.wait()).await??;
        Ok(())
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::DirBuilderExt;

    #[test]
    fn streaming_outputs_have_independent_profiles() {
        let temporary = std::env::temp_dir().join(format!("handy-outputs-{}", Uuid::new_v4()));
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&temporary)
            .unwrap();
        let primary = PrivateDirectory::create(&temporary, "primary").unwrap();
        let secondary = PrivateDirectory::create(&temporary, "secondary").unwrap();
        let first = Profile::prepare(primary.clone(), BASE_PORT, "").unwrap();
        let second = Profile::prepare(secondary.clone(), BASE_PORT + PORT_STRIDE, "DP-2").unwrap();
        assert_ne!(
            first.identity.certificate_pem(),
            second.identity.certificate_pem()
        );

        let options = secondary.read(CAPTURE_FILE, 1024).unwrap().unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&options).unwrap(),
            serde_json::json!({ "base_port": BASE_PORT + PORT_STRIDE, "output_name": "DP-2" })
        );
        primary
            .write(OUTPUTS_FILE, br#"["eDP-1","DP-2","eDP-1"]"#, false)
            .unwrap();
        assert_eq!(read_outputs(&primary).unwrap(), ["eDP-1", "DP-2"]);
        assert!(read_outputs(&secondary).unwrap().is_empty());
        drop((first, second));
        std::fs::remove_dir_all(temporary).unwrap();
    }
}
