use ::sunshine_host::{identity::Identity, Admin};
use hbb_common::{anyhow::Context, bail, log, tokio, ResultType};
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
use xscc_native_management::private_fs::{self, PrivateDirectory};
use zeroize::Zeroizing;

const BASE_PORT: u16 = 47989;
const HTTPS_PORT: u16 = BASE_PORT - 5;
const ADMIN_PORT: u16 = BASE_PORT + 1;
const RTSP_PORT: u16 = BASE_PORT + 21;
const ADMIN_USER: &str = "xscc-owner";
const PROFILE_NAME: &str = "sunshine";
const IDENTITY_FILE: &str = "device-identity.json";
const PASSWORD_FILE: &str = "admin-password";
const STARTUP_TIMEOUT: Duration = Duration::from_secs(15);

pub(crate) struct Host {
    pub admin: tokio::sync::Mutex<Admin>,
    pub certificate_pem: String,
    pub https_port: u16,
    pub rtsp_port: u16,
}

struct Running {
    child: tokio::process::Child,
    host: Arc<Host>,
    _owner_lock: File,
}

enum Request {
    Ready(tokio::sync::oneshot::Sender<ResultType<Arc<Host>>>),
    Stop(tokio::sync::oneshot::Sender<()>),
}

static OWNER: OnceLock<tokio::sync::mpsc::Sender<Request>> = OnceLock::new();

pub(crate) async fn ready() -> ResultType<Arc<Host>> {
    let owner = OWNER.get_or_init(|| {
        let (requests, receiver) = tokio::sync::mpsc::channel(16);
        tokio::spawn(serve(receiver));
        requests
    });
    let (reply, result) = tokio::sync::oneshot::channel();
    owner
        .send(Request::Ready(reply))
        .await
        .map_err(|_| hbb_common::anyhow::anyhow!("Managed Sunshine owner stopped"))?;
    result.await.context("Managed Sunshine owner stopped")?
}

pub(crate) async fn stop() {
    if let Some(owner) = OWNER.get() {
        let (reply, result) = tokio::sync::oneshot::channel();
        if owner.send(Request::Stop(reply)).await.is_ok() {
            let _ = result.await;
        }
    }
}

async fn serve(mut requests: tokio::sync::mpsc::Receiver<Request>) {
    let mut running: Option<Running> = None;
    while let Some(request) = requests.recv().await {
        match request {
            Request::Ready(reply) => {
                let _ = reply.send(ensure_running(&mut running).await);
            }
            Request::Stop(reply) => {
                if let Some(running) = running.take() {
                    running.stop().await;
                }
                let _ = reply.send(());
            }
        }
    }
    if let Some(running) = running.take() {
        running.stop().await;
    }
}

async fn ensure_running(running: &mut Option<Running>) -> ResultType<Arc<Host>> {
    if let Some(previous) = running {
        match previous.child.try_wait()? {
            None => return Ok(Arc::clone(&previous.host)),
            Some(status) => log::warn!("Managed Sunshine exited with {status}"),
        }
    }
    *running = None;
    let started = Running::start().await?;
    let host = Arc::clone(&started.host);
    *running = Some(started);
    Ok(host)
}

impl Running {
    async fn start() -> ResultType<Self> {
        let executable = sunshine_executable()?;
        let profile = tokio::task::spawn_blocking(|| {
            Profile::prepare(private_fs::desktop_directory(true)?.child(PROFILE_NAME)?)
        })
        .await??;
        Self::start_profile(&executable, profile).await
    }

    async fn start_profile(executable: &Path, profile: Profile) -> ResultType<Self> {
        let executable_dir = executable
            .parent()
            .context("Sunshine has no binary directory")?;
        let mut command = tokio::process::Command::new(executable);
        command
            .current_dir(executable_dir)
            .env("XSCC_SUNSHINE_PROFILE", profile.directory.path())
            .env("XSCC_SUNSHINE_LIFELINE", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        #[cfg(windows)]
        command.creation_flags(winapi::um::winbase::CREATE_NO_WINDOW);
        let mut child = command
            .spawn()
            .context("Could not start embedded Sunshine")?;

        let admin = tokio::time::timeout(STARTUP_TIMEOUT, async {
            loop {
                if let Some(status) = child.try_wait()? {
                    bail!("Embedded Sunshine exited during startup: {status}");
                }
                let result = Admin::connect(
                    SocketAddr::from((Ipv4Addr::LOCALHOST, ADMIN_PORT)),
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
        Ok(Self {
            child,
            host: Arc::new(Host {
                admin: tokio::sync::Mutex::new(admin),
                certificate_pem: profile.identity.certificate_pem().to_owned(),
                https_port: HTTPS_PORT,
                rtsp_port: RTSP_PORT,
            }),
            _owner_lock: profile.owner_lock,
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
    fn prepare(directory: PrivateDirectory) -> ResultType<Self> {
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
        let config = format!(
            "port = {BASE_PORT}\naddress_family = both\ncert = host-cert.pem\n\
             pkey = host-key.pem\nfile_state = clients.json\n\
             credentials_file = admin.json\nlog_path = sunshine.log\n"
        );
        directory.write("sunshine.conf", config.as_bytes(), false)?;
        Ok(Self {
            directory,
            owner_lock,
            identity,
            password,
        })
    }
}

fn sunshine_executable() -> ResultType<PathBuf> {
    #[cfg(debug_assertions)]
    if let Some(path) = std::env::var_os("XSCC_SUNSHINE") {
        return Ok(PathBuf::from(path)
            .canonicalize()
            .context("Invalid XSCC_SUNSHINE executable")?);
    }
    let xscc = std::env::current_exe()?;
    let bin = xscc.parent().context("XSCC has no application directory")?;
    #[cfg(target_os = "macos")]
    let sunshine = bin
        .parent()
        .context("XSCC has no application bundle")?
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
