//! Trust and ownership of the packaged Windows virtual display driver.
use super::wide;
use hbb_common::{anyhow, bail, ResultType};
use sha2::{Digest, Sha256};
use std::{
    ffi::OsStr,
    fs::{self, OpenOptions},
    io::Write,
    os::windows::fs::MetadataExt,
    path::{Path, PathBuf},
    ptr::null_mut,
    time::{SystemTime, UNIX_EPOCH},
};
use winapi::{
    shared::{guiddef::GUID, minwindef::FALSE},
    um::{
        handleapi::INVALID_HANDLE_VALUE,
        libloaderapi::{FreeLibrary, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32},
        winbase::{MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH},
        wintrust::*,
    },
};
use winreg::{
    enums::{HKEY_LOCAL_MACHINE, KEY_READ, KEY_WRITE},
    RegKey,
};

const REGISTRY: &str = r"SOFTWARE\MikeTheTech\VirtualDisplayDriver";
const OWNER: &[u8] = b"Handy Desk owns this VDD configuration v1\n";
const LEGACY_OWNER: &[u8] = b"XSCC owns this VDD configuration v1\n";
const MANIFEST: &str =
    include_str!("../../../packaging/gpui-windows/virtual-display-vdd-driver.json");

pub(super) struct VerifiedBundle(PathBuf);

impl VerifiedBundle {
    pub(super) fn path(&self) -> &Path {
        &self.0
    }
}

pub(super) fn check_path(path: &Path, directory: bool) -> ResultType<()> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.file_attributes() & 0x400 != 0 || metadata.is_dir() != directory {
        bail!(
            "VDD path is not a physical {}: {}",
            if directory { "directory" } else { "file" },
            path.display()
        );
    }
    Ok(())
}

pub(super) fn bounded(path: &Path, maximum: u64) -> ResultType<Vec<u8>> {
    check_path(path, false)?;
    if fs::metadata(path)?.len() > maximum {
        bail!("VDD file exceeds its size bound: {}", path.display());
    }
    Ok(fs::read(path)?)
}

pub(super) fn bundle_path() -> ResultType<PathBuf> {
    #[cfg(feature = "gpui-host")]
    let executable = crate::gpui_host::windows_host::installed_executable()?;
    #[cfg(not(feature = "gpui-host"))]
    let executable = std::env::current_exe()?;
    let path = executable
        .parent()
        .ok_or_else(|| anyhow::anyhow!("VDD host directory is unavailable"))?
        .join("mtt_vdd");
    check_path(&path, true)?;
    Ok(path)
}

fn verify_signature(path: &Path) -> ResultType<()> {
    let path_wide = wide(path.as_os_str());
    let mut file: WINTRUST_FILE_INFO = unsafe { std::mem::zeroed() };
    file.cbStruct = std::mem::size_of::<WINTRUST_FILE_INFO>() as _;
    file.pcwszFilePath = path_wide.as_ptr();
    let mut data: WINTRUST_DATA = unsafe { std::mem::zeroed() };
    data.cbStruct = std::mem::size_of::<WINTRUST_DATA>() as _;
    data.dwUIChoice = WTD_UI_NONE;
    data.fdwRevocationChecks = WTD_REVOKE_WHOLECHAIN;
    data.dwUnionChoice = WTD_CHOICE_FILE;
    unsafe {
        *data.u.pFile_mut() = &mut file;
    }
    data.dwStateAction = WTD_STATEACTION_VERIFY;
    data.dwProvFlags = WTD_REVOCATION_CHECK_CHAIN_EXCLUDE_ROOT;
    let mut action = GUID {
        Data1: 0x00aac56b,
        Data2: 0xcd44,
        Data3: 0x11d0,
        Data4: [0x8c, 0xc2, 0x00, 0xc0, 0x4f, 0xc2, 0x95, 0xee],
    };
    let result = unsafe {
        WinVerifyTrust(
            INVALID_HANDLE_VALUE as _,
            &mut action,
            (&mut data as *mut WINTRUST_DATA).cast(),
        )
    };
    data.dwStateAction = WTD_STATEACTION_CLOSE;
    unsafe {
        WinVerifyTrust(
            INVALID_HANDLE_VALUE as _,
            &mut action,
            (&mut data as *mut WINTRUST_DATA).cast(),
        );
    }
    if result != 0 {
        bail!(
            "VDD signature verification failed for {} (WinTrust {result:#x})",
            path.display()
        );
    }
    Ok(())
}

