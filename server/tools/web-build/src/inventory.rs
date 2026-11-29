use anyhow::{Context, Result, bail, ensure};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    path::{Component, Path, PathBuf},
};

pub type Files = BTreeMap<String, String>;
pub const MAX_FILE: u64 = 32 * 1024 * 1024;

pub fn sha(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

pub fn relative(path: &Path) -> Result<String> {
    ensure!(
        !path.as_os_str().is_empty() && !path.is_absolute(),
        "Expected a nonempty relative path"
    );
    ensure!(
        path.components().all(|p| matches!(p, Component::Normal(_))),
        "Uncontrolled relative path: {}",
        path.display()
    );
    Ok(path
        .to_str()
        .context("Path must be UTF-8")?
        .replace('\\', "/"))
}

pub fn physical(path: &Path) -> Result<()> {
    for ancestor in path.ancestors() {
        let info = fs::symlink_metadata(ancestor)
            .with_context(|| format!("Inspect {}", ancestor.display()))?;
        ensure!(
            !info.file_type().is_symlink(),
            "Symlink input/output is forbidden: {}",
            ancestor.display()
        );
    }
    Ok(())
}

pub fn read(path: &Path) -> Result<Vec<u8>> {
    physical(path)?;
    let info = fs::symlink_metadata(path)?;
    ensure!(
        info.is_file() && info.len() <= MAX_FILE,
        "Expected bounded physical file: {}",
        path.display()
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        ensure!(
            info.nlink() == 1,
            "Hard linked input/output is forbidden: {}",
            path.display()
        );
    }
    let bytes = fs::read(path)?;
    ensure!(
        bytes.len() as u64 <= MAX_FILE,
        "Input grew beyond byte bound"
    );
    Ok(bytes)
}

pub fn walk(root: &Path) -> Result<Vec<PathBuf>> {
    let mut paths = Vec::new();
    if !root.exists() {
        return Ok(paths);
    }
    physical(root)?;
    let mut entries = fs::read_dir(root)?.collect::<std::io::Result<Vec<_>>>()?;
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let path = entry.path();
        let kind = entry.file_type()?;
        ensure!(
            !kind.is_symlink(),
            "Symlink input/output is forbidden: {}",
            path.display()
        );
        if kind.is_dir() {
            paths.extend(walk(&path)?);
        } else if kind.is_file() {
            paths.push(path);
        } else {
            bail!("Special object is forbidden: {}", path.display());
        }
        ensure!(
            paths.len() <= 16384,
            "Input/output file count exceeds bound"
        );
    }
    Ok(paths)
}

pub fn files(root: &Path) -> Result<Files> {
    walk(root)?
        .into_iter()
        .map(|path| Ok((relative(path.strip_prefix(root)?)?, sha(&read(&path)?))))
        .collect()
}
