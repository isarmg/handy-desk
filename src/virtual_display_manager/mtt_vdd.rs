#[path = "mtt_vdd/configuration.rs"]
mod configuration;
#[path = "mtt_vdd/installation.rs"]
mod installation;
#[path = "mtt_vdd/presentation.rs"]
mod presentation;
#[path = "mtt_vdd/profile.rs"]
mod profile;
#[path = "mtt_vdd/topology.rs"]
mod topology;
pub(super) use configuration::{cleanup_required_at_exit, configure, prepare, state};
pub(crate) use presentation::PersistentDisplayChangeGuard;

use super::windows;
use crate::platform::{self, win_device};
use hbb_common::{anyhow, bail, ResultType};
use installation::{
    bounded, bundle_path, check_path, configuration_folder, ordinary_path, owned_folder,
    register_configuration, registered_path, restore_configuration, verified_bundle, write_profile,
    VerifiedBundle,
};
use profile::{Mode, Profile};
use std::{
    collections::BTreeSet,
    ffi::OsStr,
    fs,
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
    ptr::{null, null_mut},
    sync::Mutex,
    time::{Duration, Instant},
};
use winapi::{
    shared::{
        cfg::CM_PROB_DISABLED,
        minwindef::FALSE,
        winerror::{ERROR_INVALID_DATA, ERROR_NO_MORE_ITEMS},
    },
    um::{
        cfgmgr32::{CM_Get_DevNode_Status, CR_SUCCESS},
        handleapi::INVALID_HANDLE_VALUE,
        setupapi::*,
        wingdi::{DISPLAY_DEVICEW, DISPLAY_DEVICE_MIRRORING_DRIVER},
        winuser::EnumDisplayDevicesW,
    },
};

pub(super) const DEVICE_STRING: &str = "Virtual Display Driver\0";
const HARDWARE_ID: &str = r"Root\MttVDD";
static LOCK: Mutex<()> = Mutex::new(());

pub(crate) fn current_display_mode(
    name: &str,
) -> ResultType<Option<base::session_protocol::virtual_display::VirtualDisplayScreen>> {
    let ids = topology::monitor_ids()?;
    if ids.is_empty() {
        return Ok(None);
    }
    Ok(topology::Topology::query(false)?
        .screens(&ids)?
        .into_iter()
        .find(|screen| screen.active && screen.name.eq_ignore_ascii_case(name)))
}

fn wide(value: &OsStr) -> Vec<u16> {
    value.encode_wide().chain(Some(0)).collect()
}

struct Devices(HDEVINFO);
impl Drop for Devices {
    fn drop(&mut self) {
        unsafe {
            SetupDiDestroyDeviceInfoList(self.0);
        }
    }
}

fn device() -> ResultType<Option<(Devices, SP_DEVINFO_DATA)>> {
    let handle = unsafe {
        SetupDiGetClassDevsW(null(), null(), null_mut(), DIGCF_ALLCLASSES | DIGCF_PRESENT)
    };
    if handle == INVALID_HANDLE_VALUE {
        bail!(
            "Enumerate VDD devices failed: {}",
            std::io::Error::last_os_error()
        );
    }
    let devices = Devices(handle);
    let mut found = None;
    let mut index = 0;
    loop {
        let mut data: SP_DEVINFO_DATA = unsafe { std::mem::zeroed() };
        data.cbSize = std::mem::size_of::<SP_DEVINFO_DATA>() as _;
        if unsafe { SetupDiEnumDeviceInfo(devices.0, index, &mut data) } == FALSE {
            if std::io::Error::last_os_error().raw_os_error() == Some(ERROR_NO_MORE_ITEMS as _) {
                break;
            }
            bail!(
                "Read VDD device failed: {}",
                std::io::Error::last_os_error()
            );
        }
        index += 1;
        let mut ids = [0u16; 2048];
        let mut bytes = 0;
        if unsafe {
            SetupDiGetDeviceRegistryPropertyW(
                devices.0,
                &mut data,
                SPDRP_HARDWAREID,
                null_mut(),
                ids.as_mut_ptr().cast(),
                std::mem::size_of_val(&ids) as _,
                &mut bytes,
            )
        } == FALSE
        {
            let error = std::io::Error::last_os_error();
            if error.raw_os_error() == Some(ERROR_INVALID_DATA as _) {
                continue;
            }
            bail!("Read device hardware identifiers failed: {error}");
        }
        if bytes as usize > std::mem::size_of_val(&ids) || bytes % 2 != 0 {
            bail!("Invalid VDD hardware identifier length");
        }
        let matches = ids[..bytes as usize / 2]
            .split(|value| *value == 0)
            .filter(|value| !value.is_empty())
            .any(|value| {
                String::from_utf16_lossy(value).eq_ignore_ascii_case(HARDWARE_ID)
                    || String::from_utf16_lossy(value).eq_ignore_ascii_case("MttVDD")
            });
        if matches {
            if found.is_some() {
                bail!("Multiple VDD adapters exist; refusing to modify an external device");
            }
            found = Some(data);
        }
    }
    Ok(found.map(|data| (devices, data)))
}