pub(super) fn verified_bundle() -> ResultType<VerifiedBundle> {
    let path = bundle_path()?;
    let expected: serde_json::Value = serde_json::from_str(MANIFEST)?;
    let actual: serde_json::Value =
        serde_json::from_slice(&bounded(&path.join("driver-source.json"), 65536)?)?;
    if actual != expected {
        bail!("VDD provenance differs from the compiled source manifest");
    }
    let files = expected
        .get("files")
        .and_then(|value| value.as_object())
        .ok_or_else(|| anyhow::anyhow!("Invalid compiled VDD file inventory"))?;
    for (name, expected) in files {
        if name.is_empty() || name.contains(['/', '\\', ':']) || name == "." || name == ".." {
            bail!("Invalid compiled VDD filename");
        }
        let bytes = bounded(&path.join(name), 16 * 1024 * 1024)?;
        if expected.as_str() != Some(format!("{:x}", Sha256::digest(&bytes)).as_str()) {
            bail!("VDD payload checksum differs: {name}");
        }
    }
    verify_signature(&path.join("mttvdd.cat"))?;
    verify_signature(&path.join("MttVDD.dll"))?;
    for library in [
        "ntdll.dll",
        "kernel32.dll",
        "advapi32.dll",
        "ole32.dll",
        "dxgi.dll",
        "d3d11.dll",
        "xmllite.dll",
        "shlwapi.dll",
        "avrt.dll",
        "ucrtbase.dll",
    ] {
        let name = wide(OsStr::new(library));
        let module =
            unsafe { LoadLibraryExW(name.as_ptr(), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
        if module.is_null() {
            bail!(
                "VDD required Windows runtime {library} is unavailable: {}",
                std::io::Error::last_os_error()
            );
        }
        unsafe {
            FreeLibrary(module);
        }
    }
    Ok(VerifiedBundle(path))
}

pub(super) fn registered_path() -> ResultType<Option<String>> {
    let key = match RegKey::predef(HKEY_LOCAL_MACHINE).open_subkey_with_flags(REGISTRY, KEY_READ) {
        Ok(key) => key,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    match key.get_value("VDDPATH") {
        Ok(path) => Ok(Some(path)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

pub(super) fn ordinary_path(path: &Path) -> String {
    let path = path.to_string_lossy();
    path.strip_prefix(r"\\?\")
        .unwrap_or(&path)
        .trim_end_matches(['\\', '/'])
        .replace('/', "\\")
}

fn matches_registration(folder: &Path, registered: &str) -> bool {
    ordinary_path(folder).eq_ignore_ascii_case(&ordinary_path(Path::new(registered)))
}

pub(super) fn configuration_folder(
    bundle: &Path,
    present: bool,
    registered: Option<&str>,
) -> ResultType<Option<PathBuf>> {
    let folder = bundle.join("config");
    let (folder, owner) = match registered {
        None if present => return Ok(None),
        None => (folder, OWNER),
        Some(path) if matches_registration(&folder, path) => (folder, OWNER),
        Some(path) if cfg!(feature = "gpui-host") => {
            let Some(program_files) = bundle.parent().and_then(Path::parent) else {
                return Ok(None);
            };
            let legacy_root = program_files.join("XSCC");
            let legacy_bundle = legacy_root.join("mtt_vdd");
            let legacy_folder = legacy_bundle.join("config");
            // The XSCC uninstaller preserved the registered profile when it removed its host.
            if !matches_registration(&legacy_folder, path)
                || legacy_root.join("xscc-desktop.exe").try_exists()?
                || !legacy_folder.try_exists()?
            {
                return Ok(None);
            }
            check_path(&legacy_root, true)?;
            check_path(&legacy_bundle, true)?;
            (legacy_folder, LEGACY_OWNER)
        }
        Some(_) => return Ok(None),
    };
    let may_initialize = !present && owner == OWNER;
    if !folder.try_exists()? {
        return Ok(may_initialize.then_some(folder));
    }
    check_path(&folder, true)?;
    let marker = folder.join("owner.txt");
    let owned = if marker.try_exists()? {
        bounded(&marker, 128)? == owner
    } else {
        // Initialization can stop after creating the directory and before recording ownership.
        may_initialize && folder.read_dir()?.next().transpose()?.is_none()
    };
    Ok(owned.then_some(folder))
}

pub(super) fn owned_folder(bundle: &VerifiedBundle, present: bool) -> ResultType<PathBuf> {
    let registered = registered_path()?;
    let Some(path) = configuration_folder(bundle.path(), present, registered.as_deref())? else {
        bail!(
            "The existing VDD configuration is managed outside Handy Desk; refusing to replace it"
        );
    };
    let marker = path.join("owner.txt");
    if !present && path == bundle.path().join("config") && !marker.try_exists()? {
        if !path.try_exists()? {
            fs::create_dir(&path)?;
        }
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(marker)?;
        file.write_all(OWNER)?;
        file.sync_all()?;
    }
    Ok(path)
}

pub(super) fn write_profile(path: &Path, xml: &str) -> ResultType<()> {
    if path.exists() {
        check_path(path, false)?;
    }
    let time = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let temporary = path.with_file_name(format!(".vdd-settings-{}-{time}.tmp", std::process::id()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)?;
    file.write_all(xml.as_bytes())?;
    file.sync_all()?;
    drop(file);
    let from = wide(temporary.as_os_str());
    let to = wide(path.as_os_str());
    let result = unsafe {
        MoveFileExW(
            from.as_ptr(),
            to.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if result == FALSE {
        let cause = std::io::Error::last_os_error();
        fs::remove_file(temporary)?;
        bail!("Publish VDD configuration failed: {cause}");
    }
    Ok(())
}

pub(super) fn restore_configuration(
    path: &Path,
    previous: Option<&[u8]>,
    registered: Option<&str>,
) -> ResultType<()> {
    match previous {
        Some(bytes) => write_profile(path, std::str::from_utf8(bytes)?)?,
        None if path.exists() => {
            check_path(path, false)?;
            fs::remove_file(path)?;
        }
        None => {}
    }
    write_registration(registered)
}

pub(super) fn register_configuration(folder: &Path) -> ResultType<()> {
    write_registration(Some(&ordinary_path(folder)))
}

pub(super) fn write_registration(registered: Option<&str>) -> ResultType<()> {
    let (key, _) = RegKey::predef(HKEY_LOCAL_MACHINE)
        .create_subkey_with_flags(REGISTRY, KEY_READ | KEY_WRITE)?;
    match registered {
        Some(value) => key.set_value("VDDPATH", &value)?,
        None => match key.delete_value("VDDPATH") {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        },
    }
    Ok(())
}
