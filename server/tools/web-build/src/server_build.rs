//! Source-bound native server builds with verified Vite assets.
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    fs,
    io::Read,
    path::{Path, PathBuf},
    process::{Command, ExitStatus, Stdio},
};

const TARGET: &str = "x86_64-unknown-linux-gnu";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    format: u8,
    web: WebConfig,
    rust: RustConfig,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WebConfig {
    directory: String,
    script: String,
    dist: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RustConfig {
    manifest: String,
    package: String,
    binary: String,
    source_revision_env: String,
}

// Member order is part of the existing canonical, binary-bound receipt format.
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Asset {
    path: String,
    content_type: String,
    size: u64,
    sha256: String,
}
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Inventory {
    format: String,
    files: Vec<Asset>,
}
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Identity {
    format: String,
    product: String,
    version: String,
    source_revision: String,
    target: String,
    web_assets_sha256: String,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    format: String,
    binary_sha256: String,
    inventory_sha256: String,
    identity_sha256: String,
    inventory: Inventory,
    identity: Identity,
}

fn digest(bytes: &[u8]) -> String {
    crate::inventory::sha(bytes)
}
fn sha(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}
fn revision(value: &str) -> bool {
    value.len() == 40
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}
fn name(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'))
}

fn path(root: &Path, relative: &str, allow_root: bool) -> Result<PathBuf> {
    if allow_root && relative == "." {
        return Ok(root.to_owned());
    }
    ensure!(
        crate::inventory::relative(Path::new(relative))? == relative,
        "Build path must be canonical and relative"
    );
    Ok(root.join(relative))
}

fn read(file: &Path, maximum: u64, single_link: bool) -> Result<Vec<u8>> {
    crate::inventory::physical(file)?;
    let before = fs::symlink_metadata(file)?;
    ensure!(
        before.is_file() && !before.file_type().is_symlink() && before.len() <= maximum,
        "Build artifact must be a bounded regular file: {}",
        file.display()
    );
    let mut handle = fs::File::open(file)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let opened = handle.metadata()?;
        ensure!(
            opened.ino() == before.ino() && opened.dev() == before.dev(),
            "Build artifact changed while opening"
        );
        ensure!(
            !single_link || opened.nlink() == 1,
            "Hard linked Web asset is forbidden: {}",
            file.display()
        );
    }
    #[cfg(not(unix))]
    let _ = single_link;
    let mut bytes = Vec::with_capacity(usize::try_from(before.len())?);
    (&mut handle).take(maximum + 1).read_to_end(&mut bytes)?;
    let after = handle.metadata()?;
    ensure!(
        bytes.len() as u64 == before.len()
            && after.len() == before.len()
            && after.modified()? == before.modified()?,
        "Build artifact changed while reading"
    );
    Ok(bytes)
}