fn collect_modes() -> ResultType<BTreeSet<Mode>> {
    let mut values = BTreeSet::new();
    let mut index = 0;
    loop {
        let mut display: DISPLAY_DEVICEW = unsafe { std::mem::zeroed() };
        display.cb = std::mem::size_of::<DISPLAY_DEVICEW>() as _;
        if unsafe { EnumDisplayDevicesW(null(), index, &mut display, 0) } == 0 {
            break;
        }
        index += 1;
        let description = String::from_utf16_lossy(&display.DeviceString);
        if display.StateFlags & DISPLAY_DEVICE_MIRRORING_DRIVER != 0
            || description.starts_with(DEVICE_STRING)
            || description.starts_with(super::AMYUNI_IDD_DEVICE_STRING)
        {
            continue;
        }
        let name = String::from_utf16(&display.DeviceName)?;
        for mode in platform::windows::display_modes::supported(&name).resolutions {
            if mode.width > 0 && mode.height > 0 && mode.refresh_rate > 1 {
                let refresh = mode
                    .refresh_rate
                    .checked_mul(10000)
                    .ok_or_else(|| anyhow::anyhow!("Reported VDD mode refresh rate overflow"))?;
                values.insert(
                    Mode::new(mode.width as _, mode.height as _, refresh)
                        .map_err(anyhow::Error::msg)?,
                );
            }
        }
    }
    Ok(values)
}

fn change_device(state: u32) -> ResultType<()> {
    let (devices, mut data) =
        device()?.ok_or_else(|| anyhow::anyhow!("VDD device is not installed"))?;
    let mut change: SP_PROPCHANGE_PARAMS = unsafe { std::mem::zeroed() };
    change.ClassInstallHeader.cbSize = std::mem::size_of::<SP_CLASSINSTALL_HEADER>() as _;
    change.ClassInstallHeader.InstallFunction = DIF_PROPERTYCHANGE;
    change.StateChange = state;
    // A current-profile enable does not clear an installer/device-manager global disable.
    let scopes: &[u32] = if state == DICS_ENABLE {
        &[DICS_FLAG_GLOBAL, DICS_FLAG_CONFIGSPECIFIC]
    } else {
        &[DICS_FLAG_CONFIGSPECIFIC]
    };
    for &scope in scopes {
        change.Scope = scope;
        if unsafe {
            SetupDiSetClassInstallParamsW(
                devices.0,
                &mut data,
                &mut change.ClassInstallHeader,
                std::mem::size_of::<SP_PROPCHANGE_PARAMS>() as _,
            )
        } == FALSE
            || unsafe { SetupDiCallClassInstaller(DIF_PROPERTYCHANGE, devices.0, &mut data) }
                == FALSE
        {
            bail!(
                "Change VDD device state failed (state {state}, scope {scope}): {}",
                std::io::Error::last_os_error()
            );
        }
    }
    let mut parameters: SP_DEVINSTALL_PARAMS_W = unsafe { std::mem::zeroed() };
    parameters.cbSize = std::mem::size_of::<SP_DEVINSTALL_PARAMS_W>() as _;
    if unsafe { SetupDiGetDeviceInstallParamsW(devices.0, &mut data, &mut parameters) } == FALSE {
        bail!(
            "Read VDD device state failed: {}",
            std::io::Error::last_os_error()
        );
    }
    if parameters.Flags & (DI_NEEDRESTART | DI_NEEDREBOOT) != 0 {
        bail!("Windows requires a restart to apply the VDD device change");
    }
    Ok(())
}

