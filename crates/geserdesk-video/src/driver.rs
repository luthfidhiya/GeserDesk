// SPDX-License-Identifier: GPL-3.0-or-later
//! Install and remove the Virtual Display Driver, which makes the extra monitor of
//! [`crate::virtual_display`].
//!
//! The driver is not ours: its signed files travel unchanged inside this program (see
//! `driver/README.md`). Windows only lets an administrator install one, so the program
//! runs itself again as administrator for that alone ([`run_elevated`] there and
//! [`run_cli`] here), and only because the person pressed a button. Windows asks about
//! the driver's publisher itself; nothing here answers for the person.

use serde::Serialize;

/// The argument that makes this program do one of these jobs and end.
pub const FLAG: &str = "--display-driver";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Job {
    Install,
    Remove,
}

impl Job {
    #[cfg_attr(not(all(windows, target_arch = "x86_64")), allow(dead_code))]
    const fn word(self) -> &'static str {
        match self {
            Job::Install => "install",
            Job::Remove => "remove",
        }
    }

    /// The job `args` ask for, if any.
    pub fn from_args(args: &[String]) -> Option<Self> {
        let at = args.iter().position(|a| a == FLAG)?;
        match args.get(at + 1).map(String::as_str) {
            Some("install") => Some(Job::Install),
            Some("remove") => Some(Job::Remove),
            _ => None,
        }
    }
}

/// How things stand on this machine.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct State {
    /// This program carries a driver for this system.
    pub available: bool,
    pub installed: bool,
    /// GeserDesk installed it, so GeserDesk may remove it.
    pub ours: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DriverError {
    #[error("there is no virtual display driver for this system")]
    Unsupported,
    #[error("the administrator permission was not given")]
    NotAllowed,
    #[error("Windows was told not to trust the driver's publisher")]
    PublisherRefused,
    #[error("the driver was installed by another program; remove it there")]
    NotOurs,
    #[error("restart Windows to finish")]
    RestartNeeded,
    #[error("Windows did not start the driver's monitor")]
    NoMonitor,
    #[error("Windows refused the driver: {0}")]
    Failed(String),
}

#[cfg(not(all(windows, target_arch = "x86_64")))]
mod system {
    use super::*;

    pub fn state() -> State {
        State::default()
    }

    pub fn run_elevated(_: Job) -> Result<(), DriverError> {
        Err(DriverError::Unsupported)
    }

    pub fn run_cli(_: Job) -> i32 {
        1
    }
}

#[cfg(all(windows, target_arch = "x86_64"))]
mod system {
    use std::path::{Path, PathBuf};

