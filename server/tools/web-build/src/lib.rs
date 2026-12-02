mod inventory;
pub mod server_build;

use anyhow::{Context, Result, ensure};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

pub const RUST: &str = "1.100.0";
pub const WEB_DIST_ENV: &str = "HANDY_DESK_SERVER_WEB_DIST";

pub struct Options {
    pub root: PathBuf,
    pub offline: bool,
    pub dist: Option<PathBuf>,
}

pub fn distribution(root: &Path, output: &Path) -> Result<PathBuf> {
    let output = if output.is_absolute() {
        output.to_owned()
    } else {
        root.join(output)
    };
    let name = output.file_name().context("Distribution directory name")?;
    let parent = output
        .parent()
        .context("Distribution needs a parent directory")?;
    inventory::physical(parent)?;
    let output = parent.canonicalize()?.join(name);
    match fs::symlink_metadata(&output) {
        Ok(info) => ensure!(info.is_dir(), "Distribution must be a physical directory"),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
        Err(error) => return Err(error).context("Inspect distribution directory"),
    }
    Ok(output)
}

fn npm_build(web: &Path, script: &str, dist: &Path, default: &Path, offline: bool) -> Result<()> {
    ensure!(
        dist == default || !dist.exists() || fs::read_dir(dist)?.next().is_none(),
        "A custom distribution must be new or empty"
    );
    let mut install = Command::new("npm");
    install
        .args(["ci", "--no-audit", "--no-fund"])
        .current_dir(web);
    if offline {
        install.arg("--offline");
    }
    ensure!(
        install.status().context("Run npm ci")?.success(),
        "npm ci failed"
    );
    let status = Command::new("npm")
        .args(["run", script, "--", "--outDir"])
        .arg(dist)
        .current_dir(web)
        .status()
        .context("Run the Vite build")?;
    ensure!(status.success(), "Vite build failed");
    Ok(())
}