fn profile_activation_state(enabled: bool) -> u32 {
    // DeviceAdd reads the profile on enable. Restart only a running adapter:
    // unnecessary swapchain teardown can trigger upstream watchdog issue #531.
    if enabled {
        DICS_PROPCHANGE
    } else {
        DICS_ENABLE
    }
}

fn problem() -> ResultType<u32> {
    let (_, data) = device()?.ok_or_else(|| anyhow::anyhow!("VDD device disappeared"))?;
    let mut status = 0;
    let mut problem = 0;
    let result = unsafe { CM_Get_DevNode_Status(&mut status, &mut problem, data.DevInst, 0) };
    if result != CR_SUCCESS {
        bail!("Read VDD device problem failed (Configuration Manager {result})");
    }
    Ok(problem)
}

pub(super) fn get_monitor_count() -> usize {
    match configuration::present_count() {
        Ok(count) => count,
        Err(error) => {
            hbb_common::throttled_log!(
                Duration::from_secs(30),
                warn,
                "Read VDD monitor inventory failed: {error:#}"
            );
            // Legacy callers have no error return; mutation paths independently verify ownership
            // and enumerate the real count again before changing any device.
            windows::get_device_names(Some(DEVICE_STRING)).len()
        }
    }
}

fn wait_for_count(count: usize) -> ResultType<()> {
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(10) {
        // Disabling the root can precede removal of its monitor children.
        let actual = if count == 0 {
            topology::monitor_ids()?.len()
        } else {
            configuration::present_count()?
        };
        if actual == count {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    bail!(
        "Windows did not enumerate the requested {count} VDD monitors (actual {}, device problem {})",
        get_monitor_count(),
        problem()?
    );
}

fn configure_count(
    count: u32,
    requested: &[windows_display_control::MonitorMode],
) -> ResultType<()> {
    let modes = requested
        .iter()
        .map(|mode| {
            let units = mode
                .sync
                .checked_mul(10000)
                .ok_or_else(|| anyhow::anyhow!("Requested VDD refresh rate overflow"))?;
            Mode::new(mode.width, mode.height, units).map_err(anyhow::Error::msg)
        })
        .collect::<ResultType<Vec<_>>>()?;
    configure_count_modes(count, &modes)
}

fn configure_count_modes(count: u32, requested: &[Mode]) -> ResultType<()> {
    let started = Instant::now();
    let bundle = verified_bundle()?;
    hbb_common::throttled_log!(
        Duration::from_secs(1),
        info,
        "vdd_config operation={started:?} count={count} stage=bundle_verified elapsed_ms={}",
        started.elapsed().as_millis()
    );
    configure_count_modes_with_verified_bundle(&bundle, count, requested, started)
}

fn configure_count_modes_with_verified_bundle(
    bundle: &VerifiedBundle,
    count: u32,
    requested: &[Mode],
    started: Instant,
) -> ResultType<()> {
    for mode in requested {
        mode.validate_driver_arithmetic()
            .map_err(anyhow::Error::msg)?;
    }
    let present = device()?.is_some();
    let enabled = present && problem()? != CM_PROB_DISABLED;
    let previous_count = configuration::present_count()?;
    let registered = registered_path()?;
    let folder = owned_folder(bundle, present)?;
    let path = folder.join("vdd_settings.xml");
    if count == 0 {
        if enabled {
            // A failed detach/primary restoration must never proceed to PnP disable.
            presentation::detach_for_removal_locked()?;
        }
        // A failed removal must never restart an adapter that is being removed.
        if enabled {
            let device_started = Instant::now();
            hbb_common::throttled_log!(
                Duration::from_secs(1), info,
                "vdd_config operation={started:?} count=0 stage=device_call_begin state={DICS_DISABLE} elapsed_ms={}",
                started.elapsed().as_millis()
            );
            let result = change_device(DICS_DISABLE);
            hbb_common::throttled_log!(
                Duration::from_secs(1), info,
                "vdd_config operation={started:?} count=0 stage=device_call_end elapsed_ms={} stage_ms={} success={}",
                started.elapsed().as_millis(), device_started.elapsed().as_millis(), result.is_ok()
            );
            result?;
        } else {
            hbb_common::throttled_log!(
                Duration::from_secs(1), info,
                "vdd_config operation={started:?} count=0 stage=device_call_skipped reason=adapter_not_enabled elapsed_ms={}",
                started.elapsed().as_millis()
            );
        }
        let wait_started = Instant::now();
        hbb_common::throttled_log!(
            Duration::from_secs(1),
            info,
            "vdd_config operation={started:?} count=0 stage=wait_count_begin elapsed_ms={}",
            started.elapsed().as_millis()
        );
        let result = wait_for_count(0);
        hbb_common::throttled_log!(
            Duration::from_secs(1), info,
            "vdd_config operation={started:?} count=0 stage=wait_count_end elapsed_ms={} stage_ms={} success={}",
            started.elapsed().as_millis(), wait_started.elapsed().as_millis(), result.is_ok()
        );
        return result;
    }
    let profile_started = Instant::now();
    let previous = if path.exists() {
        Some(bounded(&path, 1024 * 1024)?)
    } else {
        None
    };
    let xml = {
        let source = match &previous {
            Some(bytes) => bytes.clone(),
            None => bounded(&bundle.path().join("vdd_settings.xml"), 1024 * 1024)?,
        };
        let profile = Profile::parse(String::from_utf8(source)?).map_err(anyhow::Error::msg)?;
        let mut modes = collect_modes()?;
        // Physical display modes can exceed the pinned virtual driver's arithmetic.
        // Preserve physical capabilities, but do not newly import unsafe VDD entries.
        modes.retain(|mode| mode.validate_driver_arithmetic().is_ok());
        modes.extend(requested.iter().copied());
        let xml = profile.render(count, modes).map_err(anyhow::Error::msg)?;
        hbb_common::throttled_log!(
            Duration::from_secs(1), info,
            "vdd_config operation={started:?} count={count} stage=profile_ready elapsed_ms={} stage_ms={} xml_bytes={}",
            started.elapsed().as_millis(), profile_started.elapsed().as_millis(), xml.len()
        );
        xml
    };
    if present
        && problem()? == 0
        && previous_count == count as usize
        && previous.as_deref() == Some(xml.as_bytes())
    {
        // CCD can select an already declared mode without re-enumerating the adapter.
        return Ok(());
    }
    let apply = (|| -> ResultType<()> {
        let write_started = Instant::now();
        write_profile(&path, &xml)?;
        register_configuration(&folder)?;
        hbb_common::throttled_log!(
            Duration::from_secs(1), info,
            "vdd_config operation={started:?} count={count} stage=profile_written elapsed_ms={} stage_ms={}",
            started.elapsed().as_millis(), write_started.elapsed().as_millis()
        );
        if !present {
            let mut reboot = false;
            unsafe {
                win_device::install_driver(
                    bundle
                        .path()
                        .join("MttVDD.inf")
                        .to_str()
                        .ok_or_else(|| anyhow::anyhow!("VDD package path is not valid Unicode"))?,
                    HARDWARE_ID,
                    &mut reboot,
                )?;
            }
            if reboot {
                bail!("Windows requires a restart to start the VDD driver");
            }
        } else {
            let state = profile_activation_state(enabled);
            let device_started = Instant::now();
            hbb_common::throttled_log!(
                Duration::from_secs(1), info,
                "vdd_config operation={started:?} count={count} stage=device_call_begin state={state} elapsed_ms={}",
                started.elapsed().as_millis()
            );
            let result = change_device(state);
            hbb_common::throttled_log!(
                Duration::from_secs(1), info,
                "vdd_config operation={started:?} count={count} stage=device_call_end elapsed_ms={} stage_ms={} success={}",
                started.elapsed().as_millis(), device_started.elapsed().as_millis(), result.is_ok()
            );
            result?;
        }
        let wait_started = Instant::now();
        hbb_common::throttled_log!(
            Duration::from_secs(1),
            info,
            "vdd_config operation={started:?} count={count} stage=wait_count_begin elapsed_ms={}",
            started.elapsed().as_millis()
        );
        let result = wait_for_count(count as usize);
        hbb_common::throttled_log!(
            Duration::from_secs(1), info,
            "vdd_config operation={started:?} count={count} stage=wait_count_end elapsed_ms={} stage_ms={} success={}",
            started.elapsed().as_millis(), wait_started.elapsed().as_millis(), result.is_ok()
        );
        result
    })();
    if let Err(cause) = apply {
        // An adapter registered by this attempt stays disabled on failure. Keep
        // its owned path so a later authorized retry cannot mistake it for an
        // unrelated adapter; no registered driver or user configuration is deleted.
        let owned = ordinary_path(&folder);
        let restore_path =
            registered
                .as_deref()
                .or(if !present { Some(owned.as_str()) } else { None });
        let configuration = restore_configuration(&path, previous.as_deref(), restore_path);
        let device_state = (|| -> ResultType<()> {
            if device()?.is_some() {
                if !enabled {
                    presentation::detach_for_removal_locked()?;
                }
                change_device(if enabled {
                    DICS_PROPCHANGE
                } else {
                    DICS_DISABLE
                })?;
            }
            wait_for_count(previous_count)
        })();
        let errors: Vec<_> = [configuration, device_state]
            .into_iter()
            .filter_map(|result| result.err())
            .map(|error| format!("{error:#}"))
            .collect();
        if errors.is_empty() {
            return Err(cause
                .context("VDD change failed; previous configuration and display count restored"));
        }
        bail!(
            "VDD change failed: {cause:#}; restoring previous configuration failed: {}",
            errors.join("; ")
        );
    }
    Ok(())
}

pub(super) fn plug_in_headless() -> ResultType<()> {
    let _guard = LOCK.lock().unwrap();
    if get_monitor_count() == 0 && configuration::automatic_headless_allowed()? {
        let _capture_idle = configuration::capture_idle_for_change()?;
        // A physical display can return while waiting for the lock or capture release.
        if !crate::server::display_service::no_displays(&scrap::Display::all()?) {
            return Ok(());
        }
        configure_count(1, &[])?;
    }
    Ok(())
}

pub(super) fn plug_in_monitor(modes: &[windows_display_control::MonitorMode]) -> ResultType<()> {
    let _guard = LOCK.lock().unwrap();
    let _capture_idle = configuration::capture_idle_for_change()?;
    let count = u32::try_from(get_monitor_count())?
        .checked_add(1)
        .ok_or_else(|| anyhow::anyhow!("VDD monitor count overflow"))?;
    let presentation = presentation::suspend_locked()?;
    configure_count(count, modes)?;
    if let Some(target) = presentation {
        presentation::resume_locked(target)?;
    }
    Ok(())
}

pub(super) fn plug_out_monitor(index: i32, force_all: bool) -> ResultType<()> {
    let _guard = LOCK.lock().unwrap();
    let count = get_monitor_count();
    if count == 0 {
        bail!("No VDD monitor is available");
    }
    if index != -1 && index as usize != count {
        bail!("Only the most recently added VDD monitor can be removed");
    }
    let target = if index == -1 { 0 } else { count - 1 };
    if target == 0 && !force_all && windows::get_device_names(None).len() <= count {
        bail!("The only remaining display cannot be removed");
    }
    let _capture_idle = configuration::capture_idle_for_change()?;
    if target == 0 {
        return configure_count(0, &[]);
    }
    let presentation = presentation::suspend_locked()?;
    if let Some(presentation_target) = presentation {
        let result = configure_count(u32::try_from(target)?, &[]);
        let restore = presentation::resume_locked(presentation_target);
        if let Err(error) = restore {
            if result.is_ok() {
                return Err(error);
            }
            hbb_common::log::error!("Failed to restore temporary primary display: {error:#}");
        }
        result?;
    } else {
        configure_count(u32::try_from(target)?, &[])?;
    }
    Ok(())
}

pub(super) fn reset_all() -> ResultType<()> {
    configuration::cleanup_session()
}

pub(super) fn session_display_active() -> bool {
    presentation::active()
}

pub(super) fn prepare_session_display_removal(
    _idle: &crate::server::capture_lifecycle::CaptureIdleGuard<'_>,
) -> ResultType<()> {
    let _guard = LOCK.lock().unwrap();
    presentation::detach_for_removal_locked()
}

pub(super) fn before_persistent_display_change() -> ResultType<Option<PersistentDisplayChangeGuard>>
{
    presentation::before_persistent_change()
}

pub(super) fn before_display_mode_change() -> ResultType<Option<PersistentDisplayChangeGuard>> {
    presentation::before_mode_change()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configuration_requires_a_matching_local_owner() -> ResultType<()> {
        let root = std::env::temp_dir().join(format!("handy-vdd-{}", uuid::Uuid::new_v4()));
        let bundle = root.join("Handy Desk").join("mtt_vdd");
        let owned = bundle.join("config");
        let external = root.join("Another App").join("config");

        let result = (|| -> ResultType<()> {
            let registration = ordinary_path(&owned).to_ascii_uppercase() + "\\";
            assert_eq!(
                configuration_folder(&bundle, false, None)?,
                Some(owned.clone())
            );
            assert_eq!(configuration_folder(&bundle, true, None)?, None);
            assert_eq!(
                configuration_folder(&bundle, false, Some(&registration))?,
                Some(owned.clone())
            );
            assert_eq!(
                configuration_folder(&bundle, true, Some(&registration))?,
                None
            );
            assert_eq!(
                configuration_folder(&bundle, false, Some(&ordinary_path(&external)))?,
                None
            );

            fs::create_dir_all(&owned)?;
            fs::create_dir_all(&external)?;
            assert_eq!(
                configuration_folder(&bundle, false, Some(&registration))?,
                Some(owned.clone())
            );
            assert_eq!(
                configuration_folder(&bundle, true, Some(&registration))?,
                None
            );
            fs::write(owned.join("vdd_settings.xml"), b"unknown profile")?;
            assert_eq!(
                configuration_folder(&bundle, false, Some(&registration))?,
                None
            );

            let owner = b"Handy Desk owns this VDD configuration v1\n";
            fs::write(owned.join("owner.txt"), owner)?;
            fs::write(external.join("owner.txt"), owner)?;
            for equivalent_path in [
                registration.clone(),
                format!(r"\\?\{registration}"),
                registration.replace('\\', "/"),
            ] {
                assert_eq!(
                    configuration_folder(&bundle, true, Some(&equivalent_path))?,
                    Some(owned.clone())
                );
            }
            assert_eq!(
                configuration_folder(&bundle, true, Some(&ordinary_path(&external)))?,
                None
            );
            Ok(())
        })();
        if root.exists() {
            fs::remove_dir_all(root)?;
        }
        result
    }

    #[cfg(feature = "gpui-host")]
    #[test]
    fn old_profile_is_reusable_only_after_the_old_host_is_removed() -> ResultType<()> {
        let root = std::env::temp_dir().join(format!("handy-vdd-{}", uuid::Uuid::new_v4()));
        let bundle = root.join("Handy Desk").join("mtt_vdd");
        let legacy_host = root.join("XSCC");
        let legacy_folder = legacy_host.join("mtt_vdd").join("config");
        let registration = ordinary_path(&legacy_folder);
        let marker = legacy_folder.join("owner.txt");
        fs::create_dir_all(&legacy_folder)?;
        let result = (|| -> ResultType<()> {
            fs::write(&marker, b"unknown owner")?;
            assert_eq!(
                configuration_folder(&bundle, true, Some(&registration))?,
                None
            );
            fs::write(marker, b"XSCC owns this VDD configuration v1\n")?;
            let executable = legacy_host.join("xscc-desktop.exe");
            fs::write(&executable, [])?;
            assert_eq!(
                configuration_folder(&bundle, true, Some(&registration))?,
                None
            );
            fs::remove_file(executable)?;
            assert_eq!(
                configuration_folder(&bundle, true, Some(&registration))?,
                Some(legacy_folder)
            );
            Ok(())
        })();
        fs::remove_dir_all(root)?;
        result
    }

    #[test]
    fn profile_activation_only_restarts_an_already_enabled_adapter() {
        assert_eq!(profile_activation_state(false), DICS_ENABLE);
        assert_eq!(profile_activation_state(true), DICS_PROPCHANGE);
    }
}