    use tracing::{info, warn};
    use windows::core::{w, Error, BOOL, HRESULT, PCWSTR};
    use windows::Win32::Devices::DeviceAndDriverInstallation::{
        DiUninstallDevice, DiUninstallDriverW, SetupDiCallClassInstaller,
        SetupDiCreateDeviceInfoList, SetupDiCreateDeviceInfoW, SetupDiDestroyDeviceInfoList,
        SetupDiEnumDeviceInfo, SetupDiGetClassDevsW, SetupDiGetDeviceRegistryPropertyW,
        SetupDiSetDeviceRegistryPropertyW, UpdateDriverForPlugAndPlayDevicesW, DICD_GENERATE_ID,
        DIF_REGISTERDEVICE, DIGCF_ALLCLASSES, DIUNINSTALLDRIVER_FLAGS, GUID_DEVCLASS_DISPLAY,
        HDEVINFO, INSTALLFLAG_FORCE, SETUP_DI_REGISTRY_PROPERTY, SPDRP_DRIVER, SPDRP_HARDWAREID,
        SP_DEVINFO_DATA,
    };
    use windows::Win32::Foundation::{
        CloseHandle, ERROR_AUTHENTICODE_PUBLISHER_NOT_TRUSTED,
        ERROR_AUTHENTICODE_TRUST_NOT_ESTABLISHED, ERROR_CANCELLED, ERROR_SUCCESS, HWND,
    };
    use windows::Win32::System::Com::{
        CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
    };
    use windows::Win32::System::Registry::{
        RegCloseKey, RegCreateKeyExW, RegDeleteKeyValueW, RegGetValueW, RegSetValueExW, HKEY,
        HKEY_LOCAL_MACHINE, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ, RRF_RT_REG_SZ,
    };
    use windows::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject, INFINITE};
    use windows::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
    use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;

    use super::*;
    use crate::virtual_display;

    pub(super) const FILES: [(&str, &[u8]); 5] = [
        ("MttVDD.cat", include_bytes!("../driver/MttVDD.cat")),
        ("MttVDD.dll", include_bytes!("../driver/MttVDD.dll")),
        ("MttVDD.inf", include_bytes!("../driver/MttVDD.inf")),
        ("LICENSE.txt", include_bytes!("../driver/LICENSE.txt")),
        (
            "vdd_settings.xml",
            include_bytes!("../driver/vdd_settings.xml"),
        ),
    ];

    const HARDWARE_ID: &str = "Root\\MttVDD";
    /// Where the driver looks for the folder with its settings.
    const KEY: PCWSTR = w!("SOFTWARE\\MikeTheTech\\VirtualDisplayDriver");
    const VALUE: PCWSTR = w!("VDDPATH");

    // What the elevated copy answers besides Windows' own error codes.
    const DONE: i32 = 0;
    const RESTART: i32 = 0x2000_0001;
    const NO_MONITOR: i32 = 0x2000_0002;
    const NOT_OURS: i32 = 0x2000_0003;

    fn wide(s: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
        use std::os::windows::ffi::OsStrExt;
        s.as_ref().encode_wide().chain([0]).collect()
    }

    /// The driver's files, for as long as it is installed. Only an administrator can
    /// change them there.
    fn folder() -> PathBuf {
        std::env::var_os("ProgramData")
            .map_or_else(|| PathBuf::from("C:\\ProgramData"), PathBuf::from)
            .join("GeserDesk")
            .join("display-driver")
    }

    /// A list of devices, given back when dropped.
    struct Devices(HDEVINFO);

    impl Drop for Devices {
        fn drop(&mut self) {
            // SAFETY: made by SetupDi and destroyed once.
            let _ = unsafe { SetupDiDestroyDeviceInfoList(self.0) };
        }
    }

    impl Devices {
        /// Every device Windows knows, present or not. Of every kind, because one whose
        /// driver was never installed has none yet.
        fn all() -> windows::core::Result<Self> {
            // SAFETY: no filter.
            unsafe { SetupDiGetClassDevsW(None, PCWSTR::null(), None, DIGCF_ALLCLASSES) }.map(Self)
        }

        /// Those that are the driver's.
        fn of_the_driver(&self) -> Vec<SP_DEVINFO_DATA> {
            (0..)
                .map_while(|i| {
                    let mut d = SP_DEVINFO_DATA {
                        cbSize: size_of::<SP_DEVINFO_DATA>() as u32,
                        ..Default::default()
                    };
                    // SAFETY: a sized structure; the end of the list is an error.
                    unsafe { SetupDiEnumDeviceInfo(self.0, i, &mut d) }.ok()?;
                    Some(d)
                })
                .filter(|d| {
                    self.text(d, SPDRP_HARDWAREID)
                        .eq_ignore_ascii_case(HARDWARE_ID)
                })
                .collect()
        }

        /// What Windows notes about a device; the first text when there are several.
        fn text(&self, d: &SP_DEVINFO_DATA, what: SETUP_DI_REGISTRY_PROPERTY) -> String {
            let mut buffer = [0u8; 1024];
            // SAFETY: a device of this list and a buffer with its length.
            let read = unsafe {
                SetupDiGetDeviceRegistryPropertyW(self.0, d, what, None, Some(&mut buffer), None)
            };
            if read.is_err() {
                return String::new();
            }
            let units: Vec<u16> = buffer
                .as_chunks::<2>()
                .0
                .iter()
                .map(|b| u16::from_le_bytes(*b))
                .take_while(|c| *c != 0)
                .collect();
            String::from_utf16_lossy(&units)
        }
    }

    fn installed() -> bool {
        Devices::all().is_ok_and(|all| {
            all.of_the_driver()
                .iter()
                .any(|d| !all.text(d, SPDRP_DRIVER).is_empty())
        })
    }

    /// The folder the driver is told to read.
    fn told_folder() -> Option<PathBuf> {
        let mut buffer = [0u16; 1024];
        let mut size = size_of_val(&buffer) as u32;
        // SAFETY: a buffer with its size in bytes; the answer is terminated.
        let r = unsafe {
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                KEY,
                VALUE,
                RRF_RT_REG_SZ,
                None,
                Some(buffer.as_mut_ptr().cast()),
                Some(&mut size),
            )
        };
        (r == ERROR_SUCCESS).then(|| {
            let end = buffer.iter().position(|c| *c == 0).unwrap_or(buffer.len());
            PathBuf::from(String::from_utf16_lossy(&buffer[..end]))
        })
    }

    fn tell_folder(folder: &Path) -> windows::core::Result<()> {
        let path: Vec<u8> = wide(folder).iter().flat_map(|c| c.to_le_bytes()).collect();
        let mut key = HKEY::default();
        // SAFETY: the key is closed once; the value is a terminated string.
        unsafe {
            RegCreateKeyExW(
                HKEY_LOCAL_MACHINE,
                KEY,
                None,
                PCWSTR::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_SET_VALUE,
                None,
                &mut key,
                None,
            )
            .ok()?;
            let set = RegSetValueExW(key, VALUE, None, REG_SZ, Some(&path)).ok();
            let _ = RegCloseKey(key);
            set
        }
    }

    pub fn state() -> State {
        let installed = installed();
        State {
            available: true,
            installed,
            ours: installed && told_folder().is_some_and(|f| f == folder()),
        }
    }

    /// Why a job failed, as the code it ends with.
    type Code = i32;

    fn code_of(e: &Error) -> Code {
        warn!(error = %e, "Windows refused");
        e.code().0
    }

    fn code_of_io(e: &std::io::Error) -> Code {
        warn!(error = %e, "could not write the driver's files");
        HRESULT::from_win32(e.raw_os_error().unwrap_or(1) as u32).0
    }

    fn install() -> Result<Code, Code> {
        if installed() {
            return Ok(DONE);
        }
        let folder = folder();
        // First, because only an administrator can: anyone else ends here, with nothing done.
        tell_folder(&folder).map_err(|e| code_of(&e))?;
        let restart = put_in_place(&folder).inspect_err(|_| undo(&folder))?;
        info!(restart, "the driver is installed");
        if restart {
            return Ok(RESTART);
        }
        // Windows puts a new monitor on the desktop, where nobody could see what is on it.
        if virtual_display::settle_off_the_desktop() {
            Ok(DONE)
        } else {
            Err(NO_MONITOR)
        }
    }

    /// Returns whether Windows wants a restart.
    fn put_in_place(folder: &Path) -> Result<bool, Code> {
        // Made anew, so that it belongs to an administrator whoever made it before.
        let _ = std::fs::remove_dir_all(folder);
        std::fs::create_dir_all(folder).map_err(|e| code_of_io(&e))?;
        for (name, data) in FILES {
            std::fs::write(folder.join(name), data).map_err(|e| code_of_io(&e))?;
        }
        // One that an installation given up halfway left would become a second monitor.
        remove_devices().map_err(|e| code_of(&e))?;
        add_device().map_err(|e| code_of(&e))?;
        let (id, inf) = (wide(HARDWARE_ID), wide(folder.join("MttVDD.inf")));
        let mut restart = BOOL::default();
        // SAFETY: terminated strings. Windows checks the signature and asks about the
        // publisher here.
        unsafe {
            UpdateDriverForPlugAndPlayDevicesW(
                None,
                PCWSTR(id.as_ptr()),
                PCWSTR(inf.as_ptr()),
                INSTALLFLAG_FORCE,
                Some(&mut restart),
            )
        }
        .map_err(|e| code_of(&e))?;
        Ok(restart.as_bool())
    }

    /// The device the driver is for: nothing is plugged in, so Windows is told of it.
    fn add_device() -> windows::core::Result<()> {
        // The list of ids ends with an empty one.
        let ids: Vec<u8> = wide(HARDWARE_ID)
            .into_iter()
            .chain([0])
            .flat_map(u16::to_le_bytes)
            .collect();
        // SAFETY: the list outlives the device data made in it.
        unsafe {
            let list = Devices(SetupDiCreateDeviceInfoList(
                Some(&GUID_DEVCLASS_DISPLAY),
                None,
            )?);
            let mut device = SP_DEVINFO_DATA {
                cbSize: size_of::<SP_DEVINFO_DATA>() as u32,
                ..Default::default()
            };
            SetupDiCreateDeviceInfoW(
                list.0,
                w!("Display"),
                &GUID_DEVCLASS_DISPLAY,
                PCWSTR::null(),
                None,
                DICD_GENERATE_ID,
                Some(&mut device),
            )?;
            SetupDiSetDeviceRegistryPropertyW(list.0, &mut device, SPDRP_HARDWAREID, Some(&ids))?;
            SetupDiCallClassInstaller(DIF_REGISTERDEVICE, list.0, Some(&device))
        }
    }

    fn remove() -> Result<Code, Code> {
        if !state().ours {
            return if installed() { Err(NOT_OURS) } else { Ok(DONE) };
        }
        let folder = folder();
        let restart = remove_devices().map_err(|e| code_of(&e))?;
        undo(&folder);
        info!(restart, "the driver is removed");
        Ok(if restart { RESTART } else { DONE })
    }

    /// Returns whether Windows wants a restart.
    fn remove_devices() -> windows::core::Result<bool> {
        let list = Devices::all()?;
        let mut restart = false;
        for d in list.of_the_driver() {
            let mut now = BOOL::default();
            // SAFETY: a device of this list.
            unsafe { DiUninstallDevice(HWND::default(), list.0, &d, 0, Some(&mut now)) }?;
            restart |= now.as_bool();
        }
        Ok(restart)
    }

    /// Leave nothing behind: the device, the driver in Windows' store, our files.
    fn undo(folder: &Path) {
        if let Err(e) = remove_devices() {
            warn!(error = %e, "could not remove the device");
        }
        let inf = wide(folder.join("MttVDD.inf"));
        // SAFETY: a terminated string.
        let gone = unsafe {
            DiUninstallDriverW(None, PCWSTR(inf.as_ptr()), DIUNINSTALLDRIVER_FLAGS(0), None)
        };
        if let Err(e) = gone {
            warn!(error = %e, "the driver was not in Windows' store");
        }
        if told_folder().is_some_and(|f| f == folder) {
            // SAFETY: constant strings.
            let _ = unsafe { RegDeleteKeyValueW(HKEY_LOCAL_MACHINE, KEY, VALUE) };
        }
        for (name, _) in FILES {
            let _ = std::fs::remove_file(folder.join(name));
        }
        // Only when nothing else is in it.
        let _ = std::fs::remove_dir(folder);
    }

    pub fn run_cli(job: Job) -> i32 {
        let done = match job {
            Job::Install => install(),
            Job::Remove => remove(),
        };
        done.unwrap_or_else(|code| code)
    }

    /// What the elevated copy's last word means.
    pub(super) fn verdict(code: i32) -> Result<(), DriverError> {
        let is = |e: windows::Win32::Foundation::WIN32_ERROR| code == e.to_hresult().0;
        match code {
            DONE => Ok(()),
            RESTART => Err(DriverError::RestartNeeded),
            NO_MONITOR => Err(DriverError::NoMonitor),
            NOT_OURS => Err(DriverError::NotOurs),
            _ if is(ERROR_CANCELLED) => Err(DriverError::NotAllowed),
            _ if is(ERROR_AUTHENTICODE_PUBLISHER_NOT_TRUSTED)
                || is(ERROR_AUTHENTICODE_TRUST_NOT_ESTABLISHED) =>
            {
                Err(DriverError::PublisherRefused)
            }
            _ => {
                let text = HRESULT(code).message();
                Err(DriverError::Failed(format!("{text} ({code:#010X})")))
            }
        }
    }

    pub fn run_elevated(job: Job) -> Result<(), DriverError> {
        let failed = |e: Error| match verdict(e.code().0) {
            Err(known) => known,
            Ok(()) => DriverError::Failed(e.to_string()),
        };
        let exe = std::env::current_exe().map_err(|e| DriverError::Failed(e.to_string()))?;
        let (exe, args) = (wide(exe), wide(format!("{FLAG} {}", job.word())));
        // SAFETY: the strings outlive the call, and the process handle is closed once.
        unsafe {
            let com = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
            let mut ask = SHELLEXECUTEINFOW {
                cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
                fMask: SEE_MASK_NOCLOSEPROCESS,
                lpVerb: w!("runas"),
                lpFile: PCWSTR(exe.as_ptr()),
                lpParameters: PCWSTR(args.as_ptr()),
                nShow: SW_HIDE.0,
                ..Default::default()
            };
            let started = ShellExecuteExW(&mut ask);
            let ended = started.map_err(failed).and_then(|()| {
                let mut code = 0u32;
                WaitForSingleObject(ask.hProcess, INFINITE);
                let read = GetExitCodeProcess(ask.hProcess, &mut code);
                let _ = CloseHandle(ask.hProcess);
                read.map_err(failed)?;
                verdict(code as i32)
            });
            if com.is_ok() {
                CoUninitialize();
            }
            ended
        }
    }
}