fn private_receipt_directory() -> Result<tempfile::TempDir> {
    let mut builder = tempfile::Builder::new();
    builder.prefix("xssi-rust-web-build-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // tempfile 3.27 otherwise inherits the process umask. The foundation
        // deliberately requires an exact private 0700 receipt directory.
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    Ok(builder.tempdir()?)
}

fn capture(command: &mut Command, maximum: usize) -> Result<(ExitStatus, Vec<u8>)> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()?;
    let mut bytes = Vec::new();
    child
        .stdout
        .take()
        .context("Child stdout")?
        .take(maximum as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > maximum {
        let _ = child.kill();
        let _ = child.wait();
        bail!("Build command exceeded its output budget");
    }
    Ok((child.wait()?, bytes))
}

fn git(root: &Path, args: &[&str]) -> Result<String> {
    let (status, bytes) = capture(
        Command::new("git")
            .args(args)
            .env("GIT_NO_REPLACE_OBJECTS", "1")
            .env("GIT_TERMINAL_PROMPT", "0")
            .current_dir(root),
        4 * 1024 * 1024,
    )?;
    ensure!(status.success(), "Git exited with {status}");
    Ok(String::from_utf8(bytes)?.trim().to_owned())
}

fn verify_assets(inventory: &Inventory, dist: &Path, binary: &[u8]) -> Result<()> {
    ensure!(
        inventory.format == "web-assets-v1"
            && !inventory.files.is_empty()
            && inventory.files.len() <= 16384,
        "Invalid compiled Web inventory"
    );
    let mut actual: BTreeSet<_> = crate::inventory::walk(dist)?.into_iter().collect();
    let mut previous = "";
    for asset in &inventory.files {
        ensure!(
            asset.path.as_str() > previous && sha(&asset.sha256) && !asset.content_type.is_empty(),
            "Invalid compiled asset entry"
        );
        let source = path(dist, &asset.path, false)?;
        let bytes = read(&source, 32 * 1024 * 1024, true)?;
        ensure!(
            bytes.len() as u64 == asset.size
                && digest(&bytes) == asset.sha256
                && actual.remove(&source),
            "Compiled Web bytes differ: {}",
            asset.path
        );
        ensure!(
            memchr::memmem::find(binary, &bytes).is_some(),
            "Executable omitted compiled Web bytes: {}",
            asset.path
        );
        previous = &asset.path;
    }
    ensure!(
        actual.is_empty(),
        "Compiled executable inventory omitted Web output"
    );
    Ok(())
}

/// Verify an existing receipt without running the candidate executable.
pub fn verify(binary: &Path, dist: &Path, receipt_file: &Path) -> Result<()> {
    let encoded = read(receipt_file, 16 * 1024 * 1024, false)?;
    let receipt: Receipt = serde_json::from_slice(&encoded)?;
    ensure!(
        serde_json::to_vec(&receipt)? == encoded && receipt.format == "xssi-web-build-receipt-v1",
        "Receipt is not canonical current-format JSON"
    );
    ensure!(
        sha(&receipt.binary_sha256)
            && sha(&receipt.inventory_sha256)
            && sha(&receipt.identity_sha256),
        "Invalid receipt digest"
    );
    let inventory = serde_json::to_vec(&receipt.inventory)?;
    let identity = serde_json::to_vec(&receipt.identity)?;
    ensure!(
        digest(&inventory) == receipt.inventory_sha256
            && digest(&identity) == receipt.identity_sha256
            && receipt.identity.web_assets_sha256 == receipt.inventory_sha256,
        "Receipt metadata digest mismatch"
    );
    validate_identity(&receipt.identity)?;
    let bytes = read(binary, 1024 * 1024 * 1024, false)?;
    ensure!(
        digest(&bytes) == receipt.binary_sha256
            && memchr::memmem::find(&bytes, &inventory).is_some()
            && memchr::memmem::find(&bytes, receipt.inventory_sha256.as_bytes()).is_some(),
        "Executable differs from its binary-bound receipt"
    );
    verify_assets(&receipt.inventory, dist, &bytes)
}

fn validate_identity(identity: &Identity) -> Result<()> {
    ensure!(
        identity.format == "xssi-build-v1"
            && name(&identity.product)
            && identity.target == TARGET
            && sha(&identity.web_assets_sha256),
        "Invalid compiled build identity"
    );
    ensure!(
        identity.source_revision == "unbound" || revision(&identity.source_revision),
        "Invalid source revision"
    );
    ensure!(
        regex::Regex::new(r"^\d+\.\d+\.\d+(?:[-+][a-zA-Z0-9.-]+)?$")?.is_match(&identity.version),
        "Invalid product version"
    );
    Ok(())
}

fn verify_release_source(root: &Path, requested_revision: Option<&str>) -> Result<String> {
    let repository = Path::new(&git(root, &["rev-parse", "--show-toplevel"])?).canonicalize()?;
    let subtree = root
        .strip_prefix(&repository)
        .context("Product escapes its Git checkout")?;
    let current = git(&repository, &["rev-parse", "HEAD"])?;
    ensure!(
        revision(&current) && requested_revision.is_none_or(|value| value == current),
        "Requested release source differs from HEAD"
    );
    if !subtree.as_os_str().is_empty() {
        let subtree = crate::inventory::relative(subtree)?;
        ensure!(
            git(
                &repository,
                &["cat-file", "-t", &format!("{current}:{subtree}")]
            )? == "tree",
            "Product must be a committed Git subtree"
        );
    }
    ensure!(
        git(
            &repository,
            &["status", "--porcelain=v1", "--untracked-files=all"]
        )?
        .is_empty(),
        "Release requires clean source"
    );
    Ok(current)
}

/// Build frontend and backend, then bind the exact emitted resources to the executable.
pub fn build(
    options: &crate::Options,
    config_path: Option<&str>,
    mode: &str,
    web_only: bool,
    rust_only: bool,
    requested_revision: Option<&str>,
) -> Result<PathBuf> {
    ensure!(
        cfg!(all(
            target_os = "linux",
            target_arch = "x86_64",
            target_env = "gnu"
        )),
        "Native Server builds require Linux x86_64 GNU"
    );
    ensure!(
        matches!(mode, "development" | "release") && !(web_only && rust_only),
        "Invalid native build mode"
    );
    let root = &options.root;
    let config_file = path(root, config_path.unwrap_or("xcss-web-build.json"), false)?;
    let config: Config = serde_json::from_slice(&read(&config_file, 64 * 1024, false)?)?;
    ensure!(
        config.format == 1
            && name(&config.rust.package)
            && name(&config.rust.binary)
            && !config.web.script.is_empty()
            && config.web.dist == "dist",
        "Invalid Server build declaration"
    );
    let variable = &config.rust.source_revision_env;
    ensure!(
        (variable == "SOURCE_REVISION" || variable.ends_with("_SOURCE_REVISION"))
            && variable
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_'),
        "Invalid source identity environment name"
    );
    let web = path(root, &config.web.directory, true)?;
    let manifest = path(root, &config.rust.manifest, false)?;
    let default_dist = path(&web, &config.web.dist, false)?;
    let dist = crate::distribution(root, options.dist.as_deref().unwrap_or(&default_dist))?;
    let source = if mode == "release" {
        verify_release_source(root, requested_revision)?
    } else {
        ensure!(
            requested_revision.is_none_or(|v| v == "unbound"),
            "Development source must be unbound"
        );
        "unbound".into()
    };
    if !rust_only {
        crate::npm_build(
            &web,
            &config.web.script,
            &dist,
            &default_dist,
            options.offline,
        )?;
    }
    if web_only {
        if mode == "release" {
            verify_release_source(root, Some(&source))?;
        }
        return Ok(dist);
    }
    let receipt_directory = private_receipt_directory()?;
    let mut command = Command::new("cargo");
    command
        .arg(format!("+{}", crate::RUST))
        .args(["build", "--locked", "--manifest-path"])
        .arg(&manifest)
        .args([
            "--package",
            &config.rust.package,
            "--bin",
            &config.rust.binary,
            "--target",
            TARGET,
            "--message-format=json-render-diagnostics",
        ])
        .current_dir(root)
        .env("XCSS_WEB_DIST", &dist)
        .env(variable, &source)
        .env("XSSI_BUILD_RECEIPT_DIR", receipt_directory.path())
        .env("XSSI_BUILD_SOURCE_REVISION", &source);
    if mode == "release" {
        command.arg("--release");
    }
    if options.offline {
        command.arg("--offline");
    }
    if std::env::var_os("CARGO_BUILD_JOBS").is_none() {
        command.env("CARGO_BUILD_JOBS", "2");
    }
    if std::env::var_os("CARGO_PROFILE_DEV_DEBUG").is_none() {
        command.env("CARGO_PROFILE_DEV_DEBUG", "0");
    }
    let (status, output) = capture(&mut command, 64 * 1024 * 1024)?;
    let mut binaries = BTreeSet::new();
    for line in output
        .split(|b| *b == b'\n')
        .filter(|line| !line.is_empty())
    {
        let message: serde_json::Value = serde_json::from_slice(line)?;
        if message["reason"] == "compiler-message"
            && let Some(rendered) = message["message"]["rendered"].as_str()
        {
            eprint!("{rendered}");
        } else if status.success()
            && message["reason"] == "compiler-artifact"
            && message["target"]["name"] == config.rust.binary
            && message["target"]["kind"]
                .as_array()
                .is_some_and(|v| v.iter().any(|k| k == "bin"))
            && let Some(file) = message["executable"].as_str()
        {
            ensure!(
                fs::symlink_metadata(file)?.is_file(),
                "Compiler reported a non-regular executable"
            );
            binaries.insert(PathBuf::from(file).canonicalize()?);
        }
    }
    ensure!(status.success(), "Cargo exited with {status}");
    ensure!(
        binaries.len() == 1,
        "Compiler did not report exactly one executable"
    );
    let binary = binaries.pop_first().context("Compiler executable")?;
    let inventory_bytes = read(
        &receipt_directory
            .path()
            .join(format!("{}-web-assets.json", config.rust.package)),
        16 * 1024 * 1024,
        false,
    )?;
    let identity_bytes = read(
        &receipt_directory
            .path()
            .join(format!("{}-build-identity.json", config.rust.package)),
        16 * 1024 * 1024,
        false,
    )?;
    let inventory: Inventory = serde_json::from_slice(&inventory_bytes)?;
    let identity: Identity = serde_json::from_slice(&identity_bytes)?;
    validate_identity(&identity)?;
    ensure!(
        serde_json::to_vec(&inventory)? == inventory_bytes
            && serde_json::to_vec(&identity)? == identity_bytes,
        "Compiled build metadata is not canonical JSON"
    );
    ensure!(
        identity.product == config.rust.package
            && identity.source_revision == source
            && identity.web_assets_sha256 == digest(&inventory_bytes),
        "Compiled identity differs from requested source"
    );
    let binary_bytes = read(&binary, 1024 * 1024 * 1024, false)?;
    ensure!(
        memchr::memmem::find(&binary_bytes, &inventory_bytes).is_some()
            && memchr::memmem::find(&binary_bytes, identity.web_assets_sha256.as_bytes()).is_some(),
        "Executable omitted its compiled inventory"
    );
    verify_assets(&inventory, &dist, &binary_bytes)?;
    if mode == "release" {
        verify_release_source(root, Some(&source))
            .context("Release source changed during compilation")?;
    }
    let receipt = Receipt {
        format: "xssi-web-build-receipt-v1".into(),
        binary_sha256: digest(&binary_bytes),
        inventory_sha256: digest(&inventory_bytes),
        identity_sha256: digest(&identity_bytes),
        inventory,
        identity,
    };
    let destination = binary.with_file_name(format!(
        "{}.xssi-web-build.json",
        binary
            .file_name()
            .context("Binary filename")?
            .to_string_lossy()
    ));
    if let Ok(info) = fs::symlink_metadata(&destination) {
        ensure!(
            info.is_file() && !info.file_type().is_symlink(),
            "Unsafe existing receipt"
        );
    }
    let mut temporary =
        tempfile::NamedTempFile::new_in(binary.parent().context("Binary directory")?)?;
    std::io::Write::write_all(&mut temporary, &serde_json::to_vec(&receipt)?)?;
    temporary.as_file().sync_all()?;
    temporary.persist(&destination)?;
    verify(&binary, &dist, &destination)?;
    eprintln!("Embedded Web verified; receipt {}", destination.display());
    Ok(binary)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    #[test]
    fn native_receipt_directory_is_private_independently_of_umask() {
        use std::os::unix::fs::PermissionsExt;
        let receipt = private_receipt_directory().unwrap();
        assert_eq!(
            fs::metadata(receipt.path()).unwrap().permissions().mode() & 0o777,
            0o700
        );
    }
    #[test]
    fn exact_bytes_and_unlisted_outputs_are_checked() {
        let temp = tempfile::tempdir().unwrap();
        fs::write(temp.path().join("index.html"), b"<p>hello</p>").unwrap();
        let inventory = Inventory {
            format: "web-assets-v1".into(),
            files: vec![Asset {
                path: "index.html".into(),
                content_type: "text/html".into(),
                size: 12,
                sha256: digest(b"<p>hello</p>"),
            }],
        };
        verify_assets(&inventory, temp.path(), b"prefix<p>hello</p>suffix").unwrap();
        assert!(verify_assets(&inventory, temp.path(), b"another executable").is_err());
        #[cfg(unix)]
        {
            let outside = tempfile::tempdir().unwrap();
            fs::hard_link(
                temp.path().join("index.html"),
                outside.path().join("shared.html"),
            )
            .unwrap();
            assert!(verify_assets(&inventory, temp.path(), b"<p>hello</p>").is_err());
        }
        fs::write(temp.path().join("extra.js"), b"unrecorded").unwrap();
        assert!(verify_assets(&inventory, temp.path(), b"<p>hello</p>").is_err());
    }
    #[test]
    fn receipt_cannot_hide_unknown_fields_or_cross_project_paths() {
        assert!(
            serde_json::from_str::<Inventory>(
                r#"{"format":"web-assets-v1","files":[],"extra":true}"#
            )
            .is_err()
        );
        assert!(path(Path::new("/tmp/test"), "../other", false).is_err());
        assert!(path(Path::new("/tmp/test"), "/tmp/other", false).is_err());
    }
}