/// Whether the driver is there, and whose it is.
pub fn state() -> State {
    system::state()
}

/// Do `job` as administrator: Windows asks the person, and this waits until it is done.
pub fn run_elevated(job: Job) -> Result<(), DriverError> {
    system::run_elevated(job)
}

/// Do `job` in this process, which must be an administrator's. Returns its exit code.
pub fn run_cli(job: Job) -> i32 {
    system::run_cli(job)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_job_is_read_from_the_arguments() {
        let args = |a: &[&str]| a.iter().map(|s| (*s).to_string()).collect::<Vec<_>>();
        assert_eq!(
            Job::from_args(&args(&["app", FLAG, "install"])),
            Some(Job::Install)
        );
        assert_eq!(
            Job::from_args(&args(&["app", FLAG, "remove"])),
            Some(Job::Remove)
        );
        assert_eq!(Job::from_args(&args(&["app", FLAG])), None);
        assert_eq!(Job::from_args(&args(&["app", "install"])), None);
    }

    #[cfg(all(windows, target_arch = "x86_64"))]
    #[test]
    fn what_windows_said_is_told_apart() {
        use system::verdict;
        assert_eq!(verdict(0), Ok(()));
        assert_eq!(
            verdict(0x8007_04C7_u32 as i32),
            Err(DriverError::NotAllowed)
        );
        assert_eq!(
            verdict(0xE000_0243_u32 as i32),
            Err(DriverError::PublisherRefused)
        );
        assert!(matches!(
            verdict(0x8007_0005_u32 as i32),
            Err(DriverError::Failed(why)) if why.contains("0x80070005")
        ));
    }

    /// The signature is over the exact bytes; a checkout that changed line endings, or an
    /// edit, would only show when someone installs it.
    #[cfg(all(windows, target_arch = "x86_64"))]
    #[test]
    fn the_drivers_files_are_the_ones_that_were_signed() {
        use sha2::{Digest, Sha256};
        let release_26_12_3 = [
            "ee3501e3120210e16cf198b57cac55b23f4ad41a58f597199d99c47d6a5f5ac8",
            "b0e39e6ea01171f1dca7b047d09100400f40883ce6a4fe1b37eb80ac095d7828",
            "2cb2bbf71a3174bc37e5e12be245eb8b767b6b3aac0ab2b36da55ccc61f943b9",
        ];
        for ((name, data), hash) in system::FILES.iter().zip(release_26_12_3) {
            let ours: String = Sha256::digest(data)
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            assert_eq!(ours, hash, "{name}");
        }
    }
}
